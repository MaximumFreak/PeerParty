use std::time::{Duration, Instant};

use egui::{self, Color32, Pos2, Rect, Stroke, Vec2, vec2};

use super::*;

struct FrameInput<'a> {
    screen: Vec2,
    time: f64,
    events: Vec<egui::Event>,
    info: &'a StudioInfo,
    pressed_now: bool,
    released_now: bool,
    want_pointer: bool,
}

impl LayoutStudio {
    pub(super) fn tick_inner(
        &mut self,
        bounds: ScreenRect,
        overlay_scale: f32,
        time: f64,
        pad: StudioPad,
        info: &StudioInfo,
        gpu_mode: bool,
    ) -> (
        Vec<StudioAction>,
        Option<(peerparty_gfx::gpu_egui::EguiLayer, egui::TexturesDelta)>,
    ) {
        if !self.active {
            return (Vec::new(), None);
        }
        if input::pending() && self.last_frame.elapsed() < FRAME_GAP {
            return (Vec::new(), None);
        }
        self.ensure_fonts();
        let w = (bounds.right - bounds.left).max(1) as usize;
        let h = (bounds.bottom - bounds.top).max(1) as usize;
        let ppp = scale_for(h as f32, overlay_scale);
        self.fit(w, h, ppp);
        let screen = self.screen_points();

        let mut actions = Vec::new();
        let (events, moved, pressed_now, released_now, mut close_asked) =
            self.poll_input_events(bounds, screen, ppp, info, &mut actions);

        if self.handle_pad(pad, info, &mut actions) {
            close_asked = true;
        }

        if close_asked {
            self.finish_drag(&mut actions);
            if self.pad.moving {
                self.pad.moving = false;
                actions.push(StudioAction::Commit(self.slots.clone()));
            }
            if self.slots != self.initial {
                actions.push(StudioAction::Save(self.slots.clone()));
            }
            actions.push(StudioAction::Close);
            return (actions, None);
        }

        if self.last_info.as_ref() != Some(info) {
            self.dirty = true;
        }
        if self.notice_due.is_some_and(|t| Instant::now() >= t) {
            self.notice_due = None;
            self.dirty = true;
        }

        let want_pointer = !self.pad.using_pad;
        let was_pointer = if gpu_mode {
            self.gpu_pointer_shown
        } else {
            self.render.pointer_shown()
        };
        let pointer_changed = moved || want_pointer != was_pointer;
        if !self.dirty && !pointer_changed {
            if actions
                .iter()
                .any(|a| matches!(a, StudioAction::Commit(_) | StudioAction::Preset(_)))
            {
                self.notice_due = Some(Instant::now() + FIXED_RES_SETTLE);
            }
            return (actions, None);
        }

        self.last_frame = Instant::now();
        let frame = FrameInput {
            screen,
            time,
            events,
            info,
            pressed_now,
            released_now,
            want_pointer,
        };
        if gpu_mode {
            let layer = self.render_gpu_layer(frame, &mut actions);
            return (actions, Some(layer));
        }

        self.render_software_layer(bounds, frame, &mut actions);
        (actions, None)
    }

