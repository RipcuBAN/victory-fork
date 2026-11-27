//! Silent WASAPI / Spatial Audio fallback when the host has no active audio
//! output device (e.g. monitors asleep or wireless headset disconnected).
//!
//! When Windows has zero active render endpoints (`EnumAudioEndpoints` count 0
//! or `GetDefaultAudioEndpoint` returning `ERROR_NOT_FOUND`), titles that drive
//! their audio mixer from `ISpatialAudioObjectRenderStream`'s event never pump
//! the mixer thread and overflow their fixed-size audio command buffer (~21 s
//! after boot in GTA 6).
//!
//! This module intercepts `CoCreateInstance` for `CLSID_MMDeviceEnumerator`
//! only. Whenever the host has a real active render endpoint, the real Windows
//! `IMMDeviceEnumerator` is returned untouched. Otherwise (or when
//! `VICTORY_NULL_AUDIO=1`), a minimal COM null sink provides a 48 kHz stereo
//! endpoint and a 256-frame (5.333 ms) silent `ISpatialAudioObjectRenderStream`
//! whose event ticker drains the title's mixer cleanly.
//! `VICTORY_NULL_AUDIO=0` disables the fallback.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::SetEvent;

use crate::modules::files::host;
use crate::modules::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const DEVICE_STATE_ACTIVE: u32 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const SAMPLE_RATE: u32 = 48_000;
const FRAMES_PER_BUFFER: u32 = 256;
const BUFFER_BYTES: u32 = FRAMES_PER_BUFFER * 4;
const BLOCK_INTERVAL: Duration = Duration::from_micros(5_333);

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid(u32, u16, u16, [u8; 8]);

