//! F1 in-game settings overlay menu and F3 FPS panel shortcut.
//!
//! Pressing F1 while the game window has focus opens or closes the centered
//! settings panel; while open, `crate::SETTINGS_MENU_OPEN` suppresses game
//! keyboard/mouse-look input so arrow keys, Enter, and Esc drive only the menu.
//! Pressing F3 cycles the top-left FPS/telemetry counter (`ALL -> FPS -> OFF`).

use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(vkey: i32) -> i16;
}

const VK_RETURN: i32 = 0x0D;
const VK_ESCAPE: i32 = 0x1B;
const VK_LEFT: i32 = 0x25;
const VK_UP: i32 = 0x26;
const VK_RIGHT: i32 = 0x27;
const VK_DOWN: i32 = 0x28;
const VK_F1: i32 = 0x70;
const VK_F3: i32 = 0x72;

use crate::fpsbox::{glyph_rows, pixel_bytes_for, write_rgb_pixel};
use crate::host::Host;

const COLUMNS: usize = 54;
const RING: usize = 4;

struct Item {
    var: &'static str,
    label: &'static str,
    values: &'static [(&'static str, &'static str)],
    live: bool,
    about: &'static str,
}

const ITEMS: &[Item] = &[
    Item {
        var: "VICTORY_FSR_FRAMEGEN",
        label: "FSR 3 FRAME GEN X2",
        values: &[("1", "ACTIVO (X2)"), ("0", "APAGADO")],
        live: true,
        about: "DOBLA LOS FPS EN PANTALLA CON INTERPOLACION AMD FSR 3",
    },
    Item {
        var: "VICTORY_FPS_COUNTER",
        label: "PANEL DE FPS (TECLA F3)",
        values: &[("1", "COMPLETO"), ("fps", "SOLO FPS"), ("0", "OCULTO")],
        live: true,
        about: "CAMBIA EN VIVO EL CONTADOR DE ARRIBA A LA IZQUIERDA",
    },
    Item {
        var: "VICTORY_PLANES",
        label: "COMPOSITOR HUD 2 PLANOS",
        values: &[("1", "ACTIVO"), ("0", "SOLO ESCENA")],
        live: true,
        about: "COMPONE LA INTERFAZ Y MENUS SOBRE LA ESCENA SERIES S",
    },
    Item {
        var: "VICTORY_SHADOW_LIFT",
        label: "BRILLO EN SOMBRAS",
        values: &[("0.0", "ORIGINAL"), ("0.06", "SUAVE"), ("0.12", "MEDIO"), ("0.20", "ALTO")],
        live: true,
        about: "ACLARA ZONAS MUY OSCURAS SIN QUEMAR EL HUD NI LUCES",
    },
    Item {
        var: "VICTORY_RENDER_SCALE",
        label: "ESCALA INTERNA (REINICIO)",
        // Measured 29-11: 0.75 (1440x810) and a real 1.0 both die in the
        // title's fatal-error path (+0x2473e88 and +0x2219650, 0x80000003).
        // 1.0 as written here only lifts the own upscaler's floor, which
        // leaves FSR at its own 2/3: 1280x720, the most this build takes.
        values: &[("0.5", "960X540 RAPIDO"), ("1.0", "1280X720 MAXIMO")],
        live: false,
        about: "RESOLUCION INTERNA ANTES DEL REESCALADO A 1920X1080",
    },
    Item {
        var: "VICTORY_WC_NO_BACK",
        label: "SALTAR COPY-BACK WC GRANDE",
        values: &[("1", "ACTIVO (+FPS)"), ("0", "APAGADO")],
        live: true,
        about: "EVITA LEER DE VUELTA BUFFERS WC >= 1 MB CADA FRAME",
    },
    Item {
        var: "VICTORY_HEAP_PASS_ASIDE",
        label: "HEAP BUFFERS EN PARALELO",
        values: &[("1", "ACTIVO (+FPS)"), ("0", "SINCRONO")],
        live: false,
        about: "PREPARA DESCRIPTORES DE BUFFERS EN UN HILO PROPIO",
    },
    Item {
        var: "VICTORY_ASYNC_PRESENT",
        label: "PRESENT ASINCRONO",
        values: &[("1", "ACTIVO (+FPS)"), ("0", "ESPERAR")],
        live: false,
        about: "EL JUEGO GRABA EL SIGUIENTE FRAME MIENTRAS PRESENTA",
    },
];

