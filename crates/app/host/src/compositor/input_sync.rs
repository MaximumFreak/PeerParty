use peerparty_protocol::session::PaneRect;

use super::surface::{
    self, CompositorOutput, FocusedPointerUpdate, MonitorSyncContext, PaneFallbackLayout,
};
#[cfg(windows)]
use super::win;
use super::{CompositorWindow, HIDDEN};
use crate::instance::InstanceConn;

#[cfg(unix)]
struct UnixMouseButton {
    monitor: usize,
    pos: (i32, i32),
    bit: u32,
    down: bool,
}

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
            && self.reconcile_monitors_info(super::MonitorBounds::all_info())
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

    /// Asks each running copy to close as its close button would.
    pub fn close_instances(&self, instances: &[InstanceConn], why: &str) {
        for (i, inst) in instances
            .iter()
            .enumerate()
            .filter(|(_, inst)| !inst.is_gone())
        {
            let known = inst.best_hwnd();
            let asked = match inst.stop.as_ref() {
                Some(s) => s.ask(known),
                None => {
                    surface::post_close(known);
                    usize::from(known != 0)
                }
            };
            peerparty_rt::logging::note(
                inst.pid,
                &format!(
                    "session: closing ({why}): player {}'s game was asked to close ({asked} window(s))",
                    i + 1
                ),
            );
        }
    }

    /// Ends every copy still running, all of its programs, `why` said in its log.
    pub fn terminate_instances(&self, instances: &[InstanceConn], why: &str) {
        for (i, inst) in instances
            .iter()
            .enumerate()
            .filter(|(_, inst)| !inst.is_gone())
        {
            peerparty_rt::logging::note(
                inst.pid,
                &format!("session: player {}'s game is ended ({why})", i + 1),
            );
            eprintln!(
                "peerparty: session: player {}'s game is ended ({why})",
                i + 1
            );
            if let Some(s) = inst.stop.as_ref() {
                s.force();
            } else {
                surface::terminate_process(inst.pid);
            }
        }
    }

    /// Each copy's spec as its pane and hosting monitor say: virtual-desktop position,
    /// virtual screen size, hosting monitor DPI, and focus spoofing. Also moves adopted
    /// windows and cached GPU surfaces seamlessly whenever a copy switches monitors.
    pub fn sync_instances(&mut self, instances: &mut [InstanceConn]) -> usize {
        if instances.len() > self.count {
            self.set_count(instances.len());
        }
        self.sync_outputs();
        let many = self.count > 1 || instances.len() > 1;
        let mut told = 0;
        let mut layout_sizes: Vec<PaneRect> = Vec::with_capacity(instances.len());
        let mut target_mons: Vec<usize> = Vec::with_capacity(instances.len());
        for (i, inst) in instances.iter_mut().enumerate() {
            let mon = self.pane_monitor(i);
            target_mons.push(mon);
            let mb = self.monitor_bounds(mon);
            let Some(pane) = self.screen_pane(i) else {
                layout_sizes.push(HIDDEN);
                continue;
            };
            let (vw, vh) = self.virtual_size(i).unwrap_or((pane.width, pane.height));
            let told_pane = PaneRect {
                x: pane.x,
                y: pane.y,
                width: vw,
                height: vh,
            };
            layout_sizes.push(PaneRect {
                x: pane.x.saturating_sub(mb.x),
                y: pane.y.saturating_sub(mb.y),
                width: vw,
                height: vh,
            });
            let focus_spoof = many || inst.spec.compositor_capture;
            if inst.spec.pane != Some(told_pane)
                || inst.spec.virtual_width != Some(vw)
                || inst.spec.virtual_height != Some(vh)
                || inst.spec.dpi != Some(mb.dpi)
                || inst.spec.focus_spoof != focus_spoof
            {
                let raw_scale = self
                    .pane_render_scale_override(i)
                    .unwrap_or(self.render_scale);
                let eff_scale = self.pane_render_scale(i);
                let auto_tag = if raw_scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
                    format!(
                        "auto(budget={}px)",
                        peerparty_protocol::session::auto_low_power_pixel_budget(self.count)
                    )
                } else {
                    format!("{raw_scale}%")
                };
                let cas_active = self.upscale && (vw < pane.width || vh < pane.height);
                peerparty_rt::logging::shell_note(&format!(
                    "scale: P{} mon={mon} pane={}x{} players={} cfg={auto_tag} -> {eff_scale}% virtual={vw}x{vh} cas={cas_active} (upscale={})",
                    i + 1,
                    pane.width,
                    pane.height,
                    self.count,
                    self.upscale
                ));
                inst.spec.pane = Some(told_pane);
                inst.spec.virtual_width = Some(vw);
                inst.spec.virtual_height = Some(vh);
                inst.spec.dpi = Some(mb.dpi);
                inst.spec.focus_spoof = focus_spoof;
                if !inst.is_gone() {
                    inst.send_instance();
                    told += 1;
                }
            }
        }
        if self.pane_owner.len() < instances.len() {
            self.pane_owner.resize(instances.len(), None);
        }
        let shown = self.display_panes();
        let any_visible = shown.iter().any(|p| p.width > 0 && p.height > 0);
        for (i, &mon) in target_mons.iter().enumerate() {
            let owner = self.pane_owner.get(i).copied().flatten();
            if owner != Some(mon) {
                if let Some(prev) = owner
                    && let Some(old_w) = self.outputs.get_mut(prev).and_then(Option::as_mut)
                {
                    old_w.release_pane(i);
                }
                if let Some(new_w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                    new_w.attach_migrated_pane(
                        i,
                        instances.get(i).is_some_and(|inst| !inst.is_gone()),
                        self.cached_panes.get(i),
                    );
                    if let Some(slot) = self.pane_owner.get_mut(i) {
                        *slot = Some(mon);
                    }
                } else if let Some(slot) = self.pane_owner.get_mut(i) {
                    *slot = None;
                }
            }
        }
        let ctx = MonitorSyncContext {
            instances,
            target_mons: &target_mons,
            layout_sizes: &layout_sizes,
            shown: &shown,
            slots: &self.slots,
            cached_panes: &self.cached_panes,
        };
        for m in 0..self.outputs.len() {
            let previewing_other = self.is_previewing_other_monitor(m);
            let display_mon = self.stage_target_monitor(m);
            let Some(&bounds) = self.monitors.get(m) else {
                continue;
            };
            let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut) else {
                continue;
            };
            w.set_session_any_visible(any_visible);
            w.sync_monitor_panes(m, display_mon, previewing_other, bounds, &ctx);
        }
        told
    }
}