const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid(
    0xBCDE_0395,
    0xE52F,
    0x467C,
    [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
);
const IID_IUNKNOWN: Guid = Guid(
    0x0000_0000,
    0x0000,
    0x0000,
    [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
);
const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid(
    0xA956_64D2,
    0x9614,
    0x4F35,
    [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
);
const IID_IMM_DEVICE_COLLECTION: Guid = Guid(
    0x0BD7_A1BE,
    0x7A1A,
    0x44DB,
    [0x83, 0x97, 0xCC, 0x53, 0x92, 0x38, 0x7B, 0x5E],
);
const IID_IMM_DEVICE: Guid = Guid(
    0xD666_063F,
    0x1587,
    0x4E43,
    [0x81, 0xF1, 0xB9, 0x48, 0xE8, 0x07, 0x36, 0x3F],
);
const IID_IAUDIO_CLIENT: Guid = Guid(
    0x1CB9_AD4C,
    0xDBFA,
    0x4C32,
    [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
);
const IID_ISPATIAL_AUDIO_CLIENT: Guid = Guid(
    0xBBF8_E066,
    0xAAAA,
    0x49BE,
    [0x9A, 0x4D, 0xFD, 0x2A, 0x85, 0x8E, 0xA2, 0x7F],
);
const IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM: Guid = Guid(
    0xBAB5_F473,
    0xB423,
    0x477B,
    [0x85, 0xF5, 0xB5, 0xA3, 0x32, 0xA0, 0x41, 0x53],
);
const IID_IAUDIO_FORMAT_ENUMERATOR: Guid = Guid(
    0xDCDA_A858,
    0x895A,
    0x4A22,
    [0xA5, 0xEB, 0x67, 0xBD, 0xA5, 0x06, 0x09, 0x6D],
);

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
struct WaveFormatEx {
    wFormatTag: u16,
    nChannels: u16,
    nSamplesPerSec: u32,
    nAvgBytesPerSec: u32,
    nBlockAlign: u16,
    wBitsPerSample: u16,
    cbSize: u16,
}

static MONO_OBJECT_FORMAT: WaveFormatEx = WaveFormatEx {
    wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
    nChannels: 1,
    nSamplesPerSec: SAMPLE_RATE,
    nAvgBytesPerSec: SAMPLE_RATE * 4,
    nBlockAlign: 4,
    wBitsPerSample: 32,
    cbSize: 0,
};

#[repr(C)]
struct PropVariantBlob {
    vt: u16,
    _reserved: [u16; 3],
    cb_size: u32,
    _pad: u32,
    data: *const u8,
}

#[repr(C)]
struct SpatialActivationParams {
    object_format: *const WaveFormatEx,
    static_mask: u32,
    min_dynamic: u32,
    max_dynamic: u32,
    category: u32,
    event_handle: HANDLE,
    notify: *mut c_void,
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
unsafe impl<const N: usize> Sync for Table<N> {}

// --- Minimal ref-counted COM objects for the null audio graph ---

#[repr(C)]
struct SimpleCom<const N: usize> {
    vtable: &'static Table<N>,
    refs: AtomicU32,
    iid: Guid,
}

impl<const N: usize> SimpleCom<N> {
    fn new(vtable: &'static Table<N>, iid: Guid) -> *mut c_void {
        Box::into_raw(Box::new(Self {
            vtable,
            refs: AtomicU32::new(1),
            iid,
        }))
        .cast()
    }
}

extern "system" fn simple_qi<const N: usize>(
    this: *mut SimpleCom<N>,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(std::ptr::null_mut()) };
    if riid.is_null() {
        return E_INVALIDARG;
    }
    let me = unsafe { &*this };
    let want = unsafe { *riid };
    if want == IID_IUNKNOWN || want == me.iid {
        me.refs.fetch_add(1, Ordering::Relaxed);
        unsafe { out.write(this.cast()) };
        S_OK
    } else {
        E_NOINTERFACE
    }
}

extern "system" fn simple_add_ref<const N: usize>(this: *mut SimpleCom<N>) -> u32 {
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn simple_release<const N: usize>(this: *mut SimpleCom<N>) -> u32 {
    let prev = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        drop(unsafe { Box::from_raw(this) });
    }
    prev.saturating_sub(1)
}

// --- IMMDeviceEnumerator ---

extern "system" fn enum_audio_endpoints(
    _: *mut SimpleCom<8>,
    data_flow: u32,
    _state_mask: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // Only expose a null render endpoint (eRender = 0).
    let coll = if data_flow == 0 {
        SimpleCom::new(&COLL_VTBL, IID_IMM_DEVICE_COLLECTION)
    } else {
        SimpleCom::new(&EMPTY_COLL_VTBL, IID_IMM_DEVICE_COLLECTION)
    };
    unsafe { out.write(coll) };
    S_OK
}

extern "system" fn get_default_endpoint(
    _: *mut SimpleCom<8>,
    data_flow: u32,
    _role: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if data_flow != 0 {
        unsafe { out.write(std::ptr::null_mut()) };
        return 0x8007_0490_u32 as i32; // ERROR_NOT_FOUND
    }
    unsafe { out.write(SimpleCom::new(&DEV_VTBL, IID_IMM_DEVICE)) };
    S_OK
}

extern "system" fn get_device(
    _: *mut SimpleCom<8>,
    _id: *const u16,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(SimpleCom::new(&DEV_VTBL, IID_IMM_DEVICE)) };
    S_OK
}

extern "system" fn reg_notify(_: *mut SimpleCom<8>, _: *mut c_void) -> HRESULT {
    S_OK
}

static ENUM_VTBL: Table<8> = Table([
    simple_qi::<8> as *const (),
    simple_add_ref::<8> as *const (),
    simple_release::<8> as *const (),
    enum_audio_endpoints as *const (),
    get_default_endpoint as *const (),
    get_device as *const (),
    reg_notify as *const (),
    reg_notify as *const (),
]);

// --- IMMDeviceCollection ---

extern "system" fn coll_count_one(_: *mut SimpleCom<5>, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(1) };
    S_OK
}

extern "system" fn coll_count_zero(_: *mut SimpleCom<5>, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(0) };
    S_OK
}

extern "system" fn coll_item(_: *mut SimpleCom<5>, idx: u32, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if idx != 0 {
        unsafe { out.write(std::ptr::null_mut()) };
        return E_INVALIDARG;
    }
    unsafe { out.write(SimpleCom::new(&DEV_VTBL, IID_IMM_DEVICE)) };
    S_OK
}

extern "system" fn coll_item_empty(
    _: *mut SimpleCom<5>,
    _: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    E_INVALIDARG
}

static COLL_VTBL: Table<5> = Table([
    simple_qi::<5> as *const (),
    simple_add_ref::<5> as *const (),
    simple_release::<5> as *const (),
    coll_count_one as *const (),
    coll_item as *const (),
]);

static EMPTY_COLL_VTBL: Table<5> = Table([
    simple_qi::<5> as *const (),
    simple_add_ref::<5> as *const (),
    simple_release::<5> as *const (),
    coll_count_zero as *const (),
    coll_item_empty as *const (),
]);

// --- IMMDevice ---

extern "system" fn dev_activate(
    _: *mut SimpleCom<7>,
    iid: *const Guid,
    _clsctx: u32,
    _params: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(std::ptr::null_mut()) };
    if iid.is_null() {
        return E_INVALIDARG;
    }
    let want = unsafe { *iid };
    if want == IID_IAUDIO_CLIENT {
        unsafe { out.write(SimpleCom::new(&AUDIO_CLIENT_VTBL, IID_IAUDIO_CLIENT)) };
        S_OK
    } else if want == IID_ISPATIAL_AUDIO_CLIENT {
        unsafe {
            out.write(SimpleCom::new(
                &SPATIAL_CLIENT_VTBL,
                IID_ISPATIAL_AUDIO_CLIENT,
            ))
        };
        S_OK
    } else {
        E_NOINTERFACE
    }
}

