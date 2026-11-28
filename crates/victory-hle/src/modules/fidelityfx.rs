//! `amd_fidelityfx_loader_xbox.dll`: the title's FidelityFX API, five
//! functions over chains of descriptions, each starting with a type id and
//! the next one's address. When FSR 3 frame generation (`VICTORY_FSR_FRAMEGEN=1`)
//! is enabled, the title's imports of `amd_fidelityfx_loader_xbox.dll` are
//! bound through [`Interpose`]:
//! 1. `ffxCreateContext` clamps `CREATE_UPSCALE` `(max_render, max_output)` to
//!    the Series S shipping table dimensions (`1280x720 -> 1920x1080`) while
//!    calling the Xbox DLL so context creation succeeds even when
//!    `VICTORY_RENDER_SCALE` is `0.5` (`960x540 -> 1920x1080`), preventing the
//!    title's divide-by-zero crash when an upscaler context fails.
//! 2. `ffxDispatch` runs our linear upscale pass (`colour -> output`) and
//!    captures `depth`, `motion_vectors`, camera parameters and the pre-HUD
//!    scene colour for FSR 3 Frame Generation x2.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use victory_gpu::fsr_fg::{self, Camera, Upscale};
use victory_gpu::object::Object;
use victory_loader::{ImportResolver, Provenance, Resolution};
use victory_pe::ImportSymbol;

/// The DLL the title imports the API from.
pub const LOADER_DLL: &str = "amd_fidelityfx_loader_xbox.dll";

const OK: u32 = 0;
const PARAMETER: u32 = 6;

const CREATE_UPSCALE: u64 = 0x1_0000;
const DISPATCH_UPSCALE: u64 = 0x1_0001;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Header {
    kind: u64,
    next: *mut Header,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    message: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Resource {
    resource: *mut c_void,
    description: [u32; 8],
    state: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct DispatchUpscale {
    header: Header,
    list: *mut c_void,
    resources: [Resource; 7],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    render_size: [u32; 2],
    upscale_size: [u32; 2],
    enable_sharpening: u8,
    sharpness: f32,
    frame_time_delta: f32,
    pre_exposure: f32,
    reset: u8,
    camera_near: f32,
    camera_far: f32,
    camera_fov_angle_vertical: f32,
    view_space_to_meters_factor: f32,
    flags: u32,
}

const _: () = assert!(size_of::<CreateUpscale>() == 0x30);
const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<DispatchUpscale>() == 0x1b0);

type Create = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
type Call = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;

static ORIGINALS: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];
const NAMES: [&str; 5] = [
    "ffxCreateContext",
    "ffxDestroyContext",
    "ffxConfigure",
    "ffxQuery",
    "ffxDispatch",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Created {
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    clamped: bool,
}

static CONTEXTS: Mutex<Option<HashMap<usize, Created>>> = Mutex::new(None);

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// Binds the title's imports of [`LOADER_DLL`] to our interposer when FSR 3
/// frame generation is enabled (`VICTORY_FSR_FRAMEGEN=1`), or when
/// `VICTORY_RENDER_SCALE` is used without `VICTORY_OWN_UPSCALER=1` so the
/// shipping FSR4 context creation never fails on custom render scales.
pub struct Interpose<'a> {
    pub inner: &'a dyn ImportResolver,
}

fn should_interpose() -> bool {
    if std::env::var_os("VICTORY_UPSCALE").is_some_and(|v| v == "title") {
        return false;
    }
    fsr_fg::serving()
        || (std::env::var_os("VICTORY_RENDER_SCALE").is_some()
            && !std::env::var_os("VICTORY_OWN_UPSCALER").is_some_and(|v| v != "0"))
}

impl ImportResolver for Interpose<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        if !dll.eq_ignore_ascii_case(LOADER_DLL) || !should_interpose() {
            return found;
        }
        match (&found, symbol) {
            (&Resolution::Found { address, .. }, ImportSymbol::Name { name, .. }) => {
                match interpose(name, address) {
                    Some(ours) => Resolution::Found {
                        address: ours,
                        provenance: Provenance::Hle,
                    },
                    None => found,
                }
            }
            _ => found,
        }
    }
}

fn interpose(name: &str, original: usize) -> Option<usize> {
    let i = NAMES.iter().position(|n| *n == name)?;
    ORIGINALS[i].store(original, Relaxed);
    let ours = [
        ffxCreateContext as *const () as usize,
        ffxDestroyContext as *const () as usize,
        ffxConfigure as *const () as usize,
        ffxQuery as *const () as usize,
        ffxDispatch as *const () as usize,
    ][i];
    tracing::info!(
        name,
        original = format_args!("{original:#x}"),
        "FidelityFX: the title's import goes through ours (upscale + FSR 3 frame generation)"
    );
    Some(ours)
}

fn original(i: usize) -> Option<*const ()> {
    let address = ORIGINALS[i].load(Relaxed);
    (address != 0).then_some(address as *const ())
}