#[cfg(windows)]
struct WinForwardCtx<'a> {
    mons: &'a [usize],
    forward_kb: bool,
    forward_mouse: bool,
    can_click_focus: &'a [bool],
    instances: &'a [InstanceConn],
}

#[cfg(windows)]
impl CompositorWindow {
    fn forward_input_windows(
        &mut self,
        focus: usize,
        forward_kb: bool,
        forward_mouse: bool,
        can_click_focus: &[bool],
        instances: &[InstanceConn],
    ) -> Option<usize> {
        if !forward_kb || !forward_mouse {
            for w in self.outputs.iter_mut().flatten() {
                w.raw_mut()
                    .release_pressed_matching(!forward_kb, !forward_mouse);
            }
        }
        let events = win::drain_input();
        if events.is_empty() {
            return None;
        }
        let mons: Vec<usize> = (0..self.panes.len())
            .map(|i| self.pane_monitor(i))
            .collect();
        let ctx = WinForwardCtx {
            mons: &mons,
            forward_kb,
            forward_mouse,
            can_click_focus,
            instances,
        };
        let mut cur_focus = focus;
        let mut switched = None;
        for ev in events {
            if let win::ForwardedInput::ReleaseAll = ev {
                for w in self.outputs.iter_mut().flatten() {
                    w.raw_mut().release_all_pressed(cur_focus);
                }
                continue;
            }
            self.forward_windows_event(ev, &ctx, &mut cur_focus, &mut switched);
        }
        switched
    }