extern "system" fn dev_open_props(
    _: *mut SimpleCom<7>,
    _: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    E_NOTIMPL
}

extern "system" fn dev_get_id(_: *mut SimpleCom<7>, out: *mut *mut u16) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let id: Vec<u16> = "victory-null-audio\0".encode_utf16().collect();
    let bytes = id.len() * 2;
    let alloc = host!("ole32.dll", "CoTaskMemAlloc": extern "system" fn(usize) -> *mut c_void);
    let p = alloc(bytes).cast::<u16>();
    if p.is_null() {
        return E_OUTOFMEMORY;
    }
    unsafe { std::ptr::copy_nonoverlapping(id.as_ptr(), p, id.len()) };
    unsafe { out.write(p) };
    S_OK
}

extern "system" fn dev_get_state(_: *mut SimpleCom<7>, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(DEVICE_STATE_ACTIVE) };
    S_OK
}

static DEV_VTBL: Table<7> = Table([
    simple_qi::<7> as *const (),
    simple_add_ref::<7> as *const (),
    simple_release::<7> as *const (),
    dev_activate as *const (),
    dev_open_props as *const (),
    dev_get_id as *const (),
    dev_get_state as *const (),
]);

// --- IAudioClient (only GetMixFormat is needed; rest return safe defaults) ---

extern "system" fn ac_get_mix_format(_: *mut SimpleCom<15>, out: *mut *mut WaveFormatEx) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let alloc = host!("ole32.dll", "CoTaskMemAlloc": extern "system" fn(usize) -> *mut c_void);
    let p = alloc(size_of::<WaveFormatEx>()).cast::<WaveFormatEx>();
    if p.is_null() {
        return E_OUTOFMEMORY;
    }
    unsafe {
        p.write(WaveFormatEx {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: 2,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        });
        out.write(p);
    }
    S_OK
}

extern "system" fn ac_notimpl(_: *mut SimpleCom<15>) -> HRESULT {
    E_NOTIMPL
}