fn contexts<T>(f: impl FnOnce(&mut HashMap<usize, Created>) -> T) -> T {
    let mut contexts = CONTEXTS.lock().unwrap_or_else(|e| e.into_inner());
    f(contexts.get_or_insert_with(HashMap::new))
}

const SHIPPING_MAX_OUTPUT: [u32; 2] = [1920, 1080];
const SHIPPING_MAX_RENDER: [u32; 2] = [1280, 720];

fn shipping_sizes(render: [u32; 2], output: [u32; 2]) -> Option<([u32; 2], [u32; 2])> {
    ((render, output) != (SHIPPING_MAX_RENDER, SHIPPING_MAX_OUTPUT)
        && (render, output) != (SHIPPING_MAX_OUTPUT, SHIPPING_MAX_OUTPUT))
        .then_some((SHIPPING_MAX_RENDER, SHIPPING_MAX_OUTPUT))
}

extern "C" fn ffxCreateContext(
    context: *mut *mut c_void,
    desc: *mut Header,
    memory: *const c_void,
) -> u32 {
    let Some(create) = original(0) else {
        return PARAMETER;
    };
    // SAFETY: the title's own function, with its arguments.
    let call =
        |desc: *mut Header| unsafe { std::mem::transmute::<*const (), Create>(create)(context, desc, memory) };
    // SAFETY: the title passes a chain of descriptions.
    let upscaler = !desc.is_null() && unsafe { (*desc).kind } == CREATE_UPSCALE;
    if !upscaler {
        return call(desc);
    }
    // SAFETY: an upscaler description, by its type.
    let asked = unsafe { desc.cast::<CreateUpscale>().read() };
    let shipping = shipping_sizes(asked.max_render, asked.max_output);
    let clamped = shipping.is_some();
    let code = if let Some((render, output)) = shipping {
        let mut fitted = asked;
        fitted.max_render = render;
        fitted.max_output = output;
        // SAFETY: the title's description, rewritten for the call and put back.
        unsafe { desc.cast::<CreateUpscale>().write(fitted) };
        let code = call(desc);
        // SAFETY: as above.
        unsafe { desc.cast::<CreateUpscale>().write(asked) };
        tracing::info!(
            asked_render = ?asked.max_render,
            asked_output = ?asked.max_output,
            made_render = ?fitted.max_render,
            made_output = ?fitted.max_output,
            code,
            "FidelityFX: the title's upscaler made at shipping sizes; our pass upscales from asked render size"
        );
        code
    } else {
        call(desc)
    };
    if code != OK || context.is_null() {
        tracing::warn!(
            code,
            max_render = ?asked.max_render,
            max_output = ?asked.max_output,
            "FidelityFX: the title's upscaler context creation failed"
        );
        return code;
    }
    // SAFETY: the context was made.
    let handle = unsafe { *context } as usize;
    let created = Created {
        flags: asked.flags,
        max_render: asked.max_render,
        max_output: asked.max_output,
        clamped,
    };
    tracing::info!(
        context = format_args!("{handle:#x}"),
        flags = format_args!("{:#x}", created.flags),
        max_render = ?created.max_render,
        max_output = ?created.max_output,
        "FidelityFX: the title made its upscaler"
    );
    contexts(|c| c.insert(handle, created));
    code
}

extern "C" fn ffxDestroyContext(context: *mut *mut c_void, memory: *const c_void) -> u32 {
    let Some(destroy) = original(1) else {
        return PARAMETER;
    };
    if !context.is_null() {
        // SAFETY: the title passes its context.
        let handle = unsafe { *context } as usize;
        contexts(|c| c.remove(&handle));
    }
    // SAFETY: the title's own function, with its arguments.
    unsafe { std::mem::transmute::<*const (), Destroy>(destroy)(context, memory) }
}

extern "C" fn ffxConfigure(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(configure) = original(2) else {
        return PARAMETER;
    };
    // SAFETY: the title's own function, with its arguments.
    unsafe { std::mem::transmute::<*const (), Call>(configure)(context, desc) }
}

extern "C" fn ffxQuery(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(query) = original(3) else {
        return PARAMETER;
    };
    // SAFETY: the title's own function, with its arguments.
    unsafe { std::mem::transmute::<*const (), Call>(query)(context, desc) }
}