    fn forward_windows_event(
        &mut self,
        ev: win::ForwardedInput,
        ctx: &WinForwardCtx<'_>,
        cur_focus: &mut usize,
        switched: &mut Option<usize>,
    ) {
        let hit_mon = match ev {
            win::ForwardedInput::Mouse { monitor, .. } => Some(monitor),
            _ => None,
        };
        if let win::ForwardedInput::Mouse {
            monitor,
            cx,
            cy,
            is_button_down: true,
            ..
        } = ev
            && let Some(hit) = self.try_click_focus(
                monitor,
                (cx, cy),
                *cur_focus,
                ctx.forward_mouse,
                ctx.can_click_focus,
                ctx.instances,
            )
        {
            *cur_focus = hit;
            *switched = Some(hit);
            if let Some(w) = self.outputs.get(monitor).and_then(Option::as_ref)
                && let Some(h) = w.source_hwnd(hit)
            {
                win::notify_active(h as u64);
            }
        }
        if let Some(held) = win::released(&ev)
            && self.handle_windows_release(ev, held, *cur_focus, hit_mon, ctx)
        {
            return;
        }
        let target_mon = ctx.mons.get(*cur_focus).copied().unwrap_or(0);
        if let Some(hm) = hit_mon
            && hm != target_mon
        {
            return;
        }
        let allow = match ev {
            win::ForwardedInput::Key {
                only_if_held: true, ..
            } => false,
            win::ForwardedInput::Key { .. } => ctx.forward_kb,
            win::ForwardedInput::Mouse { .. } => ctx.forward_mouse,
            win::ForwardedInput::ReleaseAll => false,
        };
        if allow && let Some(w) = self.outputs.get_mut(target_mon).and_then(Option::as_mut) {
            w.raw_mut().forward_event(ev, *cur_focus, ctx.instances);
        }
    }

    fn handle_windows_release(
        &mut self,
        ev: win::ForwardedInput,
        held: win::Held,
        cur_focus: usize,
        hit_mon: Option<usize>,
        ctx: &WinForwardCtx<'_>,
    ) -> bool {
        for (m, w) in self.outputs.iter_mut().enumerate() {
            let Some(w) = w.as_mut() else { continue };
            if w.raw().has_pressed(held) {
                let is_focus_out = ctx.mons.get(cur_focus).copied().unwrap_or(0) == m
                    && hit_mon.is_none_or(|hm| hm == m);
                w.raw_mut().handle_release(super::win::ReleaseArgs {
                    ev,
                    held,
                    focus: cur_focus,
                    is_focus_out,
                    forward_kb: ctx.forward_kb,
                    forward_mouse: ctx.forward_mouse,
                    instances: ctx.instances,
                });
                return true;
            }
        }
        false
    }
}

#[cfg(unix)]
struct UnixForwardCtx<'a> {
    mons: &'a [usize],
    forward_kb: bool,
    forward_mouse: bool,
    use_x11_kb: bool,
    use_x11_ms: bool,
    can_click_focus: &'a [bool],
    instances: &'a [InstanceConn],
}