const ACTIONS: [&str; 2] = [
    "GUARDAR AJUSTES Y CERRAR MENU",
    "RESTAURAR VALORES RECOMENDADOS",
];

struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    width: u32,
    height: u32,
    pitch: u32,
}

// SAFETY: D3D12 resource is free-threaded; mapped pointer is written only under `STATE` lock.
unsafe impl Send for Made {}

struct MenuState {
    open: bool,
    cursor: usize,
    vals: Vec<String>,
    dirty_text: bool,
    status: &'static str,
    made_for: Option<(i32, u32)>,
    ring: Vec<Made>,
    at: usize,
}

static STATE: Mutex<Option<MenuState>> = Mutex::new(None);
static KEYS_STARTED: OnceLock<()> = OnceLock::new();

fn settings_file() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("VICTORY_MENU_FILE")
        && !p.trim().is_empty()
    {
        return Some(std::path::PathBuf::from(p));
    }
    std::env::current_dir()
        .ok()
        .map(|d| d.join("victory-settings.txt"))
}

fn default_val(item: &Item) -> String {
    if let Ok(v) = std::env::var(item.var) {
        let trimmed = v.trim();
        if item.values.iter().any(|(k, _)| *k == trimmed) {
            return trimmed.to_owned();
        }
        if item.var == "VICTORY_SHADOW_LIFT"
            && let Ok(f) = trimmed.parse::<f32>()
        {
            if f <= 0.01 {
                return "0.0".to_owned();
            }
        }
    }
    item.values[0].0.to_owned()
}

fn apply_live(var: &str, val: &str) {
    match var {
        "VICTORY_FSR_FRAMEGEN" => {
            crate::fsr_fg::set_passive(val == "0");
        }
        "VICTORY_FPS_COUNTER" => {
            crate::fpsbox::set_mode_str(val);
        }
        "VICTORY_PLANES" => {
            crate::compose::set_on(val != "0");
        }
        "VICTORY_SHADOW_LIFT" => {
            let f = val.parse::<f32>().unwrap_or(0.0);
            crate::compose::set_shadow_lift(f);
        }
        "VICTORY_WC_NO_BACK" => {
            crate::set_wc_no_back_live(val != "0");
        }
        _ => {}
    }
}

fn save_to_disk(vals: &[String]) -> bool {
    let Some(path) = settings_file() else {
        return false;
    };
    let mut out = String::from("# Ajustes guardados desde el menu F1 de VIctory\r\n");
    for (item, val) in ITEMS.iter().zip(vals.iter()) {
        out.push_str(item.var);
        out.push('=');
        out.push_str(val);
        out.push_str("\r\n");
    }
    std::fs::write(path, out).is_ok()
}

fn focused_ours() -> bool {
    let mut pid = 0u32;
    // SAFETY: plain Win32 query on current foreground window.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid == GetCurrentProcessId()
    }
}

