use std::time::Instant;

use eframe::egui;

use super::super::*;

impl SessionHost {
    /// Navigation for copy `i`'s open overlay: from the keyboard (through the hooks) and
    /// mouse while it's the focused copy's, and from its player's controller, with
    /// repeat for held directions. Also closes on a hotkey.
    pub(in super::super) fn gather(&mut self, i: usize, r: Rect) -> (Nav, Vec<egui::Event>, bool) {
        let mut nav = Nav::default();
        let mut events = Vec::new();
        let mut moved = false;
        let screen = self.overlay.panes[i].render.screen_points();
        let ppp = self.overlay.panes[i].render.ppp;
        let canvas = (
            self.overlay.panes[i].render.render.canvas.w,
            self.overlay.panes[i].render.render.canvas.h,
        );
        let hotkeys = self.hotkeys();
        // The PC's keyboard and mouse belong to the focused copy only when Unified Shell
        // / Layout Studio is not active (otherwise `ShellUi` owns the shared input queue
        // even if `self.focus` is on another monitor).
        let kbm_owner = i == *self.focus && !self.shell_active();
        let global_poll = input::allow_global_key_poll();
        let taken = if kbm_owner { input::take() } else { Vec::new() };
        let shift = &mut self.overlay.nav.shift;
        let alt = &mut self.overlay.nav.alt;
        let n = &mut self.overlay.panes[i].nav;
        let mut hook_esc = false;
        let mut hook_close = [false; 4];
        for ev in taken {
            match ev {
                input::Input::Key { vk, down: is_down } => {
                    if vk == 0x10 || vk == 0xA0 || vk == 0xA1 {
                        *shift = is_down;
                        continue;
                    }
                    if vk == 0x12 || vk == 0xA4 || vk == 0xA5 {
                        *alt = is_down;
                        continue;
                    }
                    if !is_down {
                        continue;
                    }
                    let shift_now = *shift || (global_poll && down(VK_SHIFT));
                    let alt_now = *alt || (global_poll && down(VK_MENU));
                    if shift_now
                        && !alt_now
                        && let Some(k) = hotkeys.iter().position(|(on, k)| *on && *k == vk)
                    {
                        nav.close = true;
                        hook_close[k] = true;
                        continue;
                    }
                    match vk {
                        0x26 => nav.up = true,
                        0x28 => nav.down = true,
                        0x25 => nav.left = true,
                        0x27 => nav.right = true,
                        0x0D | 0x20 => nav.select = true,
                        0x2E | 0x58 => nav.second = true,
                        0x59 => nav.third = true,
                        0x1B => {
                            nav.back = true;
                            hook_esc = true;
                        }
                        0x08 => nav.back = true,
                        0x51 | 0x21 => nav.prev_tab = true,
                        0x45 | 0x22 => nav.next_tab = true,
                        0x09 if shift_now => nav.prev_tab = true,
                        0x09 => nav.next_tab = true,
                        _ => {}
                    }
                }
                input::Input::Move { dx, dy } => {
                    n.cursor.x = (n.cursor.x + dx as f32 / ppp).clamp(0.0, screen.x - 1.0);
                    n.cursor.y = (n.cursor.y + dy as f32 / ppp).clamp(0.0, screen.y - 1.0);
                    moved = true;
                    // A click after a move acts: the pointer shows from the move on.
                    n.pointer = true;
                }
                input::Input::Button { left, down } => {
                    // A click while the pointer is hidden only shows it: the player
                    // hasn't seen where it is, so it doesn't act there.
                    if !n.pointer && down {
                        n.pointer = true;
                        n.click_shown = Some(left);
                        events.push(egui::Event::PointerMoved(n.cursor));
                        continue;
                    }
                    if !down && n.click_shown == Some(left) {
                        n.click_shown = None;
                        continue;
                    }
                    if !n.pointer {
                        n.pointer = true;
                        events.push(egui::Event::PointerMoved(n.cursor));
                    }
                    events.push(egui::Event::PointerButton {
                        pos: n.cursor,
                        button: if left {
                            egui::PointerButton::Primary
                        } else {
                            egui::PointerButton::Secondary
                        },
                        pressed: down,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                input::Input::Wheel(d) => events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, d),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                }),
                input::Input::Pos { x, y } => {
                    let next = map_desktop_pos_to_pane(x, y, r, canvas, ppp, screen);
                    if (next - n.cursor).length_sq() > 0.01 || !n.pointer {
                        n.cursor = next;
                        moved = true;
                        n.pointer = true;
                    }
                }
            }
        }
        if moved {
            n.pointer = true;
            events.insert(0, egui::Event::PointerMoved(n.cursor));
        }
        if kbm_owner && global_poll {
            let keys_now = [
                down(VK_TAB as i32),
                down(VK_F3 as i32),
                down(VK_F1 as i32),
                down(VK_F2 as i32),
            ];
            let (poll_back, poll_close) = poll_dismiss_keys(
                hotkeys,
                down(VK_SHIFT),
                down(VK_MENU),
                down(VK_ESCAPE),
                keys_now,
                &mut self.overlay.nav.esc_down,
                &mut self.overlay.nav.close_keys_down,
            );
            nav.back |= poll_back;
            nav.close |= poll_close;
            if hook_esc {
                self.overlay.nav.esc_down = true;
            }
            for k in 0..4 {
                if hook_close[k] {
                    self.overlay.nav.close_keys_down[k] = true;
                }
            }
        } else if kbm_owner {
            // Keep global-poll latches high while monitor-scoped input is active so a later
            // transition back to global polling cannot trigger a false rising edge.
            self.overlay.latch_dismiss_keys();
        }
        let pad = self.pane_pad(i);
        if let Some(&style) = self.pane_styles().get(i) {
            self.overlay.panes[i].overlay.style = style;
        }
        let n = &mut self.overlay.panes[i].nav;
        let pressed = pad & !n.pad_prev;
        n.pad_prev = pad;
        // Held directions repeat after 400 ms, every 110 ms.
        let dirs = pad & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
        let fire = pressed | n.repeat.step(dirs, Instant::now());
        nav.up |= fire & pad::UP != 0;
        nav.down |= fire & pad::DOWN != 0;
        nav.left |= fire & pad::LEFT != 0;
        nav.right |= fire & pad::RIGHT != 0;
        nav.select |= pressed & pad::SOUTH != 0;
        nav.second |= pressed & pad::WEST != 0;
        nav.third |= pressed & pad::NORTH != 0;
        nav.back |= pressed & pad::EAST != 0;
        nav.prev_tab |= pressed & pad::LB != 0;
        nav.next_tab |= pressed & pad::RB != 0;
        // Home only opens the overlay (B goes back and closes, Start closes).
        nav.close |= pressed & pad::START != 0;
        // Controller or keyboard navigation hides the pointer (and its hover) until the
        // mouse moves again.
        if n.pointer && !moved && nav.any() {
            n.pointer = false;
            events.push(egui::Event::PointerGone);
        }
        (nav, events, moved)
    }
}

/// Maps a virtual-desktop pointer position `(x, y)` into pane `r`'s logical egui
/// coordinates (`screen` points at scale `ppp`), scaling if the overlay canvas differs
/// from the physical pane size (e.g. in-game frame rendering).
pub(super) fn map_desktop_pos_to_pane(
    x: i32,
    y: i32,
    r: Rect,
    canvas: (usize, usize),
    ppp: f32,
    screen: egui::Vec2,
) -> egui::Pos2 {
    let pane_w = (r.right - r.left).max(1) as f32;
    let pane_h = (r.bottom - r.top).max(1) as f32;
    let sx = if canvas.0 > 0 {
        canvas.0 as f32 / pane_w
    } else {
        1.0
    };
    let sy = if canvas.1 > 0 {
        canvas.1 as f32 / pane_h
    } else {
        1.0
    };
    let scale = ppp.max(0.01);
    let px = (x - r.left) as f32 * sx / scale;
    let py = (y - r.top) as f32 * sy / scale;
    egui::pos2(
        px.clamp(0.0, (screen.x - 1.0).max(0.0)),
        py.clamp(0.0, (screen.y - 1.0).max(0.0)),
    )
}