#[cfg(unix)]
impl CompositorWindow {
    fn forward_input_unix(
        &mut self,
        focus: usize,
        forward_kb: bool,
        forward_mouse: bool,
        can_click_focus: &[bool],
        instances: &[InstanceConn],
    ) -> Option<usize> {
        use crate::x11::{self, ForwardedInput};
        use peerparty_input::input_hub::linux_raw;

        if !forward_kb {
            self.release_unix_pressed_keys(instances);
        }
        if !forward_mouse {
            self.release_unix_pressed_buttons(instances);
        }
        let events = x11::drain_input();
        if events.is_empty() {
            return None;
        }
        let mons: Vec<usize> = (0..self.panes.len())
            .map(|i| self.pane_monitor(i))
            .collect();
        let ctx = UnixForwardCtx {
            mons: &mons,
            forward_kb,
            forward_mouse,
            use_x11_kb: !linux_raw::evdev_has_keyboard(),
            use_x11_ms: !linux_raw::evdev_has_mouse(),
            can_click_focus,
            instances,
        };
        let mut cur_focus = focus;
        let mut switched = None;
        for ev in events {
            match ev {
                ForwardedInput::ReleaseAll => self.release_all_unix_inputs(ctx.instances),
                ForwardedInput::Key {
                    monitor: _,
                    vk,
                    down,
                } => self.forward_unix_key(vk, down, cur_focus, &ctx),
                ForwardedInput::MouseButton {
                    monitor,
                    cx,
                    cy,
                    bit,
                    down,
                } => self.forward_unix_mouse_button(
                    UnixMouseButton {
                        monitor,
                        pos: (cx, cy),
                        bit,
                        down,
                    },
                    &mut cur_focus,
                    &mut switched,
                    &ctx,
                ),
                ForwardedInput::MouseMove {
                    monitor,
                    cx,
                    cy,
                    dx,
                    dy,
                } => self.forward_unix_mouse_move(
                    monitor,
                    (cx, cy),
                    (dx, dy),
                    cur_focus,
                    switched,
                    &ctx,
                ),
                ForwardedInput::MouseWheel {
                    monitor,
                    cx,
                    cy,
                    delta,
                } => self.forward_unix_mouse_wheel(
                    monitor,
                    (cx, cy),
                    delta,
                    cur_focus,
                    switched,
                    &ctx,
                ),
            }
        }
        switched
    }

    fn release_unix_pressed_buttons(&mut self, instances: &[InstanceConn]) {
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        for (bit, target, gx, gy) in self.platform.unix_pressed_buttons.drain(..) {
            if let Some(inst) = instances.get(target).filter(|i| !i.is_gone()) {
                inst.send(&HostMsg::WinInput(WinInput::MouseButton {
                    x: gx,
                    y: gy,
                    bit,
                    down: false,
                    buttons: 0,
                }));
            }
        }
    }

    fn release_unix_pressed_keys(&mut self, instances: &[InstanceConn]) {
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        for (vk, target) in self.platform.unix_pressed_keys.drain(..) {
            if let Some(inst) = instances.get(target).filter(|i| !i.is_gone()) {
                inst.send(&HostMsg::WinInput(WinInput::Key { vk, down: false }));
            }
        }
    }

    fn release_all_unix_inputs(&mut self, instances: &[InstanceConn]) {
        peerparty_input::input_hub::linux_raw::release_x11_fallback();
        self.release_unix_pressed_buttons(instances);
        self.release_unix_pressed_keys(instances);
    }

    fn forward_unix_key(&mut self, vk: u8, down: bool, cur_focus: usize, ctx: &UnixForwardCtx<'_>) {
        use peerparty_input::input_hub::linux_raw;
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        if linux_raw::should_drop_synthetic_wayland_key(vk, down) {
            return;
        }
        if ctx.use_x11_kb && (ctx.forward_kb || !down) {
            linux_raw::feed_x11_key(vk, down);
        }
        if down {
            if ctx.forward_kb
                && let Some(cur_inst) = ctx.instances.get(cur_focus).filter(|i| !i.is_gone())
            {
                if let Some(pos) = self
                    .platform
                    .unix_pressed_keys
                    .iter()
                    .position(|(k, _)| *k == vk)
                {
                    let (_, old_target) = self.platform.unix_pressed_keys.swap_remove(pos);
                    if old_target != cur_focus
                        && let Some(old_inst) =
                            ctx.instances.get(old_target).filter(|i| !i.is_gone())
                    {
                        old_inst.send(&HostMsg::WinInput(WinInput::Key { vk, down: false }));
                    }
                }
                if self.platform.unix_pressed_keys.len() < 64 {
                    self.platform.unix_pressed_keys.push((vk, cur_focus));
                }
                cur_inst.send(&HostMsg::WinInput(WinInput::Key { vk, down: true }));
            }
        } else if let Some(pos) = self
            .platform
            .unix_pressed_keys
            .iter()
            .position(|(k, _)| *k == vk)
        {
            let (_, target) = self.platform.unix_pressed_keys.swap_remove(pos);
            if let Some(inst) = ctx.instances.get(target).filter(|i| !i.is_gone()) {
                inst.send(&HostMsg::WinInput(WinInput::Key { vk, down: false }));
            }
        }
    }