fn ensure_poller() {
    KEYS_STARTED.get_or_init(|| {
        if std::env::var("VICTORY_MENU_OPEN").is_ok_and(|v| v.trim() == "1") {
            let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let st = guard.get_or_insert_with(init_state);
            st.open = true;
            st.dirty_text = true;
            crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
        }
        let _ = std::thread::Builder::new()
            .name("victory-menu".into())
            .spawn(|| {
                const KEYS: [i32; 8] = [
                    VK_F1,
                    VK_F3,
                    VK_UP,
                    VK_DOWN,
                    VK_LEFT,
                    VK_RIGHT,
                    VK_RETURN,
                    VK_ESCAPE,
                ];
                let mut prev = [false; 8];
                loop {
                    std::thread::sleep(Duration::from_millis(12));
                    if !focused_ours() {
                        prev = [false; 8];
                        continue;
                    }
                    let mut now = [false; 8];
                    for (i, &vk) in KEYS.iter().enumerate() {
                        // SAFETY: plain async key query.
                        now[i] = unsafe { GetAsyncKeyState(vk) } < 0;
                    }
                    let edge = |idx: usize| now[idx] && !prev[idx];
                    if edge(1) {
                        let next = crate::fpsbox::cycle_mode();
                        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
                        let st = guard.get_or_insert_with(init_state);
                        if let Some(pos) = ITEMS.iter().position(|it| it.var == "VICTORY_FPS_COUNTER") {
                            st.vals[pos] = next.to_owned();
                            st.dirty_text = true;
                        }
                        let _ = save_to_disk(&st.vals);
                    }
                    if edge(0) {
                        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
                        let st = guard.get_or_insert_with(init_state);
                        st.open = !st.open;
                        st.dirty_text = true;
                        st.status = "";
                        crate::SETTINGS_MENU_OPEN.store(st.open, Ordering::Relaxed);
                    } else if crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) {
                        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
                        let st = guard.get_or_insert_with(init_state);
                        let total = ITEMS.len() + ACTIONS.len();
                        if edge(7) {
                            st.open = false;
                            crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
                        } else if edge(2) {
                            st.cursor = (st.cursor + total - 1) % total;
                            st.dirty_text = true;
                            st.status = "";
                        } else if edge(3) {
                            st.cursor = (st.cursor + 1) % total;
                            st.dirty_text = true;
                            st.status = "";
                        } else if (edge(4) || edge(5)) && st.cursor < ITEMS.len() {
                            let item = &ITEMS[st.cursor];
                            let cur = st.vals[st.cursor].as_str();
                            let idx = item.values.iter().position(|(k, _)| *k == cur).unwrap_or(0);
                            let len = item.values.len();
                            let next_idx = if edge(5) { (idx + 1) % len } else { (idx + len - 1) % len };
                            let next_val = item.values[next_idx].0.to_owned();
                            if item.live {
                                apply_live(item.var, &next_val);
                            }
                            st.vals[st.cursor] = next_val;
                            let saved = save_to_disk(&st.vals);
                            st.status = if item.live {
                                "APLICADO EN VIVO Y GUARDADO"
                            } else if saved {
                                "GUARDADO (SE APLICA AL REINICIAR)"
                            } else {
                                "CAMBIADO"
                            };
                            st.dirty_text = true;
                        } else if edge(6) {
                            if st.cursor < ITEMS.len() {
                                let item = &ITEMS[st.cursor];
                                let cur = st.vals[st.cursor].as_str();
                                let idx = item.values.iter().position(|(k, _)| *k == cur).unwrap_or(0);
                                let next_val = item.values[(idx + 1) % item.values.len()].0.to_owned();
                                if item.live {
                                    apply_live(item.var, &next_val);
                                }
                                st.vals[st.cursor] = next_val;
                                let _ = save_to_disk(&st.vals);
                                st.status = if item.live {
                                    "APLICADO EN VIVO Y GUARDADO"
                                } else {
                                    "GUARDADO (SE APLICA AL REINICIAR)"
                                };
                                st.dirty_text = true;
                            } else if st.cursor == ITEMS.len() {
                                let _ = save_to_disk(&st.vals);
                                st.open = false;
                                crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
                            } else {
                                for (i, item) in ITEMS.iter().enumerate() {
                                    let def = item.values[0].0.to_owned();
                                    if item.live {
                                        apply_live(item.var, &def);
                                    }
                                    st.vals[i] = def;
                                }
                                let _ = save_to_disk(&st.vals);
                                st.status = "VALORES RECOMENDADOS RESTAURADOS";
                                st.dirty_text = true;
                            }
                        }
                    }
                    prev = now;
                }
            });
    });
}

fn init_state() -> MenuState {
    let vals: Vec<String> = ITEMS.iter().map(default_val).collect();
    MenuState {
        open: false,
        cursor: 0,
        vals,
        dirty_text: true,
        status: "",
        made_for: None,
        ring: Vec::new(),
        at: 0,
    }
}

fn pad_line(s: &str) -> String {
    let mut out: String = s.chars().take(COLUMNS).collect();
    let count = out.chars().count();
    if count < COLUMNS {
        out.extend(std::iter::repeat_n(' ', COLUMNS - count));
    }
    out
}

