use eframe::egui::{Key, Pos2, Rect, Vec2, pos2, vec2};
use peerparty_protocol::session::PaneSlot;

use super::ShellTab;
use peerparty_launcher_ui_kit::shell_chrome::{BOTTOM_BAR_H, TOP_BAR_H};

/// Computes the eased stage rectangle for `tab` at zoom progress `t` (`0.0` = fullscreen,
/// `1.0` = fully zoomed out). Preserves monitor aspect ratio cleanly so game panes never distort.
pub fn compute_stage_rect(screen: Vec2, tab: ShellTab, t: f32) -> Rect {
    compute_stage_rect_for_aspect(screen, screen.x / screen.y.max(1.0), tab, t)
}

/// Computes the eased stage rectangle for `tab` at zoom progress `t` (`0.0` = fullscreen,
/// `1.0` = fully zoomed out), fitting a previewed monitor with aspect ratio `stage_aspect`
/// inside the host `screen` without stretching panes across mixed-aspect displays.
pub fn compute_stage_rect_for_aspect(
    screen: Vec2,
    stage_aspect: f32,
    tab: ShellTab,
    t: f32,
) -> Rect {
    let t = t.clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - t).powi(3);
    let full = Rect::from_min_size(Pos2::ZERO, screen);
    if ease <= 0.001 || screen.x <= 1.0 || screen.y <= 1.0 {
        return full;
    }
    let aspect = if stage_aspect.is_finite() && stage_aspect > 0.0 {
        stage_aspect.clamp(0.1, 10.0)
    } else {
        screen.x / screen.y
    };
    let target = match tab {
        ShellTab::Layout => {
            let pad_x = (screen.x * 0.045).clamp(20.0, 60.0);
            let top = TOP_BAR_H + 62.0;
            let bottom = BOTTOM_BAR_H + 20.0;
            let avail_w = (screen.x - pad_x * 2.0).max(240.0);
            let avail_h = (screen.y - top - bottom).max(160.0);
            let (w, h) = fit_in(avail_w, avail_h, aspect);
            let x = (screen.x - w) * 0.5;
            let y = top + (avail_h - h) * 0.5;
            Rect::from_min_size(pos2(x, y), vec2(w, h))
        }
        ShellTab::Library => {
            // Library uses the full workspace below the top bar so the game grid + details
            // drawer have 100% breathing room; tuck the stage cleanly behind the top bar.
            Rect::from_min_size(pos2(screen.x * 0.5, TOP_BAR_H), vec2(1.0, 1.0))
        }
        ShellTab::Players | ShellTab::Settings => {
            // Full Players & Settings pages get a generous right-side panel while the
            // live game stage stays clearly visible beside them.
            let pad = (screen.x * 0.022).clamp(16.0, 32.0);
            let top = TOP_BAR_H + 16.0;
            let bottom = BOTTOM_BAR_H + 14.0;
            let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
            let avail_w = (screen.x - panel_w - pad * 3.0).max(220.0);
            let avail_h = (screen.y - top - bottom).max(160.0);
            let (w, h) = fit_in(avail_w, avail_h, aspect);
            let x = pad + (avail_w - w) * 0.5;
            let y = top + (avail_h - h) * 0.5;
            Rect::from_min_size(pos2(x, y), vec2(w, h))
        }
        _ => {
            let pad = (screen.x * 0.022).clamp(16.0, 32.0);
            let top = TOP_BAR_H + 16.0;
            let bottom = BOTTOM_BAR_H + 14.0;
            let panel_w = (screen.x * 0.36).clamp(350.0, 490.0);
            let avail_w = (screen.x - panel_w - pad * 3.0).max(240.0);
            let avail_h = (screen.y - top - bottom).max(160.0);
            let (w, h) = fit_in(avail_w, avail_h, aspect);
            let x = pad + (avail_w - w) * 0.5;
            let y = top + (avail_h - h) * 0.5;
            Rect::from_min_size(pos2(x, y), vec2(w, h))
        }
    };
    let lerp = |a: f32, b: f32| a + (b - a) * ease;
    Rect::from_min_max(
        pos2(
            lerp(full.left(), target.left()),
            lerp(full.top(), target.top()),
        ),
        pos2(
            lerp(full.right(), target.right()),
            lerp(full.bottom(), target.bottom()),
        ),
    )
}

fn fit_in(avail_w: f32, avail_h: f32, aspect: f32) -> (f32, f32) {
    if avail_w / avail_h.max(1.0) > aspect {
        let h = avail_h;
        (h * aspect, h)
    } else {
        let w = avail_w;
        (w, w / aspect.max(0.1))
    }
}

/// Maps a normalized `PaneSlot` rectangle (`0..=NORM_SCALE`) into `stage_rect` logical
/// points, clamped strictly inside `stage_rect`.
pub fn map_slot_to_stage(slot: &PaneSlot, stage_rect: Rect) -> Rect {
    let scale = f32::from(peerparty_protocol::session::NORM_SCALE);
    let r = slot.rect;
    let x0 = stage_rect.left() + (f32::from(r.x) / scale) * stage_rect.width();
    let y0 = stage_rect.top() + (f32::from(r.y) / scale) * stage_rect.height();
    let w = ((f32::from(r.w) / scale) * stage_rect.width()).max(0.0);
    let h = ((f32::from(r.h) / scale) * stage_rect.height()).max(0.0);
    Rect::from_min_size(pos2(x0, y0), vec2(w, h)).intersect(stage_rect)
}