static AUDIO_CLIENT_VTBL: Table<15> = Table([
    simple_qi::<15> as *const (),
    simple_add_ref::<15> as *const (),
    simple_release::<15> as *const (),
    ac_notimpl as *const (),        // 3 Initialize
    ac_notimpl as *const (),        // 4 GetBufferSize
    ac_notimpl as *const (),        // 5 GetStreamLatency
    ac_notimpl as *const (),        // 6 GetCurrentPadding
    ac_notimpl as *const (),        // 7 IsFormatSupported
    ac_get_mix_format as *const (), // 8 GetMixFormat
    ac_notimpl as *const (),        // 9 GetDevicePeriod
    ac_notimpl as *const (),        // 10 Start
    ac_notimpl as *const (),        // 11 Stop
    ac_notimpl as *const (),        // 12 Reset
    ac_notimpl as *const (),        // 13 SetEventHandle
    ac_notimpl as *const (),        // 14 GetService
]);

// --- IAudioFormatEnumerator ---

extern "system" fn fmt_count(_: *mut SimpleCom<5>, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(1) };
    S_OK
}

extern "system" fn fmt_get(
    _: *mut SimpleCom<5>,
    idx: u32,
    out: *mut *const WaveFormatEx,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if idx != 0 {
        unsafe { out.write(std::ptr::null()) };
        return E_INVALIDARG;
    }
    unsafe { out.write(&raw const MONO_OBJECT_FORMAT) };
    S_OK
}

static FMT_ENUM_VTBL: Table<5> = Table([
    simple_qi::<5> as *const (),
    simple_add_ref::<5> as *const (),
    simple_release::<5> as *const (),
    fmt_count as *const (),
    fmt_get as *const (),
]);

// --- ISpatialAudioClient ---

extern "system" fn sac_static_pos(
    _: *mut SimpleCom<11>,
    _kind: u32,
    x: *mut f32,
    y: *mut f32,
    z: *mut f32,
) -> HRESULT {
    unsafe {
        if !x.is_null() {
            x.write(0.0);
        }
        if !y.is_null() {
            y.write(0.0);
        }
        if !z.is_null() {
            z.write(0.0);
        }
    }
    S_OK
}

extern "system" fn sac_native_mask(_: *mut SimpleCom<11>, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // FrontLeft (0x2) | FrontRight (0x4)
    unsafe { out.write(0x6) };
    S_OK
}

extern "system" fn sac_max_dynamic(_: *mut SimpleCom<11>, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(0) };
    S_OK
}

extern "system" fn sac_formats(_: *mut SimpleCom<11>, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(SimpleCom::new(&FMT_ENUM_VTBL, IID_IAUDIO_FORMAT_ENUMERATOR)) };
    S_OK
}

extern "system" fn sac_max_frames(
    _: *mut SimpleCom<11>,
    _fmt: *const WaveFormatEx,
    out: *mut u32,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(FRAMES_PER_BUFFER) };
    S_OK
}

extern "system" fn sac_is_supported(_: *mut SimpleCom<11>, _fmt: *const WaveFormatEx) -> HRESULT {
    S_OK
}

extern "system" fn sac_is_available(
    _: *mut SimpleCom<11>,
    _riid: *const Guid,
    _aux: *const c_void,
) -> HRESULT {
    S_OK
}

extern "system" fn sac_activate_stream(
    _: *mut SimpleCom<11>,
    params: *const PropVariantBlob,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(std::ptr::null_mut()) };
    if params.is_null() || riid.is_null() {
        return E_INVALIDARG;
    }
    if unsafe { *riid } != IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM {
        return E_NOINTERFACE;
    }
    let pv = unsafe { &*params };
    let event = if pv.vt == 0x41
        && (pv.cb_size as usize) >= size_of::<SpatialActivationParams>()
        && !pv.data.is_null()
    {
        unsafe { (*(pv.data.cast::<SpatialActivationParams>())).event_handle }
    } else {
        std::ptr::null_mut()
    };
    let stream = Box::into_raw(Box::new(NullRenderStream {
        vtable: &STREAM_VTBL,
        refs: AtomicU32::new(1),
        event: event as usize,
        stop: Arc::new(AtomicBool::new(false)),
        ticker: std::sync::Mutex::new(None),
    }));
    unsafe { out.write(stream.cast()) };
    S_OK
}