fn format_item_line(selected: bool, label: &str, value_label: &str, live: bool) -> String {
    let prefix = if selected { "> " } else { "  " };
    let tag = if live { "" } else { "*" };
    let right = format!("< {value_label}{tag} >");
    let left_room = COLUMNS.saturating_sub(prefix.len() + right.len() + 1);
    let mut left: String = label.chars().take(left_room).collect();
    let count = left.chars().count();
    if count < left_room {
        left.extend(std::iter::repeat_n(' ', left_room - count));
    }
    pad_line(&format!("{prefix}{left} {right}"))
}

/// row kind: 0 = plain, 1 = header, 2 = selected row, 3 = status/accent
fn build_lines(st: &MenuState) -> Vec<(String, u8)> {
    let mut rows = Vec::with_capacity(ITEMS.len() + ACTIONS.len() + 8);
    let tenths = crate::fpsbox::tenths();
    let fps_str = if tenths != u32::MAX && tenths > 0 {
        if crate::fsr_fg::shown_per_frame() == Some(2) {
            format!("{:.1} FPS (FG X2)", f64::from(tenths) / 10.0)
        } else {
            format!("{:.1} FPS", f64::from(tenths) / 10.0)
        }
    } else {
        "VICTORY".to_owned()
    };
    let header = format!("MENU VICTORY [F1]                    {fps_str:>16}");
    rows.push((pad_line(&header), 1));
    rows.push((pad_line("ARRIBA/ABAJO ELEGIR  IZQ/DER CAMBIAR  ESC CERRAR"), 0));
    rows.push((pad_line("------------------------------------------------------"), 0));
    for (i, item) in ITEMS.iter().enumerate() {
        let selected = st.cursor == i;
        let cur = st.vals[i].as_str();
        let val_label = item
            .values
            .iter()
            .find(|(k, _)| *k == cur)
            .map_or(cur, |(_, lbl)| *lbl);
        rows.push((
            format_item_line(selected, item.label, val_label, item.live),
            if selected { 2 } else { 0 },
        ));
    }
    rows.push((pad_line("------------------------------------------------------"), 0));
    for (j, action) in ACTIONS.iter().enumerate() {
        let idx = ITEMS.len() + j;
        let selected = st.cursor == idx;
        let prefix = if selected { "> " } else { "  " };
        rows.push((
            pad_line(&format!("{prefix}[ {action} ]")),
            if selected { 2 } else { 0 },
        ));
    }
    rows.push((pad_line(""), 0));
    let about = if st.cursor < ITEMS.len() {
        ITEMS[st.cursor].about
    } else if st.cursor == ITEMS.len() {
        "GUARDA EN VICTORY-SETTINGS.TXT Y VUELVE AL JUEGO"
    } else {
        "RESTAURA LA CONFIGURACION OPTIMA PARA ESTA RTX 3060"
    };
    rows.push((pad_line(about), 3));
    let foot = if !st.status.is_empty() {
        st.status
    } else {
        "* REQUIERE REINICIAR  |  F3 CAMBIA CONTADOR FPS"
    };
    rows.push((pad_line(foot), 1));
    rows
}

