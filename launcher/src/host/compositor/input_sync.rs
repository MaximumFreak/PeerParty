use peerparty_protocol::session::{PaneFit, PaneRect};

#[cfg(windows)]
use super::win;
use super::{CompositorWindow, HIDDEN};
use crate::host::instance::InstanceConn;

impl CompositorWindow {
    /// Where the player last clicked across any output: `(monitor_idx, client_x, client_y)`.
    pub fn take_click_with_monitor(&mut self) -> Option<(usize, i32, i32)> {
        #[cfg(windows)]
        for (m, w) in self.outputs.iter_mut().enumerate() {
            if let Some((x, y)) = w.as_mut().and_then(|w| w.take_click()) {
                return Some((m, x, y));
            }
        }
        #[cfg(unix)]
        for (m, w) in self.outputs.iter().enumerate() {
            if let Some((x, y)) = w.as_ref().and_then(|w| w.take_click()) {
                return Some((m, x, y));
            }
        }
        None
    }

    /// Picks up any output window's resize/move/DPI changes and runtime monitor hotplug
    /// or dock/undock topology changes. Returns whether panes or monitors changed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn tick(&mut self) -> bool {
        self.tick_with_poll(true)
    }

    /// Like [`tick`], but allows callers (e.g. session shutdown) to skip periodic OS
    /// display enumeration probes (`poll_monitors = false`).
    pub fn tick_with_poll(&mut self, poll_monitors: bool) -> bool {
        let mut changed = false;
        #[cfg(windows)]
        {
            let mut display_changed = false;
            for w in self.outputs.iter_mut().flatten() {
                if w.take_display_changed() {
                    display_changed = true;
                }
            }
            if poll_monitors
                && display_changed
                && self.open_windows
                && self.reconcile_monitors_info(super::MonitorBounds::all_info())
            {
                changed = true;
            }
            for m in 0..self.outputs.len() {
                let resized = self.outputs[m]
                    .as_mut()
                    .and_then(|w| w.take_resized())
                    .is_some();
                if resized
                    && let Some(b) = self.outputs[m].as_ref().and_then(|w| w.client_bounds())
                    && b != self.monitors[m]
                {
                    self.monitors[m] = b;
                    changed = true;
                }
            }
        }
        #[cfg(unix)]
        {
            if poll_monitors
                && self.open_windows
                && self.last_monitor_poll.elapsed() >= std::time::Duration::from_secs(2)
            {
                self.last_monitor_poll = std::time::Instant::now();
                if self.reconcile_monitors_info(super::MonitorBounds::all_info()) {
                    changed = true;
                }
            }
            for m in 0..self.outputs.len() {
                if let Some(b) = self.outputs[m]
                    .as_ref()
                    .filter(|w| w.take_resized())
                    .map(|w| w.client_bounds())
                    && b != self.monitors[m]
                {
                    self.monitors[m] = b;
                    changed = true;
                }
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
        #[cfg(windows)]
        {
            let shown = self.display_panes();
            let any_visible = shown.iter().any(|p| p.width > 0 && p.height > 0);
            let primary_minimized = self
                .outputs
                .first()
                .and_then(Option::as_ref)
                .is_some_and(|w| w.is_minimized());
            for m in 0..self.outputs.len() {
                if self.outputs[m].is_none() {
                    continue;
                }
                let waiting: Vec<PaneRect> = shown
                    .iter()
                    .enumerate()
                    .skip(instances.len())
                    .map(|(i, &p)| {
                        if pending.contains(&(i as u32)) && self.pane_monitor(i) == m {
                            p
                        } else {
                            HIDDEN
                        }
                    })
                    .collect();
                let bounds = self.monitors[m];
                let w = self.outputs[m].as_mut().expect("checked");
                if m > 0 {
                    w.set_parent_minimized(primary_minimized);
                }
                if let Some(gpu) = &w.gpu {
                    gpu.set_session_any_visible(any_visible);
                }
                w.maintain(bounds, instances, &waiting);
            }
        }
        #[cfg(unix)]
        {
            let _ = pending;
            let pids: Vec<u32> = instances
                .iter()
                .filter(|i| !i.is_gone() && i.launch_pid != 0)
                .map(|i| i.launch_pid)
                .collect();
            crate::host::x11::set_session_pids(&pids);
        }
        #[cfg(not(any(windows, unix)))]
        let _ = (instances, pending);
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
            let events = win::drain_input();
            if events.is_empty() {
                return None;
            }
            let panes = self.display_panes();
            let mons: Vec<usize> = (0..panes.len()).map(|i| self.pane_monitor(i)).collect();
            let mut cur_focus = focus;
            let mut switched = None;
            for ev in events {
                if let win::ForwardedInput::ReleaseAll = ev {
                    for w in self.outputs.iter_mut().flatten() {
                        w.release_all_pressed(cur_focus);
                    }
                    continue;
                }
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
                    && forward_mouse
                    && let Some(hit) = self.pane_at_on(monitor, cx, cy)
                    && hit < instances.len()
                    && !instances[hit].is_gone()
                    && hit != cur_focus
                    && can_click_focus.get(hit).copied().unwrap_or(true)
                {
                    cur_focus = hit;
                    switched = Some(hit);
                    if let Some(w) = self.outputs.get(monitor).and_then(Option::as_ref)
                        && let Some(h) = w.source_hwnd(hit)
                    {
                        win::notify_active(h as u64);
                    }
                }
                if let Some(held) = win::released(&ev) {
                    let mut handled = false;
                    for (m, w) in self.outputs.iter_mut().enumerate() {
                        let Some(w) = w.as_mut() else { continue };
                        if w.has_pressed(held) {
                            let is_focus_out = mons.get(cur_focus).copied().unwrap_or(0) == m
                                && hit_mon.is_none_or(|hm| hm == m);
                            w.handle_release(
                                ev,
                                held,
                                cur_focus,
                                is_focus_out,
                                forward_kb,
                                forward_mouse,
                                instances,
                            );
                            handled = true;
                            break;
                        }
                    }
                    if handled {
                        continue;
                    }
                }
                let target_mon = mons.get(cur_focus).copied().unwrap_or(0);
                if let Some(hm) = hit_mon
                    && hm != target_mon
                {
                    continue;
                }
                let allow = match ev {
                    win::ForwardedInput::Key { .. } => forward_kb,
                    win::ForwardedInput::Mouse { .. } => forward_mouse,
                    win::ForwardedInput::ReleaseAll => false,
                };
                if allow && let Some(w) = self.outputs.get_mut(target_mon).and_then(Option::as_mut)
                {
                    w.forward_event(ev, cur_focus, instances);
                }
            }
            switched
        }
        #[cfg(unix)]
        {
            use crate::host::input_hub::linux_raw;
            use crate::host::x11::{self, ForwardedInput};
            use peerparty_protocol::input_shm::MOUSE_LEFT;
            use peerparty_protocol::ipc::{HostMsg, WinInput};

            let events = x11::drain_input();
            if events.is_empty() {
                return None;
            }
            let panes = self.display_panes();
            let mons: Vec<usize> = (0..panes.len()).map(|i| self.pane_monitor(i)).collect();
            let mut cur_focus = focus;
            let mut switched = None;
            let use_x11_kb = !linux_raw::evdev_has_keyboard();
            let use_x11_ms = !linux_raw::evdev_has_mouse();
            for ev in events {
                match ev {
                    ForwardedInput::ReleaseAll => {
                        linux_raw::release_x11_fallback();
                        for (bit, target, gx, gy) in self.unix_pressed_buttons.drain(..) {
                            if target < instances.len() && !instances[target].is_gone() {
                                instances[target].send(&HostMsg::WinInput(WinInput::MouseButton {
                                    x: gx,
                                    y: gy,
                                    bit,
                                    down: false,
                                    buttons: 0,
                                }));
                            }
                        }
                        for (vk, target) in self.unix_pressed_keys.drain(..) {
                            if target < instances.len() && !instances[target].is_gone() {
                                instances[target]
                                    .send(&HostMsg::WinInput(WinInput::Key { vk, down: false }));
                            }
                        }
                    }
                    ForwardedInput::Key {
                        monitor: _,
                        vk,
                        down,
                    } => {
                        if linux_raw::should_drop_synthetic_wayland_key(vk, down) {
                            continue;
                        }
                        if use_x11_kb && (forward_kb || !down) {
                            linux_raw::feed_x11_key(vk, down);
                        }
                        if down {
                            if forward_kb
                                && cur_focus < instances.len()
                                && !instances[cur_focus].is_gone()
                            {
                                if let Some(pos) =
                                    self.unix_pressed_keys.iter().position(|(k, _)| *k == vk)
                                {
                                    let (_, old_target) = self.unix_pressed_keys.swap_remove(pos);
                                    if old_target != cur_focus
                                        && old_target < instances.len()
                                        && !instances[old_target].is_gone()
                                    {
                                        instances[old_target].send(&HostMsg::WinInput(
                                            WinInput::Key { vk, down: false },
                                        ));
                                    }
                                }
                                if self.unix_pressed_keys.len() < 64 {
                                    self.unix_pressed_keys.push((vk, cur_focus));
                                }
                                instances[cur_focus]
                                    .send(&HostMsg::WinInput(WinInput::Key { vk, down: true }));
                            }
                        } else if let Some(pos) =
                            self.unix_pressed_keys.iter().position(|(k, _)| *k == vk)
                        {
                            let (_, target) = self.unix_pressed_keys.swap_remove(pos);
                            if target < instances.len() && !instances[target].is_gone() {
                                instances[target]
                                    .send(&HostMsg::WinInput(WinInput::Key { vk, down: false }));
                            }
                        }
                    }
                    ForwardedInput::MouseButton {
                        monitor,
                        cx,
                        cy,
                        bit,
                        down,
                    } => {
                        if linux_raw::should_drop_synthetic_wayland_mouse_button(down) {
                            continue;
                        }
                        let mut just_switched = false;
                        if down
                            && bit == MOUSE_LEFT
                            && forward_mouse
                            && let Some(hit) = self.pane_at_on(monitor, cx, cy)
                            && hit < instances.len()
                            && !instances[hit].is_gone()
                            && hit != cur_focus
                            && can_click_focus.get(hit).copied().unwrap_or(true)
                        {
                            cur_focus = hit;
                            switched = Some(hit);
                            just_switched = true;
                        }
                        let target_mon = mons.get(cur_focus).copied().unwrap_or(0);
                        if !just_switched
                            && use_x11_ms
                            && ((forward_mouse && monitor == target_mon) || !down)
                        {
                            linux_raw::feed_x11_button(bit, down);
                        }
                        if down {
                            if forward_mouse
                                && cur_focus < instances.len()
                                && !instances[cur_focus].is_gone()
                                && let Some((gx, gy)) =
                                    self.map_unix_pane_client(cur_focus, monitor, cx, cy, true)
                            {
                                let prev_buttons = self.unix_buttons_for(cur_focus);
                                self.unix_pressed_buttons.retain(|(b, _, _, _)| *b != bit);
                                if self.unix_pressed_buttons.len() < 16 {
                                    self.unix_pressed_buttons.push((bit, cur_focus, gx, gy));
                                }
                                if just_switched {
                                    instances[cur_focus].send(&HostMsg::WinInput(
                                        WinInput::MouseMove {
                                            x: gx,
                                            y: gy,
                                            buttons: prev_buttons,
                                        },
                                    ));
                                }
                                let buttons = self.unix_buttons_for(cur_focus);
                                instances[cur_focus].send(&HostMsg::WinInput(
                                    WinInput::MouseButton {
                                        x: gx,
                                        y: gy,
                                        bit,
                                        down: true,
                                        buttons,
                                    },
                                ));
                            }
                        } else if let Some(pos) = self
                            .unix_pressed_buttons
                            .iter()
                            .position(|(b, _, _, _)| *b == bit)
                        {
                            let (_, target, last_gx, last_gy) =
                                self.unix_pressed_buttons.swap_remove(pos);
                            if target < instances.len() && !instances[target].is_gone() {
                                let (gx, gy) = self
                                    .map_unix_pane_client(target, monitor, cx, cy, false)
                                    .unwrap_or((last_gx, last_gy));
                                let buttons = self.unix_buttons_for(target);
                                instances[target].send(&HostMsg::WinInput(WinInput::MouseButton {
                                    x: gx,
                                    y: gy,
                                    bit,
                                    down: false,
                                    buttons,
                                }));
                            }
                        }
                    }
                    ForwardedInput::MouseMove {
                        monitor,
                        cx,
                        cy,
                        dx,
                        dy,
                    } => {
                        let target_mon = mons.get(cur_focus).copied().unwrap_or(0);
                        if use_x11_ms
                            && forward_mouse
                            && monitor == target_mon
                            && switched.is_none()
                            && (dx != 0 || dy != 0)
                        {
                            linux_raw::feed_x11_motion(dx, dy);
                        }
                        if forward_mouse
                            && monitor == target_mon
                            && switched.is_none()
                            && cur_focus < instances.len()
                            && !instances[cur_focus].is_gone()
                            && let Some((gx, gy)) =
                                self.map_unix_pane_client(cur_focus, monitor, cx, cy, false)
                        {
                            let buttons = self.unix_buttons_for(cur_focus);
                            instances[cur_focus].send(&HostMsg::WinInput(WinInput::MouseMove {
                                x: gx,
                                y: gy,
                                buttons,
                            }));
                        }
                    }
                    ForwardedInput::MouseWheel {
                        monitor,
                        cx,
                        cy,
                        delta,
                    } => {
                        let target_mon = mons.get(cur_focus).copied().unwrap_or(0);
                        if use_x11_ms
                            && forward_mouse
                            && monitor == target_mon
                            && switched.is_none()
                        {
                            linux_raw::feed_x11_wheel(delta);
                        }
                        if forward_mouse
                            && monitor == target_mon
                            && switched.is_none()
                            && cur_focus < instances.len()
                            && !instances[cur_focus].is_gone()
                            && let Some((gx, gy)) =
                                self.map_unix_pane_client(cur_focus, monitor, cx, cy, true)
                        {
                            let buttons = self.unix_buttons_for(cur_focus);
                            instances[cur_focus].send(&HostMsg::WinInput(WinInput::MouseWheel {
                                x: gx,
                                y: gy,
                                delta,
                                buttons,
                            }));
                        }
                    }
                }
            }
            switched
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (focus, forward_kb, forward_mouse, can_click_focus, instances);
            None
        }
    }

    /// Held `MOUSE_*` button bitmask currently pressed on `target` via Unix WinInput forwarding.
    #[cfg(unix)]
    fn unix_buttons_for(&self, target: usize) -> u32 {
        self.unix_pressed_buttons
            .iter()
            .filter(|(_, t, _, _)| *t == target)
            .fold(0u32, |acc, (b, _, _, _)| acc | *b)
    }

    /// Maps monitor-client coordinates `(cx, cy)` on `monitor` into pane `pane_idx`'s
    /// game client pixels. When `require_on_frames` is true, clicks outside the pane's
    /// drawn frame rect (e.g. letterbox bars or another pane) return `None`.
    #[cfg(unix)]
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
            w.pane_dest_uv_rot(pane_idx)?
        } else {
            let d = self.display_panes().get(pane_idx).copied()?;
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

    /// Puts the real pointer in the middle of pane `i` (on its hosting monitor) when it's elsewhere.
    pub fn pointer_into(&self, i: usize) -> bool {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.pointer_into(i);
            }
            false
        }
        #[cfg(unix)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.pointer_into(i);
            }
            false
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = i;
            false
        }
    }

    pub fn cursor_screen(&self, i: usize) -> Option<(i32, i32)> {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.cursor_for(i);
            }
            None
        }
        #[cfg(unix)]
        {
            let m = self.pane_monitor(i);
            let (bounds, dest, uv, rot) =
                if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                    let (d, uv, r) = w.pane_dest_uv_rot(i)?;
                    (w.client_bounds(), d, uv, r)
                } else {
                    let b = self.monitors.get(m).copied()?;
                    let d = self.display_panes().get(i).copied()?;
                    let r = self.slots.get(i).map_or(0, |s| s.rotation);
                    (b, d, [0.0, 0.0, 1.0, 1.0], r)
                };
            if dest.width == 0 || dest.height == 0 {
                return None;
            }
            let (src_w, src_h) = self
                .unix_source_size(i)
                .unwrap_or((dest.width, dest.height));
            let (gx, gy) = if let Some((abs_x, abs_y)) = crate::host::unix::input::last_cursor_pos()
            {
                let cx = abs_x.saturating_sub(bounds.x);
                let cy = abs_y.saturating_sub(bounds.y);
                super::map_point_to_source_uv_rotated(cx, cy, dest, uv, src_w, src_h, rot)?
            } else {
                ((src_w / 2) as i32, (src_h / 2) as i32)
            };
            let (ox, oy) = self
                .screen_pane(i)
                .map_or((bounds.x, bounds.y), |p| (p.x, p.y));
            Some((ox.saturating_add(gx), oy.saturating_add(gy)))
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = i;
            None
        }
    }

    /// Physical screen rect and UV crop of pane `i`'s drawn frames on its hosting monitor.
    pub fn pane_projection(
        &self,
        i: usize,
        live_os: bool,
        front: bool,
    ) -> peerparty_protocol::input_shm::PaneProjection {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.pane_projection(i, live_os, front);
            }
            peerparty_protocol::input_shm::PaneProjection::default()
        }
        #[cfg(unix)]
        {
            use peerparty_protocol::input_shm::{
                POINTER_COMPOSITOR_FRONT, POINTER_LIVE_OS, PaneProjection,
            };

            let m = self.pane_monitor(i);
            let (xid, bounds, dest, uv) =
                if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                    let xid = w.xid();
                    let Some((d, uv, _)) = w.pane_dest_uv_rot(i) else {
                        return PaneProjection {
                            compositor_hwnd: xid,
                            ..Default::default()
                        };
                    };
                    (xid, w.client_bounds(), d, uv)
                } else {
                    let Some(b) = self.monitors.get(m).copied() else {
                        return PaneProjection::default();
                    };
                    let Some(d) = self.display_panes().get(i).copied() else {
                        return PaneProjection::default();
                    };
                    (0, b, d, [0.0, 0.0, 1.0, 1.0])
                };
            if dest.width == 0 || dest.height == 0 {
                return PaneProjection {
                    compositor_hwnd: xid,
                    ..Default::default()
                };
            }
            let flags = if live_os { POINTER_LIVE_OS } else { 0 }
                | if front { POINTER_COMPOSITOR_FRONT } else { 0 };
            PaneProjection {
                dest_x: bounds.x.saturating_add(dest.x),
                dest_y: bounds.y.saturating_add(dest.y),
                dest_w: dest.width,
                dest_h: dest.height,
                uv_bits: PaneProjection::uv_to_bits(uv),
                compositor_hwnd: xid,
                flags,
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (i, live_os, front);
            peerparty_protocol::input_shm::PaneProjection::default()
        }
    }

    /// Whether any output received `WM_APP_CURSOR` since the last look.
    pub fn take_cursor_dirty(&self) -> bool {
        #[cfg(windows)]
        {
            let mut dirty = false;
            for w in self.outputs.iter().flatten() {
                if w.take_cursor_dirty() {
                    dirty = true;
                }
            }
            dirty
        }
        #[cfg(not(windows))]
        false
    }

    /// Keeps the real mouse inside pane `confine`'s frames (on its hosting monitor), and
    /// updates hardware/native pointer state across all active outputs, scoping overlay
    /// pointer ownership per monitor via `overlay_owns_mask` (bit `m` = monitor `m` hides
    /// the native OS cursor because an overlay or shell renders its own cursor there).
    pub fn update_pointer(
        &mut self,
        focus: usize,
        confine: Option<usize>,
        clip_norm: Option<[f32; 4]>,
        overlay_owns_mask: u64,
        game_hide: bool,
        idle_hide: bool,
        shape: u64,
        shape_gen: u32,
        cursor_bmp: Option<&peerparty_protocol::input_shm::CursorBitmapSlot>,
    ) -> bool {
        let owns = |m: usize| m < 64 && (overlay_owns_mask & (1u64 << m)) != 0;
        #[cfg(windows)]
        {
            let fm = self.pane_monitor(focus);
            for (m, w) in self.outputs.iter_mut().enumerate() {
                if m != fm
                    && let Some(w) = w.as_mut()
                {
                    w.clear_focused_dest();
                    w.set_window_pointer_flags(owns(m), idle_hide);
                }
            }
            let confine_here = confine.filter(|&c| self.pane_monitor(c) == fm);
            if let Some(w) = self.outputs.get_mut(fm).and_then(Option::as_mut) {
                return w.update_pointer(
                    focus,
                    confine_here,
                    clip_norm,
                    owns(fm),
                    game_hide,
                    idle_hide,
                    shape,
                    shape_gen,
                    cursor_bmp,
                );
            }
        }
        #[cfg(unix)]
        {
            let fm = self.pane_monitor(focus);
            for (m, out) in self.outputs.iter().enumerate() {
                if let Some(w) = out.as_ref() {
                    let hide = owns(m) || (m == fm && game_hide);
                    w.set_cursor_hidden(hide, idle_hide);
                }
            }
            let _ = (confine, clip_norm, shape, shape_gen, cursor_bmp);
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (
                focus, confine, clip_norm, owns, game_hide, idle_hide, shape, shape_gen, cursor_bmp,
            );
        }
        false
    }

    /// Sets (or clears) the native OS hardware cursor shape used while the Unified Shell
    /// overlay is active on monitor `m`, clearing any stale shell cursor on other monitors.
    pub fn set_shell_cursor_on(&mut self, m: usize, icon: Option<eframe::egui::CursorIcon>) {
        #[cfg(windows)]
        for (idx, out) in self.outputs.iter_mut().enumerate() {
            if let Some(w) = out.as_mut() {
                w.set_shell_cursor(if idx == m { icon } else { None });
            }
        }
        #[cfg(not(windows))]
        let _ = (m, icon);
    }

    /// Whether the pointer hid (true) or showed (false) for idle/motion since the last look.
    pub fn take_pointer_change(&mut self) -> Option<(bool, u64)> {
        #[cfg(windows)]
        for w in self.outputs.iter_mut().flatten() {
            if let Some(change) = w.take_pointer_change() {
                return Some(change);
            }
        }
        None
    }

    /// Notifies copy `i`'s window that it is active/focused without stealing Win32 foreground.
    pub fn activate_pane(&self, i: usize, instances: &[InstanceConn]) {
        #[cfg(windows)]
        if let Some(inst) = instances.get(i).filter(|inst| !inst.is_gone()) {
            let h = inst.best_hwnd();
            if h != 0 {
                win::notify_active(h);
            }
        }
        #[cfg(not(windows))]
        let _ = (i, instances);
    }

    /// Whether the user asked to close ANY compositor window (Alt+F4 or taskbar Close).
    pub fn take_close_requested(&mut self) -> bool {
        #[cfg(windows)]
        for w in self.outputs.iter_mut().flatten() {
            if w.take_close_requested() {
                return true;
            }
        }
        #[cfg(unix)]
        for w in self.outputs.iter().flatten() {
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
                    #[cfg(windows)]
                    win::post_close(known);
                    usize::from(known != 0)
                }
            };
            crate::launch::note(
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
            crate::launch::note(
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
                #[cfg(windows)]
                win::terminate(inst.pid);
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
            let mut spec = inst.spec.clone();
            spec.pane = Some(told_pane);
            spec.virtual_width = Some(vw);
            spec.virtual_height = Some(vh);
            spec.dpi = Some(mb.dpi);
            spec.focus_spoof = many;
            if spec != inst.spec {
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
                crate::launch::shell_note(&format!(
                    "scale: P{} mon={mon} pane={}x{} players={} cfg={auto_tag} -> {eff_scale}% virtual={vw}x{vh} cas={cas_active} (upscale={})",
                    i + 1,
                    pane.width,
                    pane.height,
                    self.count,
                    self.upscale
                ));
                inst.spec = spec;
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
        #[cfg(windows)]
        {
            let slot_meta: Vec<(PaneFit, u8, u8, peerparty_protocol::session::VirtualAspect)> =
                self.slots
                    .iter()
                    .map(|s| (s.fit, s.z, s.rotation, s.aspect))
                    .collect();
            for (i, &mon) in target_mons.iter().enumerate() {
                if self.pane_owner[i] != Some(mon) {
                    if let Some(prev) = self.pane_owner[i]
                        && let Some(old_w) = self.outputs.get_mut(prev).and_then(Option::as_mut)
                    {
                        old_w.release_pane(i);
                    }
                    if let Some(new_w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                        if !instances[i].is_gone()
                            && let Some((ring, surf)) = self.cached_surfaces.get(i).cloned()
                            && (ring.is_some() || surf.is_some())
                        {
                            new_w.set_surface(i, surf, ring);
                        }
                        new_w.set_pane_toast(i, self.pane_toasts.get(i).cloned().flatten());
                        new_w.set_pane_hud(i, self.pane_huds.get(i).cloned().flatten());
                        self.pane_owner[i] = Some(mon);
                    } else {
                        self.pane_owner[i] = None;
                    }
                }
            }
            for m in 0..self.outputs.len() {
                let Some(w) = self.outputs[m].as_mut() else {
                    continue;
                };
                let bounds = self.monitors[m];
                if let Some(gpu) = &w.gpu {
                    gpu.set_session_any_visible(any_visible);
                }
                let previewing_other = self.stage_host_monitor == Some(m)
                    && self.stage_monitor.is_some_and(|sm| sm != m);
                let display_mon = if previewing_other {
                    self.stage_monitor.unwrap()
                } else {
                    m
                };
                for (i, inst) in instances.iter().enumerate() {
                    let on_this = target_mons.get(i).copied().unwrap_or(0) == m;
                    let on_display = target_mons.get(i).copied().unwrap_or(0) == display_mon;
                    let source = if on_this && !inst.is_gone() {
                        inst.best_hwnd()
                    } else {
                        0
                    };
                    let layout_pane = if on_this {
                        layout_sizes.get(i).copied().unwrap_or(HIDDEN)
                    } else {
                        HIDDEN
                    };
                    let display_pane = if on_display {
                        shown.get(i).copied().unwrap_or(HIDDEN)
                    } else {
                        HIDDEN
                    };
                    let (fit, z, rot, aspect) = slot_meta.get(i).copied().unwrap_or((
                        PaneFit::Fit,
                        0,
                        0,
                        peerparty_protocol::session::VirtualAspect::MatchPane,
                    ));
                    let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                    if previewing_other {
                        w.contain_only(i, source, layout_pane, bounds);
                        let (ring, surf) = if on_display && !inst.is_gone() {
                            self.cached_surfaces.get(i).cloned().unwrap_or((None, None))
                        } else {
                            (None, None)
                        };
                        w.set_preview_surface(i, surf, ring);
                        let toast = if on_display && !inst.is_gone() {
                            self.pane_toasts.get(i).cloned().flatten()
                        } else {
                            None
                        };
                        w.set_pane_toast(i, toast);
                        let hud = if on_display && !inst.is_gone() {
                            self.pane_huds.get(i).cloned().flatten()
                        } else {
                            None
                        };
                        w.set_pane_hud(i, hud);
                        w.preview_pane(i, display_pane, fit, z, rot, aspect, vp);
                    } else {
                        let toast = if on_this && !inst.is_gone() {
                            self.pane_toasts.get(i).cloned().flatten()
                        } else {
                            None
                        };
                        w.set_pane_toast(i, toast);
                        let hud = if on_this && !inst.is_gone() {
                            self.pane_huds.get(i).cloned().flatten()
                        } else {
                            None
                        };
                        w.set_pane_hud(i, hud);
                        w.show(
                            i,
                            source,
                            layout_pane,
                            display_pane,
                            fit,
                            z,
                            rot,
                            aspect,
                            bounds,
                            vp,
                        );
                        if inst.is_gone() {
                            w.set_surface(i, None, None);
                        }
                    }
                }
                w.push_panes();
            }
        }
        #[cfg(unix)]
        {
            let slot_meta: Vec<(PaneFit, u8, u8, peerparty_protocol::session::VirtualAspect)> =
                self.slots
                    .iter()
                    .map(|s| (s.fit, s.z, s.rotation, s.aspect))
                    .collect();
            for (i, &mon) in target_mons.iter().enumerate() {
                if self.pane_owner[i] != Some(mon) {
                    if let Some(prev) = self.pane_owner[i]
                        && let Some(old_w) = self.outputs.get_mut(prev).and_then(Option::as_mut)
                    {
                        old_w.set_pixels(i, None, None);
                        old_w.set_dmabuf(i, None);
                    }
                    if let Some(new_w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                        if !instances[i].is_gone() {
                            if let Some((ring, frames)) = self.cached_pixels.get(i).cloned()
                                && (ring.is_some() || frames.is_some())
                            {
                                new_w.set_pixels(i, frames, ring);
                            }
                            if let Some(dmabuf) = self.cached_dmabufs.get(i).cloned().flatten() {
                                new_w.set_dmabuf(i, Some(dmabuf));
                            }
                        }
                        self.pane_owner[i] = Some(mon);
                    } else {
                        self.pane_owner[i] = None;
                    }
                }
            }
            for m in 0..self.outputs.len() {
                let Some(w) = self.outputs[m].as_mut() else {
                    continue;
                };
                w.set_session_any_visible(any_visible);
                let previewing_other = self.stage_host_monitor == Some(m)
                    && self.stage_monitor.is_some_and(|sm| sm != m);
                let display_mon = if previewing_other {
                    self.stage_monitor.unwrap()
                } else {
                    m
                };
                let mon_panes: Vec<(PaneRect, [f32; 4], u8, u8)> = shown
                    .iter()
                    .enumerate()
                    .map(|(i, &p)| {
                        let (fit, z, rot, aspect) = slot_meta.get(i).copied().unwrap_or((
                            PaneFit::Fit,
                            0,
                            0,
                            peerparty_protocol::session::VirtualAspect::MatchPane,
                        ));
                        if target_mons.get(i).copied().unwrap_or(0) != display_mon {
                            return (HIDDEN, [0.0, 0.0, 1.0, 1.0], z, rot);
                        }
                        let (sw, sh) = self
                            .cached_dmabufs
                            .get(i)
                            .and_then(Option::as_ref)
                            .and_then(|d| d.surface())
                            .map(|s| (s.surface.width, s.surface.height))
                            .or_else(|| {
                                self.cached_pixels
                                    .get(i)
                                    .and_then(|(_, f)| f.as_ref())
                                    .map(|f| (f.width, f.height))
                            })
                            .or_else(|| {
                                instances
                                    .get(i)
                                    .and_then(|inst| inst.viewport.as_ref())
                                    .map(|v| (v.width, v.height))
                            })
                            .unwrap_or((0, 0));
                        let (dest, uv) =
                            super::compute_fit_rotated_aspect(p, sw, sh, fit, rot, aspect);
                        (dest, uv, z, rot)
                    })
                    .collect();
                for (i, inst) in instances.iter().enumerate() {
                    let owner = target_mons.get(i).copied().unwrap_or(0);
                    let on_this = owner == m;
                    let on_display = owner == display_mon;
                    if inst.is_gone() {
                        w.set_pixels(i, None, None);
                        w.set_dmabuf(i, None);
                    } else if previewing_other {
                        if on_display {
                            let (ring, frames) =
                                self.cached_pixels.get(i).cloned().unwrap_or((None, None));
                            w.set_preview_pixels(i, frames, ring);
                        } else {
                            // Clear non-displayed panes (including `on_this` panes moved onto
                            // `stage_host_monitor` while previewing another monitor) so they
                            // don't sit with `preview == false` + `HIDDEN` and trigger `FLAG_HIDDEN`.
                            w.set_preview_pixels(i, None, None);
                        }
                    } else if on_this {
                        let (ring, frames) =
                            self.cached_pixels.get(i).cloned().unwrap_or((None, None));
                        w.set_pixels(i, frames, ring);
                        let dmabuf = self.cached_dmabufs.get(i).cloned().flatten();
                        w.set_dmabuf(i, dmabuf);
                    } else {
                        w.set_preview_pixels(i, None, None);
                    }
                }
                w.show_panes(mon_panes);
            }
        }
        told
    }
}
