use super::PointerUpdate;
use crate::compositor::surface::{self, FocusedPointerUpdate};
use crate::compositor::types::CompositorWindow;
use crate::instance::InstanceConn;

impl CompositorWindow {
    /// Puts the real pointer in the middle of pane `i` (on its hosting monitor) when it's elsewhere.
    pub fn pointer_into(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(|w| w.pointer_into(i))
    }

    /// Returns the last known cursor position for copy `i` in that game's screen coordinates.
    pub fn cursor_screen(&self, i: usize) -> Option<(i32, i32)> {
        let m = self.pane_monitor(i);
        let fallback = self.pane_fallback_layout(i, m);
        surface::cursor_screen(
            self.outputs.get(m).and_then(Option::as_ref),
            &fallback,
            self.cached_panes.get(i),
            i,
        )
    }

    /// Physical screen rect and UV crop of pane `i`'s drawn frames on its hosting monitor.
    pub fn pane_projection(
        &self,
        i: usize,
        live_os: bool,
        front: bool,
    ) -> peerparty_protocol::input_shm::PaneProjection {
        let m = self.pane_monitor(i);
        let fallback = self.pane_fallback_layout(i, m);
        surface::pane_projection(
            self.outputs.get(m).and_then(Option::as_ref),
            &fallback,
            i,
            live_os,
            front,
        )
    }

    /// Whether any output received `WM_APP_CURSOR` since the last look.
    pub fn take_cursor_dirty(&self) -> bool {
        let mut dirty = false;
        for w in self.outputs.iter().flatten() {
            if w.take_cursor_dirty() {
                dirty = true;
            }
        }
        dirty
    }

    /// Keeps the real mouse inside pane `confine`'s frames (on its hosting monitor), and
    /// updates hardware/native pointer state across all active outputs, scoping overlay
    /// pointer ownership per monitor via `overlay_owns_mask` (bit `m` = monitor `m` hides
    /// the native OS cursor because an overlay or shell renders its own cursor there).
    pub fn update_pointer(&mut self, update: PointerUpdate<'_>) -> bool {
        let PointerUpdate {
            focus,
            confine,
            clip_norm,
            overlay_owns_mask,
            game_hide,
            idle_hide,
            shape,
            shape_gen,
            cursor_bmp,
        } = update;
        let owns = |m: usize| m < 64 && (overlay_owns_mask & (1u64 << m)) != 0;
        let fm = self.pane_monitor(focus);
        for (m, w) in self.outputs.iter_mut().enumerate() {
            if m != fm
                && let Some(w) = w.as_mut()
            {
                w.update_unfocused_pointer(owns(m), idle_hide);
            }
        }
        let confine_here = confine.filter(|&c| self.pane_monitor(c) == fm);
        if let Some(w) = self.outputs.get_mut(fm).and_then(Option::as_mut) {
            return w.update_focused_pointer(&FocusedPointerUpdate {
                focus,
                confine: confine_here,
                clip_norm,
                overlay_owns: owns(fm),
                game_hide,
                idle_hide,
                shape,
                shape_gen,
                cursor_bmp,
            });
        }
        false
    }

    /// Sets (or clears) the native OS hardware cursor shape used while the Unified Shell
    /// overlay is active on monitor `m`, clearing any stale shell cursor on other monitors.
    pub fn set_shell_cursor_on(&mut self, m: usize, icon: Option<eframe::egui::CursorIcon>) {
        for (idx, out) in self.outputs.iter_mut().enumerate() {
            if let Some(w) = out.as_mut() {
                w.set_shell_cursor(if idx == m { icon } else { None });
            }
        }
    }

    /// Whether the pointer hid (true) or showed (false) for idle/motion since the last look.
    pub fn take_pointer_change(&mut self) -> Option<(bool, u64)> {
        for w in self.outputs.iter_mut().flatten() {
            if let Some(change) = w.take_pointer_change() {
                return Some(change);
            }
        }
        None
    }

    /// Notifies copy `i`'s window that it is active/focused without stealing Win32 foreground.
    pub fn activate_pane(&self, i: usize, instances: &[InstanceConn]) {
        if let Some(inst) = instances.get(i).filter(|inst| !inst.is_gone()) {
            surface::activate_window(inst.best_hwnd());
        }
    }

    /// Whether the user asked to close ANY compositor window (Alt+F4 or taskbar Close).
    pub fn take_close_requested(&mut self) -> bool {
        for w in self.outputs.iter_mut().flatten() {
            if w.take_close_requested() {
                return true;
            }
        }
        false
    }
}