    fn poll_input_events(
        &mut self,
        bounds: ScreenRect,
        screen: Vec2,
        ppp: f32,
        info: &StudioInfo,
        actions: &mut Vec<StudioAction>,
    ) -> (Vec<egui::Event>, bool, bool, bool, bool) {
        let mut events = Vec::new();
        let mut moved = false;
        let mut pressed_now = false;
        let mut released_now = false;
        let mut close_asked = false;

        // Alt is passed through by the Windows low-level keyboard hook (so Alt+Tab still
        // works), so poll its live state when global polling is allowed; otherwise rely on
        // monitor-scoped `Input::Key` events below so another monitor's Alt never leaks in.
        if input::allow_global_key_poll() {
            let alt_now = input::alt_down() || desktop::key_down(0x12);
            if alt_now != self.kbm.alt_down {
                self.kbm.alt_down = alt_now;
                self.dirty = true;
            }
        }
        // Poll Esc rising edge alongside the hook queue (Windows global-hook mode only)
        // so Esc closes Layout Studio even if another low-level hook ahead of ours handled it,
        // without leaking cross-monitor Esc presses on Unix or Windows local fallback.
        let esc_now = input::global_esc_down();
        if esc_now && !self.kbm.esc_prev {
            close_asked = true;
        }
        self.kbm.esc_prev = esc_now;

        for ev in input::take() {
            match ev {
                input::Input::Key {
                    vk: 0x12 | 0xA4 | 0xA5,
                    down,
                } => {
                    if self.kbm.alt_down != down {
                        self.kbm.alt_down = down;
                        self.dirty = true;
                    }
                }
                input::Input::Key { vk, down } => {
                    if !down {
                        continue;
                    }
                    match vk {
                        0x1B => close_asked = true, // Esc
                        0x25 => {
                            self.select_dir(-1, 0, info.monitor_count.max(1));
                        }
                        0x26 => {
                            self.select_dir(0, -1, info.monitor_count.max(1));
                        }
                        0x27 => {
                            self.select_dir(1, 0, info.monitor_count.max(1));
                        }
                        0x28 => {
                            self.select_dir(0, 1, info.monitor_count.max(1));
                        }
                        0x4D => self.move_selected_monitor(info.monitor_count, actions),
                        0x52 => self.rotate_selected(info.monitor_count, actions),
                        _ => {}
                    }
                }
                input::Input::Move { dx, dy } => {
                    self.cursor.x =
                        (self.cursor.x + dx as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0));
                    self.cursor.y =
                        (self.cursor.y + dy as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0));
                    moved = true;
                    if self.pad.using_pad {
                        self.leave_pad_mode(actions);
                    }
                }
                input::Input::Pos { x, y } => {
                    self.cursor.x =
                        ((x - bounds.left) as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0));
                    self.cursor.y =
                        ((y - bounds.top) as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0));
                    moved = true;
                    if self.pad.using_pad {
                        self.leave_pad_mode(actions);
                    }
                }
                input::Input::Button { left: true, down } => {
                    if self.pad.using_pad {
                        self.leave_pad_mode(actions);
                    }
                    if down && !self.kbm.pointer_down {
                        pressed_now = true;
                    } else if !down && self.kbm.pointer_down {
                        released_now = true;
                    }
                    self.kbm.pointer_down = down;
                    events.push(egui::Event::PointerButton {
                        pos: self.cursor,
                        button: egui::PointerButton::Primary,
                        pressed: down,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                input::Input::Button { left: false, down } => {
                    if self.pad.using_pad {
                        self.leave_pad_mode(actions);
                    }
                    events.push(egui::Event::PointerButton {
                        pos: self.cursor,
                        button: egui::PointerButton::Secondary,
                        pressed: down,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                input::Input::Wheel(_) => {}
            }
        }
        if moved || pressed_now || released_now {
            events.insert(0, egui::Event::PointerMoved(self.cursor));
            self.dirty = true;
        }
        (events, moved, pressed_now, released_now, close_asked)
    }

    fn render_gpu_layer(
        &mut self,
        frame: FrameInput<'_>,
        actions: &mut Vec<StudioAction>,
    ) -> (peerparty_gfx::gpu_egui::EguiLayer, egui::TexturesDelta) {
        let FrameInput {
            screen,
            time,
            events,
            info,
            pressed_now,
            released_now,
            want_pointer,
        } = frame;
        // In GPU Layer 2 mode, re-tessellate on any UI or pointer movement and draw a
        // crisp vector arrow cursor directly in `egui` on top of all studio widgets.
        self.dirty = false;
        self.gpu_pointer_shown = want_pointer;
        if self.last_info.as_ref() != Some(info) {
            if let Some(prev) = self.last_info.as_mut() {
                prev.clone_from(info);
            } else {
                self.last_info = Some(info.clone());
            }
        }
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
            time: Some(time),
            events,
            ..Default::default()
        };
        let ctx = self.ctx.clone();
        ctx.set_pixels_per_point(self.ppp);
        let cursor_pos = self.cursor;
        let out = ctx.run_ui(raw, |ui| {
            self.draw_ui(ui, screen, info, pressed_now, released_now, actions);
            if want_pointer {
                let p = ui.ctx().layer_painter(egui::LayerId::new(
                    egui::Order::Tooltip,
                    egui::Id::unique("studio-gpu-cursor"),
                ));
                let tip = cursor_pos;
                let arrow = vec![
                    tip,
                    tip + vec2(0.0, 17.0),
                    tip + vec2(4.5, 13.0),
                    tip + vec2(8.0, 19.5),
                    tip + vec2(10.5, 18.2),
                    tip + vec2(7.0, 11.8),
                    tip + vec2(12.5, 11.8),
                ];
                p.add(egui::Shape::convex_polygon(
                    arrow,
                    Color32::WHITE,
                    Stroke::new(1.5, Color32::BLACK),
                ));
            }
        });
        if out
            .viewport_output
            .values()
            .any(|v| v.repaint_delay < Duration::from_millis(100))
        {
            self.dirty = true;
        }
        if actions
            .iter()
            .any(|a| matches!(a, StudioAction::Commit(_) | StudioAction::Preset(_)))
        {
            self.notice_due = Some(Instant::now() + FIXED_RES_SETTLE);
        }
        let shapes = ctx.tessellate(out.shapes, self.ppp);
        let layer = peerparty_gfx::gpu_egui::EguiLayer {
            shapes,
            pixels_per_point: self.ppp,
        };
        (layer, out.textures_delta)
    }

    fn render_software_layer(
        &mut self,
        bounds: ScreenRect,
        frame: FrameInput<'_>,
        actions: &mut Vec<StudioAction>,
    ) {
        let FrameInput {
            screen,
            time,
            events,
            info,
            pressed_now,
            released_now,
            want_pointer,
        } = frame;
        let mut rects: Vec<[i32; 4]> = Vec::new();
        self.render.pointer_off(&mut rects);

        if self.dirty {
            self.dirty = false;
            if self.last_info.as_ref() != Some(info) {
                if let Some(prev) = self.last_info.as_mut() {
                    prev.clone_from(info);
                } else {
                    self.last_info = Some(info.clone());
                }
            }
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                time: Some(time),
                events,
                ..Default::default()
            };
            let ctx = self.ctx.clone();
            ctx.set_pixels_per_point(self.ppp);
            let out = ctx.run_ui(raw, |ui| {
                self.draw_ui(ui, screen, info, pressed_now, released_now, actions);
            });
            self.cursor_icon = out.platform_output.cursor_icon;
            if out
                .viewport_output
                .values()
                .any(|v| v.repaint_delay < Duration::from_millis(100))
            {
                self.dirty = true;
            }
            self.render.draw(&ctx, out, |_| Vec::new(), &mut rects);
        }
        if actions
            .iter()
            .any(|a| matches!(a, StudioAction::Commit(_) | StudioAction::Preset(_)))
        {
            self.notice_due = Some(Instant::now() + FIXED_RES_SETTLE);
        }

        if want_pointer {
            self.render.pointer_on(
                &self.ctx,
                self.cursor,
                self.ppp,
                self.cursor_icon,
                &mut rects,
            );
        }
        if !rects.is_empty() {
            #[cfg(unix)]
            {
                self.overlay_dirty =
                    Self::build_overlay_rgba(&self.render.canvas, &mut self.overlay_rgba);
            }
            if self.window.is_none() {
                self.window = window::Layered::new();
            }
            if let Some(win) = self.window.as_mut() {
                win.present(&self.render.canvas, bounds.left, bounds.top, &rects);
            }
        }
    }
}