pub(crate) fn draw(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    (width, height, format): (u32, u32, DXGI_FORMAT),
) {
    ensure_poller();
    if !crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) {
        return;
    }
    let Some(bytes) = pixel_bytes_for(format) else {
        return;
    };
    let scale = (height / 360).clamp(2, 6);
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = guard.get_or_insert_with(init_state);
    if !st.open {
        return;
    }
    let made_for = Some((format.0, scale));
    if st.made_for != made_for {
        std::mem::forget(std::mem::take(&mut st.ring));
        st.made_for = made_for;
        st.at = 0;
        st.dirty_text = true;
    }
    if st.dirty_text || st.ring.is_empty() {
        let lines = build_lines(st);
        let pad = 4 * scale;
        let w = 2 * pad + (COLUMNS as u32 * 6 - 1) * scale;
        let h = 2 * pad + (lines.len() as u32 * 9 - 2) * scale;
        let pitch = (w as usize * bytes).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize);
        let at = if st.ring.len() < RING {
            let Some((buffer, data)) = host.shared_buffer((pitch * h as usize) as u64) else {
                return;
            };
            st.ring.push(Made {
                buffer,
                data,
                width: w,
                height: h,
                pitch: pitch as u32,
            });
            st.ring.len() - 1
        } else {
            (st.at + 1) % RING
        };
        let m = &st.ring[at];
        if (m.width, m.height, m.pitch) != (w, h, pitch as u32) {
            return;
        }
        // SAFETY: mapped shared buffer of `pitch * h` bytes owned by `st.ring[at]`.
        let out = unsafe { std::slice::from_raw_parts_mut(m.data, pitch * h as usize) };
        let bg = (0.04, 0.05, 0.07);
        let border = (0.95, 0.78, 0.18);
        let row_hi_bg = (0.14, 0.18, 0.26);
        for y in 0..h as usize {
            let on_border = y < scale as usize || y >= (h - scale) as usize;
            for x in 0..w as usize {
                let edge = on_border || x < scale as usize || x >= (w - scale) as usize;
                let col = if edge { border } else { bg };
                let to = y * pitch + x * bytes;
                write_rgb_pixel(format, col, &mut out[to..to + bytes]);
            }
        }
        for (line_idx, (text, kind)) in lines.iter().enumerate() {
            let row_y0 = pad + line_idx as u32 * 9 * scale;
            if *kind == 2 {
                for y in row_y0.saturating_sub(scale)..(row_y0 + 8 * scale).min(h - scale) {
                    for x in (2 * scale)..(w - 2 * scale) {
                        let to = y as usize * pitch + x as usize * bytes;
                        write_rgb_pixel(format, row_hi_bg, &mut out[to..to + bytes]);
                    }
                }
            }
            let fg = match kind {
                1 => (1.0, 0.88, 0.22),
                2 => (0.35, 0.95, 1.0),
                3 => (0.72, 0.86, 0.96),
                _ => (0.92, 0.93, 0.95),
            };
            for (ch_idx, ch) in text.chars().enumerate() {
                if ch == ' ' {
                    continue;
                }
                let rows_bits = glyph_rows(ch.to_ascii_uppercase());
                for (r, bits) in rows_bits.into_iter().enumerate() {
                    if bits == 0 {
                        continue;
                    }
                    for c in 0..5u32 {
                        if (bits >> (4 - c)) & 1 == 0 {
                            continue;
                        }
                        let x0 = pad + (ch_idx as u32 * 6 + c) * scale;
                        let y0 = row_y0 + r as u32 * scale;
                        for y in y0..(y0 + scale) {
                            for x in x0..(x0 + scale) {
                                let to = y as usize * pitch + x as usize * bytes;
                                write_rgb_pixel(format, fg, &mut out[to..to + bytes]);
                            }
                        }
                    }
                }
            }
        }
        st.at = at;
        st.dirty_text = false;
    }
    let Some(m) = st.ring.get(st.at) else {
        return;
    };
    if m.width > width || m.height > height {
        return;
    }
    let dst_x = (width - m.width) / 2;
    let dst_y = (height - m.height) / 2;
    // SAFETY: `back` is in COPY_DEST state on `list`, and `(dst_x, dst_y, m.width, m.height)` fits inside `back`.
    unsafe {
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&m.buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: m.width,
                        Height: m.height,
                        Depth: 1,
                        RowPitch: m.pitch,
                    },
                },
            },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(back),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.CopyTextureRegion(&to, dst_x, dst_y, 0, &from, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_lines_have_fixed_width_and_known_glyphs() {
        let st = init_state();
        let lines = build_lines(&st);
        assert!(lines.len() >= ITEMS.len() + ACTIONS.len() + 4);
        for (line, _) in &lines {
            assert_eq!(line.chars().count(), COLUMNS, "line width mismatch: {line:?}");
            for c in line.chars().filter(|&c| c != ' ') {
                assert!(
                    glyph_rows(c.to_ascii_uppercase()).iter().any(|&r| r != 0),
                    "missing glyph for {c:?} in {line:?}"
                );
            }
        }
    }
}