static SPATIAL_CLIENT_VTBL: Table<11> = Table([
    simple_qi::<11> as *const (),
    simple_add_ref::<11> as *const (),
    simple_release::<11> as *const (),
    sac_static_pos as *const (),      // 3 GetStaticObjectPosition
    sac_native_mask as *const (),     // 4 GetNativeStaticObjectTypeMask
    sac_max_dynamic as *const (),     // 5 GetMaxDynamicObjectCount
    sac_formats as *const (),         // 6 GetSupportedAudioObjectFormatEnumerator
    sac_max_frames as *const (),      // 7 GetMaxFrameCount
    sac_is_supported as *const (),    // 8 IsAudioObjectFormatSupported
    sac_is_available as *const (),    // 9 IsSpatialAudioStreamAvailable
    sac_activate_stream as *const (), // 10 ActivateSpatialAudioStream
]);

// --- ISpatialAudioObjectRenderStream ---

#[repr(C)]
struct NullRenderStream {
    vtable: &'static Table<11>,
    refs: AtomicU32,
    event: usize,
    stop: Arc<AtomicBool>,
    ticker: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl NullRenderStream {
    fn stop_ticker(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.ticker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

extern "system" fn stream_qi(
    this: *mut NullRenderStream,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(std::ptr::null_mut()) };
    if riid.is_null() {
        return E_INVALIDARG;
    }
    let want = unsafe { *riid };
    if want == IID_IUNKNOWN || want == IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM {
        unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed);
        unsafe { out.write(this.cast()) };
        S_OK
    } else {
        E_NOINTERFACE
    }
}

extern "system" fn stream_add_ref(this: *mut NullRenderStream) -> u32 {
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn stream_release(this: *mut NullRenderStream) -> u32 {
    let prev = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        let me = unsafe { Box::from_raw(this) };
        me.stop_ticker();
    }
    prev.saturating_sub(1)
}

extern "system" fn stream_avail_dyn(_: *mut NullRenderStream, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(0) };
    S_OK
}

extern "system" fn stream_get_service(
    _: *mut NullRenderStream,
    _: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    E_NOINTERFACE
}

extern "system" fn stream_start(this: *mut NullRenderStream) -> HRESULT {
    let me = unsafe { &*this };
    let mut guard = me.ticker.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() || me.event == 0 {
        return S_OK;
    }
    me.stop.store(false, Ordering::Release);
    let stop = me.stop.clone();
    let event = me.event;
    if let Ok(handle) = std::thread::Builder::new()
        .name("victory-null-audio".into())
        .spawn(move || {
            let mut next = Instant::now();
            while !stop.load(Ordering::Acquire) {
                // SAFETY: valid Win32 event handle owned by the title for the stream's lifetime.
                unsafe { SetEvent(event as HANDLE) };
                next += BLOCK_INTERVAL;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else if now.duration_since(next) > Duration::from_millis(50) {
                    next = now;
                }
            }
        })
    {
        *guard = Some(handle);
    }
    S_OK
}

extern "system" fn stream_stop(this: *mut NullRenderStream) -> HRESULT {
    unsafe { &*this }.stop_ticker();
    S_OK
}

extern "system" fn stream_reset(_: *mut NullRenderStream) -> HRESULT {
    S_OK
}

extern "system" fn stream_begin(
    _: *mut NullRenderStream,
    avail_dyn: *mut u32,
    frames: *mut u32,
) -> HRESULT {
    unsafe {
        if !avail_dyn.is_null() {
            avail_dyn.write(0);
        }
        if !frames.is_null() {
            frames.write(FRAMES_PER_BUFFER);
        }
    }
    S_OK
}

extern "system" fn stream_end(_: *mut NullRenderStream) -> HRESULT {
    S_OK
}