/// Translates a Win32/X11 virtual key into an `egui::Key` for full text & keyboard navigation
/// inside the launcher shell and in-game Unified Shell.
pub fn vk_to_key(vk: u32) -> Option<Key> {
    Some(match vk {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::ArrowLeft,
        0x26 => Key::ArrowUp,
        0x27 => Key::ArrowRight,
        0x28 => Key::ArrowDown,
        0x2D => Key::Insert,
        0x2E => Key::Delete,
        0x30 | 0x60 => Key::Num0,
        0x31 | 0x61 => Key::Num1,
        0x32 | 0x62 => Key::Num2,
        0x33 | 0x63 => Key::Num3,
        0x34 | 0x64 => Key::Num4,
        0x35 | 0x65 => Key::Num5,
        0x36 | 0x66 => Key::Num6,
        0x37 | 0x67 => Key::Num7,
        0x38 | 0x68 => Key::Num8,
        0x39 | 0x69 => Key::Num9,
        0x41 => Key::A,
        0x42 => Key::B,
        0x43 => Key::C,
        0x44 => Key::D,
        0x45 => Key::E,
        0x46 => Key::F,
        0x47 => Key::G,
        0x48 => Key::H,
        0x49 => Key::I,
        0x4A => Key::J,
        0x4B => Key::K,
        0x4C => Key::L,
        0x4D => Key::M,
        0x4E => Key::N,
        0x4F => Key::O,
        0x50 => Key::P,
        0x51 => Key::Q,
        0x52 => Key::R,
        0x53 => Key::S,
        0x54 => Key::T,
        0x55 => Key::U,
        0x56 => Key::V,
        0x57 => Key::W,
        0x58 => Key::X,
        0x59 => Key::Y,
        0x5A => Key::Z,
        0x70 => Key::F1,
        0x71 => Key::F2,
        0x72 => Key::F3,
        0x73 => Key::F4,
        0x74 => Key::F5,
        0x75 => Key::F6,
        0x76 => Key::F7,
        0x77 => Key::F8,
        0x78 => Key::F9,
        0x79 => Key::F10,
        0x7A => Key::F11,
        0x7B => Key::F12,
        0xBB => Key::Plus,
        0xBC => Key::Comma,
        0xBD => Key::Minus,
        0xBE => Key::Period,
        0xBF => Key::Slash,
        0xDB => Key::OpenBracket,
        0xDD => Key::CloseBracket,
        _ => return None,
    })
}

/// Translates a pressed VK + modifier state into printable text for search, room codes, and
/// settings fields inside the in-game Unified Shell.
pub(super) fn vk_to_text(vk: u32, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
    // Allow AltGr (Ctrl+Alt on European layouts) while skipping plain Ctrl or Alt shortcuts.
    if ctrl ^ alt {
        return None;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyState, MapVirtualKeyW, ToUnicode,
        };
        let mut state = [0u8; 256];
        if shift {
            state[0x10] = 0x80;
        }
        if ctrl && alt {
            state[0x11] = 0x80;
            state[0x12] = 0x80;
        }
        if unsafe { GetKeyState(0x14) } & 1 != 0 {
            state[0x14] = 0x01; // Caps Lock
        }
        if unsafe { GetKeyState(0x90) } & 1 != 0 {
            state[0x90] = 0x01; // Num Lock
        }
        let scan = unsafe { MapVirtualKeyW(vk, 0) };
        let mut buf = [0u16; 8];
        // Flag 0x04 preserves kernel dead-key state instead of mutating it.
        let n = unsafe {
            ToUnicode(
                vk,
                scan,
                state.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as i32,
                0x04,
            )
        };
        if n > 0 {
            let s = String::from_utf16_lossy(&buf[..n as usize]);
            let clean: String = s.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        let ch = match vk {
            0x20 => ' ',
            0x30..=0x39 => {
                let d = (vk - 0x30) as usize;
                if shift {
                    b")!@#$%^&*("[d] as char
                } else {
                    (b'0' + d as u8) as char
                }
            }
            0x41..=0x5A => {
                let base = if shift { b'A' } else { b'a' };
                (base + (vk - 0x41) as u8) as char
            }
            0x60..=0x69 => (b'0' + (vk - 0x60) as u8) as char,
            0xBD => {
                if shift {
                    '_'
                } else {
                    '-'
                }
            }
            0xBB => {
                if shift {
                    '+'
                } else {
                    '='
                }
            }
            0xBC => {
                if shift {
                    '<'
                } else {
                    ','
                }
            }
            0xBE => {
                if shift {
                    '>'
                } else {
                    '.'
                }
            }
            0xBF => {
                if shift {
                    '?'
                } else {
                    '/'
                }
            }
            0xBA => {
                if shift {
                    ':'
                } else {
                    ';'
                }
            }
            0xDE => {
                if shift {
                    '"'
                } else {
                    '\''
                }
            }
            0xDB => {
                if shift {
                    '{'
                } else {
                    '['
                }
            }
            0xDD => {
                if shift {
                    '}'
                } else {
                    ']'
                }
            }
            0xDC => {
                if shift {
                    '|'
                } else {
                    '\\'
                }
            }
            _ => return None,
        };
        Some(ch.to_string())
    }
}
