mod instances;
mod pointer;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use super::surface::{self, CompositorOutput, PaneFallbackLayout};
use super::types::CompositorWindow;
use crate::instance::InstanceConn;
use peerparty_rt::display::MonitorBounds;

/// Parameters for [`CompositorWindow::update_pointer`].
pub struct PointerUpdate<'a> {
    /// Focused pane index.
    pub focus: usize,
    /// Optional pane index to confine the cursor within.
    pub confine: Option<usize>,
    /// Optional normalized clip rectangle `[left, top, right, bottom]`.
    pub clip_norm: Option<[f32; 4]>,
    /// Bitmask of monitors where an overlay or shell renders its own cursor.
    pub overlay_owns_mask: u64,
    /// Whether the active game requests hiding the cursor.
    pub game_hide: bool,
    /// Whether the cursor is hidden due to idle timeout.
    pub idle_hide: bool,
    /// Platform cursor shape handle.
    pub shape: u64,
    /// Monotonic cursor shape generation counter.
    pub shape_gen: u32,
    /// Optional software cursor bitmap slot.
    pub cursor_bmp: Option<&'a peerparty_protocol::input_shm::CursorBitmapSlot>,
}

impl CompositorWindow {
    /// Where the player last clicked across any output: `(monitor_idx, client_x, client_y)`.
    pub fn take_click_with_monitor(&mut self) -> Option<(usize, i32, i32)> {
        for (m, w) in self.outputs.iter_mut().enumerate() {
            if let Some((x, y)) = w.as_mut().and_then(CompositorOutput::take_click) {
                return Some((m, x, y));
            }
        }
        None
    }

    /// Picks up any output window's resize/move/DPI changes and runtime monitor hotplug
    /// or dock/undock topology changes. Returns whether panes or monitors changed.
    pub fn tick(&mut self) -> bool {
        self.tick_with_poll(true)
    }

    /// Like [`Self::tick`], but allows callers (e.g. session shutdown) to skip periodic OS
    /// display enumeration probes (`poll_monitors = false`).
    pub fn tick_with_poll(&mut self, poll_monitors: bool) -> bool {
        let mut changed = false;
        if self
            .platform
            .should_poll_monitors(&mut self.outputs, poll_monitors, self.open_windows)
            && self.reconcile_monitors_info(MonitorBounds::all_info())
        {
            changed = true;
        }
        for m in 0..self.outputs.len() {
            if let Some(b) = self
                .outputs
                .get_mut(m)
                .and_then(Option::as_mut)
                .and_then(CompositorOutput::take_resized_bounds)
                && let Some(mon) = self.monitors.get_mut(m)
                && b != *mon
            {
                *mon = b;
                changed = true;
            }
        }
        if changed {
            self.recompute();
        }
        changed
    }

    /// Keeps adopted game windows tucked behind their hosting compositor output, syncs
    /// minimize/restore across monitors, and refreshes aspect-fitted DWM thumbnails.
    pub fn maintain(&mut self, instances: &[InstanceConn], pending: &[u32]) {
        let shown = self.display_panes();
        let pane_mons: Vec<usize> = (0..shown.len()).map(|i| self.pane_monitor(i)).collect();
        surface::maintain_outputs(
            &mut self.platform,
            &mut self.outputs,
            &self.monitors,
            &shown,
            &pane_mons,
            instances,
            pending,
        );
    }

    /// Resolves whether a mouse button-down at `(cx, cy)` on `monitor` should switch focus
    /// from `cur_focus` to a different live, click-focusable pane.
    pub(super) fn try_click_focus(
        &self,
        monitor: usize,
        pos: (i32, i32),
        cur_focus: usize,
        forward_mouse: bool,
        can_click_focus: &[bool],
        instances: &[InstanceConn],
    ) -> Option<usize> {
        let (cx, cy) = pos;
        if !forward_mouse {
            return None;
        }
        let hit = self.pane_at_on(monitor, cx, cy)?;
        (instances.get(hit).is_some_and(|inst| !inst.is_gone())
            && hit != cur_focus
            && can_click_focus.get(hit).copied().unwrap_or(true))
        .then_some(hit)
    }

    /// Forwards queued keyboard and mouse messages from any compositor output window to
    /// the focused pane (or switches focus to the clicked pane first on any monitor).
    pub fn forward_input(
        &mut self,
        focus: usize,
        forward_kb: bool,
        forward_mouse: bool,
        can_click_focus: &[bool],
        instances: &[InstanceConn],
    ) -> Option<usize> {
        #[cfg(windows)]
        {
            self.forward_input_windows(focus, forward_kb, forward_mouse, can_click_focus, instances)
        }
        #[cfg(unix)]
        {
            self.forward_input_unix(focus, forward_kb, forward_mouse, can_click_focus, instances)
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (focus, forward_kb, forward_mouse, can_click_focus, instances);
            None
        }
    }

    fn pane_fallback_layout(&self, i: usize, m: usize) -> PaneFallbackLayout {
        PaneFallbackLayout {
            monitor_bounds: self.monitors.get(m).copied(),
            display_pane: self.display_pane(i),
            rotation: self.slots.get(i).map_or(0, |s| s.rotation),
            screen_pane: self.screen_pane(i),
        }
    }
}