extern "C" fn ffxDispatch(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(dispatch) = original(4) else {
        return PARAMETER;
    };
    // SAFETY: the title's own function, with its arguments.
    let own = || unsafe { std::mem::transmute::<*const (), Call>(dispatch)(context, desc) };
    if context.is_null() || desc.is_null() {
        return own();
    }
    // SAFETY: the title passes a description and its context.
    let (kind, handle) = unsafe { ((*desc).kind, *context as usize) };
    if kind != DISPATCH_UPSCALE {
        return own();
    }
    let created = contexts(|c| c.get(&handle).copied()).unwrap_or(Created {
        flags: fsr_fg::FFX_DEPTH_INVERTED
            | fsr_fg::FFX_DEPTH_INFINITE
            | fsr_fg::FFX_MOTION_VECTORS_JITTER_CANCELLATION,
        max_render: SHIPPING_MAX_RENDER,
        max_output: SHIPPING_MAX_OUTPUT,
        clamped: false,
    });
    // SAFETY: an upscaling, by its type.
    let d = unsafe { desc.cast::<DispatchUpscale>().read() };
    first_dispatch(&d, &created);
    let up = upscale(&d, &created, handle);
    if fsr_fg::upscale_and_note(&up) {
        return OK;
    }
    if created.clamped {
        once!(
            warn,
            "FidelityFX: could not record upscale on a clamped context; skipping title FSR4 dispatch"
        );
        return OK;
    }
    own()
}

fn first_dispatch(d: &DispatchUpscale, created: &Created) {
    once!(
        info,
        render = ?d.render_size,
        output = ?d.upscale_size,
        max_render = ?created.max_render,
        max_output = ?created.max_output,
        create_flags = format_args!("{:#x}", created.flags),
        flags = format_args!("{:#x}", d.flags),
        jitter = ?d.jitter,
        motion_vector_scale = ?d.motion_scale,
        near = d.camera_near,
        far = d.camera_far,
        fov = d.camera_fov_angle_vertical,
        frame_ms = d.frame_time_delta,
        pre_exposure = d.pre_exposure,
        reset = d.reset != 0,
        "FidelityFX: the title's first upscale dispatch"
    );
}

fn upscale(d: &DispatchUpscale, created: &Created, context: usize) -> Upscale {
    let output = if d.upscale_size == [0, 0] {
        created.max_output
    } else {
        d.upscale_size
    };
    Upscale {
        context,
        list: d.list.cast::<Object>().cast_const(),
        resources: d
            .resources
            .map(|r| (r.resource.cast::<Object>().cast_const(), r.state)),
        camera: Camera {
            jitter: d.jitter,
            motion_scale: d.motion_scale,
            render: d.render_size,
            output,
            near: d.camera_near,
            far: d.camera_far,
            fov_y: d.camera_fov_angle_vertical,
            reset: d.reset != 0,
            flags: created.flags,
        },
        pre_exposure: d.pre_exposure,
        frame_ms: d.frame_time_delta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;
    use std::ptr::null_mut;

    #[test]
    fn descriptions_lay_out_as_the_sdk() {
        assert_eq!(offset_of!(CreateUpscale, flags), 0x10);
        assert_eq!(offset_of!(CreateUpscale, max_output), 0x1c);
        assert_eq!(offset_of!(Resource, state), 0x28);
        assert_eq!(offset_of!(DispatchUpscale, list), 0x10);
        assert_eq!(offset_of!(DispatchUpscale, resources), 0x18);
        assert_eq!(offset_of!(DispatchUpscale, jitter), 0x168);
        assert_eq!(offset_of!(DispatchUpscale, render_size), 0x178);
        assert_eq!(offset_of!(DispatchUpscale, upscale_size), 0x180);
        assert_eq!(offset_of!(DispatchUpscale, enable_sharpening), 0x188);
        assert_eq!(offset_of!(DispatchUpscale, frame_time_delta), 0x190);
        assert_eq!(offset_of!(DispatchUpscale, reset), 0x198);
        assert_eq!(offset_of!(DispatchUpscale, camera_near), 0x19c);
        assert_eq!(offset_of!(DispatchUpscale, flags), 0x1ac);
    }

    #[test]
    fn contexts_are_made_at_the_shipping_sizes() {
        let shipping = Some(([1280, 720], [1920, 1080]));
        assert_eq!(shipping_sizes([960, 540], [1920, 1080]), shipping);
        assert_eq!(shipping_sizes([1706, 960], [2560, 1440]), shipping);
        assert_eq!(shipping_sizes([1280, 720], [1920, 1080]), None);
        assert_eq!(shipping_sizes([1920, 1080], [1920, 1080]), None);
    }

    struct Fixed;
    impl ImportResolver for Fixed {
        fn resolve(&self, dll: &str, _: &ImportSymbol) -> Resolution {
            if dll.eq_ignore_ascii_case(LOADER_DLL) {
                Resolution::Found {
                    address: 0x1234,
                    provenance: Provenance::Title,
                }
            } else {
                Resolution::Missing
            }
        }
    }

    #[test]
    fn without_switch_the_titles_own_binds() {
        let name = |n: &str| ImportSymbol::Name {
            hint: 0,
            name: n.into(),
        };
        let interposed = Interpose { inner: &Fixed };
        assert_eq!(interposed.resolve("other.dll", &name("ffxDispatch")), Resolution::Missing);
        assert_eq!(interpose("ffxGetVersion", 1), None);
        assert!(interpose("ffxQuery", 0x5678).is_some());
        assert_eq!(original(3), Some(0x5678 as *const ()));
        ORIGINALS[3].store(0, Relaxed);
    }
}