extern "system" fn stream_activate_object(
    _: *mut NullRenderStream,
    kind: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let obj = Box::into_raw(Box::new(NullAudioObject {
        vtable: &OBJ_VTBL,
        refs: AtomicU32::new(1),
        kind,
        buf: vec![0u8; BUFFER_BYTES as usize],
    }));
    unsafe { out.write(obj.cast()) };
    S_OK
}

static STREAM_VTBL: Table<11> = Table([
    stream_qi as *const (),
    stream_add_ref as *const (),
    stream_release as *const (),
    stream_avail_dyn as *const (),       // 3 GetAvailableDynamicObjectCount
    stream_get_service as *const (),     // 4 GetService
    stream_start as *const (),           // 5 Start
    stream_stop as *const (),            // 6 Stop
    stream_reset as *const (),           // 7 Reset
    stream_begin as *const (),           // 8 BeginUpdatingAudioObjects
    stream_end as *const (),             // 9 EndUpdatingAudioObjects
    stream_activate_object as *const (), // 10 ActivateSpatialAudioObject
]);

// --- ISpatialAudioObject ---

#[repr(C)]
struct NullAudioObject {
    vtable: &'static Table<9>,
    refs: AtomicU32,
    kind: u32,
    buf: Vec<u8>,
}

extern "system" fn obj_qi(
    this: *mut NullAudioObject,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(std::ptr::null_mut()) };
    if riid.is_null() {
        return E_INVALIDARG;
    }
    if unsafe { *riid } == IID_IUNKNOWN {
        unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed);
        unsafe { out.write(this.cast()) };
        S_OK
    } else {
        E_NOINTERFACE
    }
}

extern "system" fn obj_add_ref(this: *mut NullAudioObject) -> u32 {
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn obj_release(this: *mut NullAudioObject) -> u32 {
    let prev = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        drop(unsafe { Box::from_raw(this) });
    }
    prev.saturating_sub(1)
}

extern "system" fn obj_get_buffer(
    this: *mut NullAudioObject,
    buf: *mut *mut u8,
    len: *mut u32,
) -> HRESULT {
    if buf.is_null() || len.is_null() {
        return E_POINTER;
    }
    let me = unsafe { &mut *this };
    unsafe {
        buf.write(me.buf.as_mut_ptr());
        len.write(me.buf.len() as u32);
    }
    S_OK
}

extern "system" fn obj_set_eos(_: *mut NullAudioObject, _: u32) -> HRESULT {
    S_OK
}

extern "system" fn obj_is_active(_: *mut NullAudioObject, out: *mut i32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(1) };
    S_OK
}

extern "system" fn obj_get_type(this: *mut NullAudioObject, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write((*this).kind) };
    S_OK
}

extern "system" fn obj_set_pos(_: *mut NullAudioObject, _: f32, _: f32, _: f32) -> HRESULT {
    S_OK
}

extern "system" fn obj_set_vol(_: *mut NullAudioObject, _: f32) -> HRESULT {
    S_OK
}

static OBJ_VTBL: Table<9> = Table([
    obj_qi as *const (),
    obj_add_ref as *const (),
    obj_release as *const (),
    obj_get_buffer as *const (), // 3 GetBuffer
    obj_set_eos as *const (),    // 4 SetEndOfStream
    obj_is_active as *const (),  // 5 IsActive
    obj_get_type as *const (),   // 6 GetAudioObjectType
    obj_set_pos as *const (),    // 7 SetPosition
    obj_set_vol as *const (),    // 8 SetVolume
]);

/// Checks whether a live `IMMDeviceEnumerator` reports at least one active
/// render endpoint and a working default render endpoint.
unsafe fn host_has_active_render_endpoint(real_enum: *mut c_void) -> bool {
    if real_enum.is_null() {
        return false;
    }
    let vtbl = unsafe { *(real_enum.cast::<*const *const c_void>()) };
    let get_default: extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(4)) };
    let mut dev = std::ptr::null_mut();
    let hr = get_default(real_enum, 0, 0, &mut dev);
    if hr < 0 || dev.is_null() {
        return false;
    }
    let dvtbl = unsafe { *(dev.cast::<*const *const c_void>()) };
    let release: extern "system" fn(*mut c_void) -> u32 =
        unsafe { std::mem::transmute(*dvtbl.add(2)) };
    release(dev);
    true
}