    fn forward_unix_mouse_button(
        &mut self,
        btn: UnixMouseButton,
        cur_focus: &mut usize,
        switched: &mut Option<usize>,
        ctx: &UnixForwardCtx<'_>,
    ) {
        let UnixMouseButton {
            monitor,
            pos: (cx, cy),
            bit,
            down,
        } = btn;
        use peerparty_input::input_hub::linux_raw;
        use peerparty_protocol::input_shm::MOUSE_LEFT;
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        if linux_raw::should_drop_synthetic_wayland_mouse_button(down) {
            return;
        }
        let mut just_switched = false;
        if down
            && bit == MOUSE_LEFT
            && let Some(hit) = self.try_click_focus(
                monitor,
                (cx, cy),
                *cur_focus,
                ctx.forward_mouse,
                ctx.can_click_focus,
                ctx.instances,
            )
        {
            *cur_focus = hit;
            *switched = Some(hit);
            just_switched = true;
        }
        let target_mon = ctx.mons.get(*cur_focus).copied().unwrap_or(0);
        if !just_switched
            && ctx.use_x11_ms
            && ((ctx.forward_mouse && monitor == target_mon) || !down)
        {
            linux_raw::feed_x11_button(bit, down);
        }
        if down {
            if ctx.forward_mouse
                && let Some(cur_inst) = ctx.instances.get(*cur_focus).filter(|i| !i.is_gone())
                && let Some((gx, gy)) = self.map_unix_pane_client(*cur_focus, monitor, cx, cy, true)
            {
                let prev_buttons = just_switched.then(|| self.unix_buttons_for(*cur_focus));
                self.platform
                    .unix_pressed_buttons
                    .retain(|(b, _, _, _)| *b != bit);
                if self.platform.unix_pressed_buttons.len() < 16 {
                    self.platform
                        .unix_pressed_buttons
                        .push((bit, *cur_focus, gx, gy));
                }
                if let Some(prev_buttons) = prev_buttons {
                    cur_inst.send(&HostMsg::WinInput(WinInput::MouseMove {
                        x: gx,
                        y: gy,
                        buttons: prev_buttons,
                    }));
                }
                let buttons = self.unix_buttons_for(*cur_focus);
                cur_inst.send(&HostMsg::WinInput(WinInput::MouseButton {
                    x: gx,
                    y: gy,
                    bit,
                    down: true,
                    buttons,
                }));
            }
        } else if let Some(pos) = self
            .platform
            .unix_pressed_buttons
            .iter()
            .position(|(b, _, _, _)| *b == bit)
        {
            let (_, target, last_gx, last_gy) = self.platform.unix_pressed_buttons.swap_remove(pos);
            if let Some(inst) = ctx.instances.get(target).filter(|i| !i.is_gone()) {
                let (gx, gy) = self
                    .map_unix_pane_client(target, monitor, cx, cy, false)
                    .unwrap_or((last_gx, last_gy));
                let buttons = self.unix_buttons_for(target);
                inst.send(&HostMsg::WinInput(WinInput::MouseButton {
                    x: gx,
                    y: gy,
                    bit,
                    down: false,
                    buttons,
                }));
            }
        }
    }

