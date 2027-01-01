use std::time::Instant;

use eframe::egui;

use super::super::*;
use peerparty_input::pad;

impl OverlayController {
    /// Navigation for copy `i`'s open overlay: from the keyboard (through the hooks) and
    /// mouse while it's the focused copy's, and from its player's controller, with
    /// repeat for held directions. Also closes on a hotkey.
    pub(in super::super) fn gather(
        &mut self,
        i: usize,
        r: Rect,
        kbm_owner: bool,
        hotkeys: [(bool, u32); 4],
        pad: u32,
        style: Option<pad::Style>,
    ) -> (Nav, Vec<egui::Event>, bool) {
        let mut nav = Nav::default();
        let mut events = Vec::new();
        let mut moved = false;
        let Some(pane) = self.panes.get_mut(i) else {
            return (Nav::default(), Vec::new(), false);
        };
        let screen = pane.render.screen_points();
        let ppp = pane.render.ppp;
        let canvas = (pane.render.render.canvas.w, pane.render.render.canvas.h);
        let global_poll = input::allow_global_key_poll();
        let taken = if kbm_owner { input::take() } else { Vec::new() };
        let shift = &mut self.nav.shift;
        let alt = &mut self.nav.alt;
        let n = &mut pane.nav;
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
                        if let Some(slot) = hook_close.get_mut(k) {
                            *slot = true;
                        }
                        continue;
                    }
                    match vk {
                        0x26 => nav.dir.up = true,
                        0x28 => nav.dir.down = true,
                        0x25 => nav.dir.left = true,
                        0x27 => nav.dir.right = true,
                        0x0D | 0x20 => nav.act.select = true,
                        0x2E | 0x58 => nav.act.second = true,
                        0x59 => nav.act.third = true,
                        0x1B => {
                            nav.act.back = true;
                            hook_esc = true;
                        }
                        0x08 => nav.act.back = true,
                        0x51 | 0x21 => nav.prev_tab = true,
                        0x45 | 0x22 => nav.next_tab = true,
                        0x09 if shift_now => nav.prev_tab = true,
                        0x09 => nav.next_tab = true,
                        _ => {}
                    }
                }
                input::Input::Move { dx, dy } => {
                    let scale = ppp.max(0.01);
                    n.cursor.x =
                        (n.cursor.x + dx as f32 / scale).clamp(0.0, (screen.x - 1.0).max(0.0));
                    n.cursor.y =
                        (n.cursor.y + dy as f32 / scale).clamp(0.0, (screen.y - 1.0).max(0.0));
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
            if events.is_empty() {
                events.push(egui::Event::PointerMoved(n.cursor));
            } else {
                let mut out = Vec::with_capacity(events.len() + 1);
                out.push(egui::Event::PointerMoved(n.cursor));
                out.extend(events);
                events = out;
            }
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
                &mut self.nav.esc_down,
                &mut self.nav.close_keys_down,
            );
            nav.act.back |= poll_back;
            nav.close |= poll_close;
            if hook_esc {
                self.nav.esc_down.latch();
            }
            for (k, &closed) in hook_close.iter().enumerate() {
                if closed {
                    self.nav.close_keys_down.latch(k);
                }
            }
        } else if kbm_owner {
            // Keep global-poll latches high while monitor-scoped input is active so a later
            // transition back to global polling cannot trigger a false rising edge.
            self.latch_dismiss_keys();
        }
        let Some(pane) = self.panes.get_mut(i) else {
            return (nav, events, moved);
        };
        if let Some(style) = style {
            pane.overlay.style = style;
        }
        let n = &mut pane.nav;
        let pressed = peerparty_ui_kit::nav::rising_edges(pad, &mut n.pad_prev);
        // Held directions repeat after 400 ms, every 110 ms.
        let dirs = pad & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
        let fire = pressed | n.repeat.step(dirs, Instant::now());
        nav.dir.up |= fire & pad::UP != 0;
        nav.dir.down |= fire & pad::DOWN != 0;
        nav.dir.left |= fire & pad::LEFT != 0;
        nav.dir.right |= fire & pad::RIGHT != 0;
        nav.act.select |= pressed & pad::SOUTH != 0;
        nav.act.second |= pressed & pad::WEST != 0;
        nav.act.third |= pressed & pad::NORTH != 0;
        nav.act.back |= pressed & pad::EAST != 0;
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
    let pane_w = r.right.saturating_sub(r.left).max(1) as f32;
    let pane_h = r.bottom.saturating_sub(r.top).max(1) as f32;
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
    let px = x.saturating_sub(r.left) as f32 * sx / scale;
    let py = y.saturating_sub(r.top) as f32 * sy / scale;
    egui::pos2(
        px.clamp(0.0, (screen.x - 1.0).max(0.0)),
        py.clamp(0.0, (screen.y - 1.0).max(0.0)),
    )
}