unsafe fn release_com(obj: *mut c_void) {
    if !obj.is_null() {
        let vtbl = unsafe { *(obj.cast::<*const *const c_void>()) };
        let release: extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(*vtbl.add(2)) };
        release(obj);
    }
}

/// `VICTORY_NULL_AUDIO`: `1` always use null sink; `0` disable fallback; unset auto-detect.
fn null_audio_mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_NULL_AUDIO").as_deref() {
        Ok("1") => 2,
        Ok("0") => 0,
        _ => 1,
    })
}

/// Intercepts `CoCreateInstance` for `CLSID_MMDeviceEnumerator` so headless or
/// muted-endpoint PCs fall back cleanly to a silent null WASAPI/SpatialAudio
/// sink instead of starving the title's audio mixer thread.
extern "system" fn CoCreateInstance(
    rclsid: *const Guid,
    punk_outer: *mut c_void,
    clsctx: u32,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let real = host!(
        "ole32.dll",
        "CoCreateInstance": extern "system" fn(*const Guid, *mut c_void, u32, *const Guid, *mut *mut c_void) -> HRESULT
    );
    let mode = null_audio_mode();
    let is_mmdev = mode != 0
        && !rclsid.is_null()
        && !riid.is_null()
        && !ppv.is_null()
        && unsafe { *rclsid } == CLSID_MM_DEVICE_ENUMERATOR
        && unsafe { *riid } == IID_IMM_DEVICE_ENUMERATOR;

    if !is_mmdev {
        return real(rclsid, punk_outer, clsctx, riid, ppv);
    }

    if mode == 2 {
        tracing::warn!(
            "VICTORY_NULL_AUDIO=1: providing silent null WASAPI/SpatialAudio endpoint"
        );
        unsafe { ppv.write(SimpleCom::new(&ENUM_VTBL, IID_IMM_DEVICE_ENUMERATOR)) };
        return S_OK;
    }

    let mut real_enum = std::ptr::null_mut();
    let hr = real(rclsid, punk_outer, clsctx, riid, &mut real_enum);
    if hr >= 0 && unsafe { host_has_active_render_endpoint(real_enum) } {
        unsafe { ppv.write(real_enum) };
        return hr;
    }
    unsafe { release_com(real_enum) };
    tracing::warn!(
        "no active host audio render endpoint found; falling back to silent null WASAPI/SpatialAudio sink (keeps title audio mixer alive)"
    );
    unsafe { ppv.write(SimpleCom::new(&ENUM_VTBL, IID_IMM_DEVICE_ENUMERATOR)) };
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "wasapi",
        dlls: &["api-ms-win-core-com-l1-1-0.dll", "ole32.dll"],
        exports: vec![hle_export!(CoCreateInstance)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    #[test]
    fn null_wasapi_spatial_audio_graph_pumps_events_and_buffers() {
        let en = SimpleCom::new(&ENUM_VTBL, IID_IMM_DEVICE_ENUMERATOR);
        assert!(!en.is_null());

        // EnumAudioEndpoints(eRender, ACTIVE) -> count 1
        let mut coll = std::ptr::null_mut();
        assert_eq!(enum_audio_endpoints(en.cast(), 0, DEVICE_STATE_ACTIVE, &mut coll), S_OK);
        let mut count = 0;
        assert_eq!(coll_count_one(coll.cast(), &mut count), S_OK);
        assert_eq!(count, 1);
        assert_eq!(simple_release::<5>(coll.cast()), 0);

        // GetDefaultAudioEndpoint -> IMMDevice
        let mut dev = std::ptr::null_mut();
        assert_eq!(get_default_endpoint(en.cast(), 0, 0, &mut dev), S_OK);

        // Activate(IAudioClient) -> GetMixFormat -> stereo 48kHz float32
        let mut ac = std::ptr::null_mut();
        assert_eq!(
            dev_activate(dev.cast(), &IID_IAUDIO_CLIENT, 1, std::ptr::null_mut(), &mut ac),
            S_OK
        );
        let mut wfex = std::ptr::null_mut();
        assert_eq!(ac_get_mix_format(ac.cast(), &mut wfex), S_OK);
        assert!(!wfex.is_null());
        let free = host!("ole32.dll", "CoTaskMemFree": extern "system" fn(*mut c_void));
        unsafe {
            let fmt = *wfex;
            assert_eq!({ fmt.nChannels }, 2);
            assert_eq!({ fmt.nSamplesPerSec }, SAMPLE_RATE);
            assert_eq!({ fmt.wFormatTag }, WAVE_FORMAT_IEEE_FLOAT);
            free(wfex.cast());
        }
        assert_eq!(simple_release::<15>(ac.cast()), 0);

        // Activate(ISpatialAudioClient) -> formats + ActivateSpatialAudioStream
        let mut sac = std::ptr::null_mut();
        assert_eq!(
            dev_activate(
                dev.cast(),
                &IID_ISPATIAL_AUDIO_CLIENT,
                1,
                std::ptr::null_mut(),
                &mut sac
            ),
            S_OK
        );
        let mut fmts = std::ptr::null_mut();
        assert_eq!(sac_formats(sac.cast(), &mut fmts), S_OK);
        let mut fcnt = 0;
        assert_eq!(fmt_count(fmts.cast(), &mut fcnt), S_OK);
        assert_eq!(fcnt, 1);
        let mut obj_fmt = std::ptr::null();
        assert_eq!(fmt_get(fmts.cast(), 0, &mut obj_fmt), S_OK);
        assert_eq!(sac_is_supported(sac.cast(), obj_fmt), S_OK);

        let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!ev.is_null());
        let params = SpatialActivationParams {
            object_format: obj_fmt,
            static_mask: 0x6,
            min_dynamic: 0,
            max_dynamic: 0,
            category: 6,
            event_handle: ev,
            notify: std::ptr::null_mut(),
        };
        let pv = PropVariantBlob {
            vt: 0x41,
            _reserved: [0; 3],
            cb_size: size_of::<SpatialActivationParams>() as u32,
            _pad: 0,
            data: (&raw const params).cast(),
        };
        let mut stream = std::ptr::null_mut();
        assert_eq!(
            sac_activate_stream(
                sac.cast(),
                &pv,
                &IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM,
                &mut stream
            ),
            S_OK
        );
        assert_eq!(stream_start(stream.cast()), S_OK);
        // Event must fire quickly from the ticker thread.
        assert_eq!(unsafe { WaitForSingleObject(ev, 200) }, 0);

        let (mut dyn_cnt, mut frames) = (99, 0);
        assert_eq!(stream_begin(stream.cast(), &mut dyn_cnt, &mut frames), S_OK);
        assert_eq!((dyn_cnt, frames), (0, FRAMES_PER_BUFFER));

        let mut obj = std::ptr::null_mut();
        assert_eq!(stream_activate_object(stream.cast(), 2, &mut obj), S_OK);
        let (mut buf, mut blen) = (std::ptr::null_mut(), 0);
        assert_eq!(obj_get_buffer(obj.cast(), &mut buf, &mut blen), S_OK);
        assert!(!buf.is_null() && blen == BUFFER_BYTES);
        assert_eq!(stream_end(stream.cast()), S_OK);
        assert_eq!(obj_release(obj.cast()), 0);
        assert_eq!(stream_stop(stream.cast()), S_OK);
        assert_eq!(stream_release(stream.cast()), 0);
        unsafe { CloseHandle(ev) };

        assert_eq!(simple_release::<5>(fmts.cast()), 0);
        assert_eq!(simple_release::<11>(sac.cast()), 0);
        assert_eq!(simple_release::<7>(dev.cast()), 0);
        assert_eq!(simple_release::<8>(en.cast()), 0);
    }
}