    fn forward_unix_mouse_move(
        &self,
        monitor: usize,
        (cx, cy): (i32, i32),
        (dx, dy): (i32, i32),
        cur_focus: usize,
        switched: Option<usize>,
        ctx: &UnixForwardCtx<'_>,
    ) {
        use peerparty_input::input_hub::linux_raw;
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        let target_mon = ctx.mons.get(cur_focus).copied().unwrap_or(0);
        if ctx.use_x11_ms
            && ctx.forward_mouse
            && monitor == target_mon
            && switched.is_none()
            && (dx != 0 || dy != 0)
        {
            linux_raw::feed_x11_motion(dx, dy);
        }
        if ctx.forward_mouse
            && monitor == target_mon
            && switched.is_none()
            && let Some(cur_inst) = ctx.instances.get(cur_focus).filter(|i| !i.is_gone())
            && let Some((gx, gy)) = self.map_unix_pane_client(cur_focus, monitor, cx, cy, false)
        {
            let buttons = self.unix_buttons_for(cur_focus);
            cur_inst.send(&HostMsg::WinInput(WinInput::MouseMove {
                x: gx,
                y: gy,
                buttons,
            }));
        }
    }

    fn forward_unix_mouse_wheel(
        &self,
        monitor: usize,
        (cx, cy): (i32, i32),
        delta: i32,
        cur_focus: usize,
        switched: Option<usize>,
        ctx: &UnixForwardCtx<'_>,
    ) {
        use peerparty_input::input_hub::linux_raw;
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        let target_mon = ctx.mons.get(cur_focus).copied().unwrap_or(0);
        if ctx.use_x11_ms && ctx.forward_mouse && monitor == target_mon && switched.is_none() {
            linux_raw::feed_x11_wheel(delta);
        }
        if ctx.forward_mouse
            && monitor == target_mon
            && switched.is_none()
            && let Some(cur_inst) = ctx.instances.get(cur_focus).filter(|i| !i.is_gone())
            && let Some((gx, gy)) = self.map_unix_pane_client(cur_focus, monitor, cx, cy, true)
        {
            let buttons = self.unix_buttons_for(cur_focus);
            cur_inst.send(&HostMsg::WinInput(WinInput::MouseWheel {
                x: gx,
                y: gy,
                delta,
                buttons,
            }));
        }
    }

    /// Held `MOUSE_*` button bitmask currently pressed on `target` via Unix WinInput forwarding.
    fn unix_buttons_for(&self, target: usize) -> u32 {
        self.platform
            .unix_pressed_buttons
            .iter()
            .filter(|(_, t, _, _)| *t == target)
            .fold(0u32, |acc, (b, _, _, _)| acc | *b)
    }

    /// Maps monitor-client coordinates `(cx, cy)` on `monitor` into pane `pane_idx`'s
    /// game client pixels. When `require_on_frames` is true, clicks outside the pane's
    /// drawn frame rect (e.g. letterbox bars or another pane) return `None`.
    pub(super) fn map_unix_pane_client(
        &self,
        pane_idx: usize,
        monitor: usize,
        cx: i32,
        cy: i32,
        require_on_frames: bool,
    ) -> Option<(i32, i32)> {
        if self.pane_monitor(pane_idx) != monitor {
            return None;
        }
        let (dest, uv, rot) = if let Some(w) = self.outputs.get(monitor).and_then(Option::as_ref) {
            w.raw().pane_dest_uv_rot(pane_idx)?
        } else {
            let d = self.display_pane(pane_idx)?;
            let r = self.slots.get(pane_idx).map_or(0, |s| s.rotation);
            (d, [0.0, 0.0, 1.0, 1.0], r)
        };
        if dest.width == 0 || dest.height == 0 {
            return None;
        }
        if require_on_frames {
            let inside = cx >= dest.x
                && cy >= dest.y
                && cx < dest.x.saturating_add(dest.width as i32)
                && cy < dest.y.saturating_add(dest.height as i32);
            if !inside {
                return None;
            }
        }
        let (src_w, src_h) = self
            .unix_source_size(pane_idx)
            .unwrap_or((dest.width, dest.height));
        super::map_point_to_source_uv_rotated(cx, cy, dest, uv, src_w, src_h, rot)
    }
}
