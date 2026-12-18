use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;

impl ShellState {
    /// Records which UI layer currently owns monitor `mon`'s GPU Layer 2 texture cache.
    pub(crate) fn set_monitor_overlay_owner(&mut self, mon: usize, owner: Option<OverlayOwner>) {
        if self.monitor_overlay_owner.len() <= mon {
            self.monitor_overlay_owner.resize(mon + 1, None);
        }
        self.monitor_overlay_owner[mon] = owner;
    }

    /// Marks external (non-`Tracked`) host state feeding `ShellSessionView` / `StudioInfo`
    /// as changed (e.g., monitor topology hotplug, pad hotplug/seating, or `shell_fast_sig`).
    pub(crate) fn bump_external_view(&mut self) {
        self.external_view_gen = self.external_view_gen.wrapping_add(1);
    }

    /// Updates the cached `fast_sig` and bumps `external_view_gen` when external state changed.
    pub(crate) fn sync_fast_sig(&mut self, sig: u64) {
        if sig != self.last_fast_sig {
            self.last_fast_sig = sig;
            self.bump_external_view();
        }
    }

    /// Retargets the Layout tab's active monitor and synchronizes the compositor stage preview.
    pub(crate) fn retarget_layout_monitor(
        &mut self,
        target_mon: usize,
        mon_count: usize,
        compositor: Option<&mut CompositorWindow>,
        instances: &[InstanceConn],
    ) {
        self.ui.studio.active_monitor = target_mon;
        self.ui.studio.sync_selected_to_monitor(mon_count);
        let host_mon = self.monitor.unwrap_or(0).min(mon_count.saturating_sub(1));
        if let Some(c) = compositor {
            c.set_stage_monitor_on(
                host_mon,
                (target_mon != host_mon).then_some(target_mon),
                instances,
            );
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.ui.is_visible() || self.studio.active
    }

    /// Whether `ShellUi` on `target_mon` has no running pane left on `target_mon` and no
    /// live controller-seated invoker (nor spare controller), so controller navigation
    /// falls back to all pads and all panes stay blocked to prevent input leaks.
    pub(crate) fn uses_all_pads_fallback(
        &self,
        target_mon: usize,
        instances: &[InstanceConn],
        routing: &InputRoutingState,
        compositor: Option<&CompositorWindow>,
        pads: &PadFrame,
    ) -> bool {
        let has_running_pane_on = instances.iter().enumerate().any(|(i, inst)| {
            !inst.is_gone() && compositor.is_none_or(|c| c.pane_monitor(i) == target_mon)
        });
        if !self.ui.is_visible() || self.monitor != Some(target_mon) || has_running_pane_on {
            return false;
        }
        let invoker_has_seat = self.invoker.is_some_and(|inv| {
            instances.get(inv).is_some_and(|c| !c.is_gone())
                && (routing.seat_map.get(inv).is_some_and(|p| !p.is_empty())
                    || matches!(
                        instances[inv].spec.input_assignment,
                        InputAssignment::Controller { .. }
                    ))
        });
        !invoker_has_seat && pads.spare == 0
    }

    /// Computes Unix/SteamOS `ShellUi` DPI scale for `mon`.
    ///
    /// Honors an explicit `PEERPARTY_UI_SCALE` override first. In couch / Gamescope mode,
    /// matches `peerparty_launcher_rt::shell_state::couch_target_ppp` 1:1 so the launcher window and in-game
    /// `ShellUi` share the exact same scale with zero jump (and never inflate from bogus
    /// XWayland EDID physical dimensions). In desktop mode, honors `per_output_dpi`
    /// directly or clamps global `Xft.dpi` by `mon.height / 640` so a docked 4K TV at 200%
    /// never overflows a 1280×800 handheld internal display.
    #[cfg_attr(windows, allow(dead_code))]
    pub(super) fn unix_dpi_scale_ex(
        mon: MonitorBounds,
        per_output_dpi: bool,
        couch: bool,
        env_scale: Option<&str>,
    ) -> f32 {
        let couch_ppp = peerparty_launcher_rt::shell_state::couch_target_ppp(
            couch,
            mon.width as f32,
            mon.height as f32,
            env_scale,
        );
        if couch || env_scale.is_some_and(|s| s.trim().parse::<f32>().is_ok_and(f32::is_finite)) {
            return couch_ppp;
        }
        if per_output_dpi {
            return ((mon.dpi.max(72) as f32) / 96.0).clamp(0.75, 4.0);
        }
        let max_for_height = (mon.height as f32 / 640.0).clamp(1.0, 2.5);
        ((mon.dpi.max(96) as f32) / 96.0).min(max_for_height)
    }

    /// Global-DPI fallback wrapper retained for unit tests and legacy callers.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn unix_dpi_scale(mon: MonitorBounds, couch: bool, env_scale: Option<&str>) -> f32 {
        Self::unix_dpi_scale_ex(mon, false, couch, env_scale)
    }

    /// Computes monitor DPI scale for `mon_idx` matching `shell_win.rs` (`dpi / 96.0`) so
    /// launching, retargeting across monitors, and closing a session have zero UI scale jump.
    pub(super) fn dpi_scale(
        compositor: Option<&CompositorWindow>,
        mon_idx: usize,
        mon: MonitorBounds,
    ) -> f32 {
        platform::shell_dpi_scale(compositor, mon_idx, mon)
    }

    /// Clears stale overlay owners and dirties visible overlays on monitors whose GPU
    /// swapchains were recreated during a display topology change.
    pub(super) fn reset_recreated_monitor_overlays(
        &mut self,
        recreated: &[usize],
        mon_count: usize,
        overlay: &mut OverlayController,
        compositor: Option<&CompositorWindow>,
    ) {
        if self.monitor_overlay_owner.len() > mon_count {
            self.monitor_overlay_owner.truncate(mon_count);
        }
        for &m in recreated {
            if let Some(slot) = self.monitor_overlay_owner.get_mut(m) {
                *slot = None;
            }
            if self.last_gpu_mon == Some(m) || self.monitor == Some(m) {
                if self.last_gpu_mon == Some(m) {
                    self.last_gpu_mon = None;
                }
                self.ui.mark_dirty();
            }
            if self.studio.active && self.studio.active_monitor == m {
                self.studio.mark_dirty();
            }
            self.studio_platform
                .on_monitor_recreated(m, &mut self.studio);
            if let Some(c) = compositor {
                for (i, p) in overlay.panes.iter_mut().enumerate() {
                    if p.visible && c.pane_monitor(i) == m {
                        p.render.dirty = true;
                    }
                }
            }
        }
    }

    /// Remaps monitor-indexed state (`shell.monitor`, `active_monitor`,
    /// `monitor_overlay_owner`, and GPU/Unix overlay caches) through the `old_m -> Option<new_m>`
    /// table produced by `CompositorWindow::reconcile_monitors_with_names()`.
    pub(super) fn apply_monitor_remap(
        &mut self,
        remap: Option<&[Option<usize>]>,
        mon_count: usize,
    ) -> (bool, bool) {
        let max_mon = mon_count.saturating_sub(1);
        let map_mon = |m: usize| -> Option<usize> {
            match remap {
                Some(table) => table.get(m).copied().flatten().filter(|&nm| nm < mon_count),
                None => (m < mon_count).then_some(m),
            }
        };
        if let Some(table) = remap {
            let mut next_owners = vec![None; mon_count];
            for (old_m, owner) in self.monitor_overlay_owner.iter().copied().enumerate() {
                if let Some(new_m) = table
                    .get(old_m)
                    .copied()
                    .flatten()
                    .filter(|&nm| nm < mon_count)
                {
                    next_owners[new_m] = owner;
                }
            }
            self.monitor_overlay_owner = next_owners;
            self.last_gpu_mon = self.last_gpu_mon.and_then(map_mon);
            self.studio_platform.remap_monitors(map_mon);
        }
        let shell_mon_gone = if let Some(old_m) = self.monitor {
            if let Some(new_m) = map_mon(old_m) {
                self.monitor = Some(new_m);
                false
            } else {
                self.monitor = None;
                self.is_active()
            }
        } else {
            false
        };
        let mut studio_changed = false;
        if !shell_mon_gone && self.ui.is_visible() {
            let fallback_mon = self.monitor.unwrap_or(0).min(max_mon);
            let next_active = map_mon(self.ui.studio.active_monitor).unwrap_or(fallback_mon);
            self.ui.studio.active_monitor = next_active;
            self.ui.studio.sync_selected_to_monitor(mon_count);
            self.ui.mark_dirty();
        }
        if self.studio.active {
            let prev = self.studio.active_monitor;
            let next = map_mon(prev).unwrap_or(0).min(max_mon);
            if next != prev {
                self.studio.active_monitor = next;
                studio_changed = true;
            }
            self.studio.sync_selected_to_monitor(mon_count);
        }
        (shell_mon_gone, studio_changed)
    }

    /// Zero-allocation fingerprint of external (non-`Tracked`) host state that can change
    /// without mutating a `Tracked<T>` field (pane GPU live/fallback transitions, compositor
    /// zoom/scale/render-scale overrides, controller topology/button highlights, active
    /// monitor/tab, and Inputs-tab live input).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fast_sig(
        &self,
        shell_mon: usize,
        mon_count: usize,
        active_mon_bounds: MonitorBounds,
        focus: usize,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
        routing: &InputRoutingState,
        pads: &PadFrame,
        input: &mut InputHub,
    ) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x100000001b3);
        };
        mix(input.pad_topology_sig());
        mix(shell_mon as u64);
        mix(mon_count as u64);
        mix(active_mon_bounds.x as u64);
        mix(active_mon_bounds.y as u64);
        mix(u64::from(active_mon_bounds.width));
        mix(u64::from(active_mon_bounds.height));
        mix(match self.ui.tab {
            shell_ui::ShellTab::Library => 1,
            shell_ui::ShellTab::Players => 2,
            shell_ui::ShellTab::Settings => 3,
            shell_ui::ShellTab::Layout => 4,
            shell_ui::ShellTab::Inputs => 5,
            shell_ui::ShellTab::Performance => 6,
        });
        let input_stage_open = self.ui.input_stage_open();
        mix(u64::from(input_stage_open));
        mix(self.ui.studio.active_monitor as u64);
        if let Some(c) = compositor {
            mix(u64::from(c.zoomed()));
            mix(c.focused() as u64);
            mix(u64::from(c.upscale()));
            mix(u64::from(c.render_scale()));
        }
        for i in 0..instances.len() {
            let mut bits = 0u64;
            if let Some(c) = compositor {
                bits |= u64::from(c.is_gpu_live(i)) << 1;
                bits |= u64::from(c.is_dwm_fallback(i)) << 2;
                bits |= u64::from(c.pane_render_scale(i)) << 8;
                bits |= u64::from(c.pane_render_scale_override(i).unwrap_or(0)) << 16;
            }
            let pad_pressed =
                (routing.pane_pad(i, focus, instances, compositor, pads) & PAD_BUTTONS) != 0;
            bits |= u64::from(pad_pressed) << 3;
            mix(bits);
        }
        if self.ui.tab == shell_ui::ShellTab::Inputs
            || (self.ui.tab == shell_ui::ShellTab::Library && input_stage_open)
        {
            mix(peerparty_launcher_input::pad::input_seq());
            mix(input.kbm_others());
        }
        h
    }
}

/// Controller button glyph style for Layout Studio (honors the user's glyph setting).
pub(super) fn studio_glyph_style(prefs: &Prefs, input: &mut InputHub) -> pad::Style {
    shell_ui::resolve_glyph_style(&prefs.glyphs, input.pads().style)
}

/// Snapshot of combined controller buttons, triggers, right stick and style for Layout Studio.
pub(super) fn studio_pad(prefs: &Prefs, pads: &PadFrame, input: &mut InputHub) -> StudioPad {
    let (lt, rt, rx, ry, connected) = input.pads().studio_analog();
    let style = studio_glyph_style(prefs, input);
    StudioPad {
        buttons: pads.all,
        lt,
        rt,
        rx,
        ry,
        style,
        connected,
    }
}

/// Monitor-scoped snapshot of controller buttons, triggers, right stick and style for
/// `ShellUi` on `target_mon`, isolating gamepads on other monitors while preserving
/// navigation if the invoking pane (or all panes) moved off `target_mon`.
#[allow(clippy::too_many_arguments)]
pub(super) fn shell_pad(
    target_mon: usize,
    focus: usize,
    instances: &[InstanceConn],
    compositor: Option<&CompositorWindow>,
    shell: &ShellState,
    prefs: &Prefs,
    input: &mut InputController,
) -> StudioPad {
    let routing = &input.routing;
    let pads = &input.pads;
    let mut seats = routing.seats_on_monitor(target_mon, instances, compositor);
    let mut buttons = 0u32;
    for i in 0..instances.len() {
        if instances[i].is_gone() {
            continue;
        }
        let on_mon = compositor.is_none_or(|c| c.pane_monitor(i) == target_mon);
        if on_mon {
            buttons |= routing.pane_pad(i, focus, instances, compositor, pads);
        }
    }
    // Keep `shell_invoker` wired into `ShellUi` even if the player just moved their
    // own pane onto another monitor in Layout Studio.
    if shell.ui.is_visible()
        && shell.monitor == Some(target_mon)
        && let Some(inv) = shell.invoker
        && instances.get(inv).is_some_and(|c| !c.is_gone())
    {
        buttons |= routing.pane_pad(inv, focus, instances, compositor, pads);
        if let Some(ports) = routing.seat_map.get(inv) {
            for &seat in ports {
                if !seats.contains(&seat) {
                    seats.push(seat);
                }
            }
        } else if let InputAssignment::Controller { index } = instances[inv].spec.input_assignment
            && let Ok(k) = usize::try_from(index)
            && !seats.contains(&k)
        {
            seats.push(k);
        }
    }
    let seat_info = input.hub.pads().seat_info();
    let has_seated = seats
        .iter()
        .any(|&flat| seat_info.get(flat).is_some_and(Option::is_some));
    let invoker_unseated = shell.invoker.is_none_or(|inv| {
        routing.seat_map.get(inv).is_none_or(|ports| {
            !ports
                .iter()
                .any(|&flat| seat_info.get(flat).is_some_and(Option::is_some))
        })
    });
    if !has_seated || invoker_unseated {
        buttons |= pads.spare;
    }
    // Last-resort anti-softlock: if `ShellUi` is open on an emptied monitor with no
    // seated invoker or spare controller left, allow any connected controller to drive it.
    let fallback_all =
        shell.uses_all_pads_fallback(target_mon, instances, routing, compositor, pads);
    let (lt, rt, rx, ry, connected) = if fallback_all {
        buttons |= pads.all;
        input.hub.pads().studio_analog()
    } else {
        let (lt_val, rt_val, rx, ry) = input.hub.pads().studio_analog_for(&seats);
        let connected = has_seated || pads.spare != 0 || input.hub.pads().has_any_physical_pad();
        (lt_val > 0.5, rt_val > 0.5, rx, ry, connected)
    };
    let style = studio_glyph_style(prefs, &mut input.hub);
    StudioPad {
        buttons,
        lt,
        rt,
        rx,
        ry,
        style,
        connected,
    }
}

/// Immediately opens `ShellUi` on the `Session` tab at `stage_t = 1.0` when launching
/// from the desktop Unified Shell, renders the first GPU frame before hiding the launcher
/// window, and arms automatic zoom-in once live game panes appear.
pub(super) fn open_shell_launching(host: &mut SessionHost) {
    let Some((mon0, slots)) = host.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
        let mons = c.monitors();
        (
            mons.first().copied().unwrap_or_else(|| c.bounds()),
            c.slots().to_vec(),
        )
    }) else {
        return;
    };
    if slots.is_empty() {
        return;
    }
    host.shell.monitor = Some(0);
    if let Some(c) = host.compositor.as_mut() {
        c.set_shell_host_monitor(Some(0));
    }
    host.shell.invoker = None;
    let cursor_rel = current_cursor_rel_to(0, mon0);
    let init_pad = host.shell_pad(0).buttons;
    let dpi_scale = ShellState::dpi_scale(host.compositor.as_ref(), 0, mon0);
    let show_pointer = !is_couch_session();
    host.shell.ui.open_launching(
        slots,
        host.perf.studio_sync(),
        host.prefs.effects,
        (mon0.width, mon0.height),
        dpi_scale,
        host.prefs.overlay_scale,
        cursor_rel,
        init_pad,
        show_pointer,
    );
    host.shell.unfocused = !desktop::in_front(std::process::id());
    let handoff_start = Instant::now();
    // 2-pass offscreen warm-up (mirroring `shell_win.rs` on close) so `right_to_left`
    // top-bar controls, `ScrollArea::vertical`, and `widgets::action_row` have settled
    // cached sizes on Frame 0 before the atomic underlay -> overlay swap.
    for _ in 0..2 {
        frame_shell_inner(host, false, ShellPresentMode::WarmupOnly);
    }
    let warmup_done = Instant::now();
    // Capture present sequence BEFORE pushing the settled ShellUi frame, atomically swap
    // underlay -> overlay+stage in a single Present(), flush DWM, and ONLY THEN call
    // `update_capture()` (which hides the OS cursor) so the cursor never blinks out.
    let before = host.compositor.as_ref().map_or(0, |c| c.present_seq(0));
    frame_shell_inner(host, !host.shell.unfocused, ShellPresentMode::AtomicHandoff);
    if let Some(c) = host.compositor.as_ref() {
        c.wait_for_present_since(0, before, Duration::from_millis(150));
    }
    platform::finish_launching_handoff(
        host.compositor.as_ref(),
        mon0,
        dpi_scale,
        warmup_done.duration_since(handoff_start).as_millis(),
        warmup_done.elapsed().as_millis(),
    );
    host.update_capture();
    host.shell.ui.sync_modifiers();
}

/// Opens the Unified Zoom-Out Top-Tab Shell on `target_mon` directly on `tab` (e.g.,
/// `Players` on `Shift+Tab` / Guide chord, or `Layout` on `Ctrl+Alt+E`).
/// When `allow_toggle` is `false` (Xbox / Guide button), pressing it while already open
/// keeps the shell open instead of closing it.
pub(super) fn open_shell_on(
    host: &mut SessionHost,
    target_mon: usize,
    invoker: Option<usize>,
    tab: shell_ui::ShellTab,
    why: &str,
    allow_toggle: bool,
    from_guide: bool,
) {
    if host.shell.ui.active {
        let mon_count = host
            .compositor
            .as_ref()
            .map_or(1, |c| c.monitors().len().max(1));
        let target_mon = target_mon.min(mon_count.saturating_sub(1));
        let retarget_layout =
            tab == shell_ui::ShellTab::Layout && target_mon != host.shell.ui.studio.active_monitor;
        if host.shell.ui.tab == tab {
            if retarget_layout {
                host.shell.retarget_layout_monitor(
                    target_mon,
                    mon_count,
                    host.compositor.as_mut(),
                    &host.instances,
                );
                host.shell.ui.mark_dirty();
                peerparty_launcher_rt::logging::shell_note(&format!(
                    "shell: retargeted Layout tab to monitor {target_mon} via {why}"
                ));
            } else if allow_toggle {
                close_shell(host, why);
            } else {
                peerparty_launcher_rt::logging::shell_note(&format!(
                    "shell: {why} pressed while already open on {} tab (kept open; Guide never closes shell)",
                    tab.label()
                ));
            }
        } else {
            peerparty_launcher_rt::logging::shell_note(&format!(
                "shell: switched tab {} -> {} via {why}",
                host.shell.ui.tab.label(),
                tab.label()
            ));
            host.shell.ui.tab = tab;
            if retarget_layout {
                host.shell.retarget_layout_monitor(
                    target_mon,
                    mon_count,
                    host.compositor.as_mut(),
                    &host.instances,
                );
            }
            host.shell.ui.mark_dirty();
        }
        return;
    }
    let Some((target_mon, mon_bounds, slots)) =
        host.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
            let mons = c.monitors();
            let clamped = target_mon.min(mons.len().saturating_sub(1));
            (
                clamped,
                mons.get(clamped).copied().unwrap_or_else(|| c.bounds()),
                c.slots().to_vec(),
            )
        })
    else {
        return;
    };
    if slots.is_empty() {
        return;
    }
    host.shell.monitor = Some(target_mon);
    if let Some(c) = host.compositor.as_mut() {
        c.set_shell_host_monitor(Some(target_mon));
    }
    host.shell.invoker = invoker;
    let cursor_rel = current_cursor_rel_to(target_mon, mon_bounds);
    let init_pad = host.shell_pad(target_mon).buttons;
    let animations = host.prefs.effects;
    let dpi_scale = ShellState::dpi_scale(host.compositor.as_ref(), target_mon, mon_bounds);
    let show_pointer = !from_guide && !is_couch_session() && !why.ends_with(" held");
    host.shell.ui.open(
        tab,
        slots,
        host.perf.studio_sync(),
        animations,
        (mon_bounds.width, mon_bounds.height),
        dpi_scale,
        host.prefs.overlay_scale,
        cursor_rel,
        init_pad,
        show_pointer,
    );
    host.shell.ui.studio.active_monitor = target_mon;
    if let Some(inv) = invoker {
        host.shell.ui.studio.selected = inv.min(host.shell.ui.studio.slots.len().saturating_sub(1));
    }
    host.shell.opened_by_guide_at = from_guide.then(Instant::now);
    host.shell.unfocused = false;
    // Close any compact overlay on `target_mon` while leaving other monitors' overlays alone.
    for i in 0..host.overlay.panes.len() {
        let on_target = host
            .compositor
            .as_ref()
            .is_none_or(|c| c.pane_monitor(i) == target_mon);
        if host.overlay.panes[i].visible && on_target {
            host.hide(i);
        }
    }
    host.update_capture();
    host.shell.ui.sync_modifiers();
    let line = format!(
        "session: unified shell opened on {} tab via {why} (mon={target_mon} cursor_rel={cursor_rel:?} {}x{} guide={from_guide})",
        tab.label(),
        mon_bounds.width,
        mon_bounds.height
    );
    peerparty_launcher_rt::logging::shell_note(&line);
    host.cur().send(&HostMsg::Note { text: line });
}

/// Begins zooming back into the live game from the Unified Shell.
pub(super) fn close_shell(host: &mut SessionHost, why: &str) {
    if !host.shell.ui.is_visible() || host.lifecycle.close.is_closing() {
        return;
    }
    peerparty_launcher_rt::logging::shell_note(&format!(
        "session: unified shell begin_close ({why})"
    ));
    let info = build_studio_info(host);
    let acts = host.shell.ui.begin_close(&info);
    session_actions::apply_shell_actions(host, acts);
    if !host.shell.ui.is_visible() {
        finish_shell_close(host, why);
    }
}

pub(super) fn finish_shell_close(host: &mut SessionHost, why: &str) {
    let shell_mon_opt = host.shell.monitor;
    let shell_mon = shell_mon_opt.unwrap_or(0);
    let fallback_all = host.shell.uses_all_pads_fallback(
        shell_mon,
        &host.instances,
        &host.input.routing,
        host.compositor.as_ref(),
        &host.input.pads,
    );
    let invoker = host.shell.invoker.take();
    host.shell.ui.close_now();
    let eviction = host.shell.ui.drain_eviction_delta();
    host.shell.opened_by_guide_at = None;
    host.shell.unfocused = false;
    host.shell.monitor = None;
    host.shell.last_gpu_mon = None;
    if let Some(delta) = eviction.clone() {
        host.shell.tex_cache.apply_delta(delta);
    }
    if let Some(c) = host.compositor.as_mut() {
        if let Some(sm) = shell_mon_opt {
            if let Some(delta) = eviction {
                c.set_overlay_ui(sm, None, delta);
            }
            c.set_stage_transform(sm, None);
            c.set_stage_monitor_on(sm, None, &host.instances);
            c.clear_overlay_ui(sm);
            c.set_shell_cursor_on(sm, None);
        } else if let Some(mut delta) = eviction {
            delta.clear();
        }
        c.set_shell_host_monitor(None);
    } else if let Some(mut delta) = eviction {
        delta.clear();
    }
    if let Some(sm) = shell_mon_opt {
        host.shell.set_monitor_overlay_owner(sm, None);
    }
    // Hold back controller buttons still pressed on `shell_mon` (or on `invoker` if
    // its pane moved to another monitor while `ShellUi` was open) without touching
    // unrelated panes on other monitors.
    let now = Instant::now();
    for i in 0..host.overlay.panes.len() {
        let on_mon = host
            .compositor
            .as_ref()
            .is_none_or(|c| c.pane_monitor(i) == shell_mon);
        if (on_mon || invoker == Some(i) || fallback_all) && !host.overlay.panes[i].visible {
            let pad = host.pane_pad(i);
            if pad & PAD_BUTTONS != 0 {
                host.overlay.panes[i].nav.pads_held = Some(now);
                host.instances[i].send(&HostMsg::PadsHeld { on: true });
            }
        }
    }
    host.overlay.latch_open_keys();
    let _ = input::take_hotkey();
    host.update_capture();
    for (ci, msg) in std::mem::take(&mut host.shell.pending_after_close) {
        if host.instances.get(ci).is_some_and(|c| !c.is_gone()) {
            if matches!(msg, HostMsg::Paste | HostMsg::Accept { .. }) && ci != *host.focus {
                host.set_focus(ci);
            }
            if let Some(inst) = host.instances.get(ci).filter(|c| !c.is_gone()) {
                inst.send(&msg);
            }
        }
    }
    let line = format!("session: unified shell closed ({why}); resumed live play");
    peerparty_launcher_rt::logging::shell_note(&line);
    host.cur().send(&HostMsg::Note { text: line });
    host.maybe_show_overlay_hint_toast();
}

/// Opens the live Layout Studio inside the Unified Zoom-Out Shell (`Layout` tab).
pub(super) fn open_layout_studio(host: &mut SessionHost) {
    if host.shell.ui.active || host.compositor.as_ref().is_some_and(|c| c.hwnd() != 0) {
        let target_mon = host
            .compositor
            .as_ref()
            .map_or(0, |c| c.pane_monitor(*host.focus));
        open_shell_on(
            host,
            target_mon,
            Some(*host.focus),
            shell_ui::ShellTab::Layout,
            "Ctrl+Alt+E",
            true,
            false,
        );
        return;
    }
    if host.shell.studio.active {
        return;
    }
    let Some(bounds) = host
        .compositor
        .as_ref()
        .filter(|c| c.hwnd() != 0)
        .map(|c| c.pane_bounds(*host.focus))
    else {
        return;
    };
    let slots = host
        .compositor
        .as_ref()
        .map(|c| c.slots().to_vec())
        .unwrap_or_default();
    if slots.is_empty() {
        return;
    }
    let (w, h) = (
        i32::try_from(bounds.width).unwrap_or(i32::MAX),
        i32::try_from(bounds.height).unwrap_or(i32::MAX),
    );
    let rect = Rect {
        left: bounds.x,
        top: bounds.y,
        right: bounds.x.saturating_add(w),
        bottom: bounds.y.saturating_add(h),
    };
    let pad = studio_pad(&host.prefs, &host.input.pads, &mut host.input.hub);
    host.shell.studio.open(
        slots,
        *host.focus,
        host.perf.studio_sync(),
        rect,
        host.prefs.overlay_scale,
        pad,
    );
    host.shell.studio_platform.reset();
    for i in 0..host.overlay.panes.len() {
        if host.overlay.panes[i].visible {
            host.hide(i);
        }
    }
    host.update_capture();
    host.cur().send(&HostMsg::Note {
        text: "session: Layout Studio opened (drag dividers/corners to resize, drag panes to move or swap, Esc/B to finish)".into(),
    });
}

/// Closes Layout Studio / Unified Shell and restores normal session input.
pub(super) fn close_layout_studio(host: &mut SessionHost) {
    if host.shell.ui.is_visible() {
        finish_shell_close(host, "layout studio closed");
    }
    if !host.shell.studio.active {
        return;
    }
    host.shell.studio.close();
    if let Some(c) = host.compositor.as_ref() {
        let active_mon = host
            .shell
            .studio
            .active_monitor
            .min(c.monitors().len().saturating_sub(1));
        c.clear_overlay_ui(active_mon);
        host.shell
            .studio_platform
            .clear_other_monitor(host.compositor.as_ref(), active_mon);
    } else {
        host.shell.studio_platform.reset();
    }
    host.overlay.latch_open_keys();
    host.update_capture();
    host.cur().send(&HostMsg::Note {
        text: "session: Layout Studio closed".into(),
    });
}

/// Saves the chosen split-screen layout for this game in `ui.json` (using a clean
/// preset name when it matches a built-in preset, else `"custom"` + `slots:...`).
pub(super) fn save_custom_layout(
    slots: &[PaneSlot],
    prefs_key: &str,
    compositor: Option<&CompositorWindow>,
    cur: &InstanceConn,
) {
    let count = slots.len();
    let monitors = compositor.map_or(1, |c| c.monitors().len());
    let named = [
        (
            "monitors",
            LayoutPreset::MultiMonitor,
            monitors >= 2 && count >= 2,
        ),
        ("horizontal", LayoutPreset::Horizontal, true),
        ("vertical", LayoutPreset::Vertical, true),
        ("grid", LayoutPreset::Grid2x2, count >= 3),
        ("top2", LayoutPreset::TopTwo, count == 3),
        ("bottom2", LayoutPreset::BottomTwo, count == 3),
    ]
    .into_iter()
    .find(|(_, p, ok)| *ok && p.to_slots_for(count, monitors) == slots)
    .map(|(name, _, _)| name.to_string());
    let encoded = LayoutPreset::format_slots(slots);
    let key = prefs_key.to_string();
    let what = named.clone().unwrap_or_else(|| "custom".into());
    peerparty_launcher_rt::store::Settings::update(|s| {
        let o = s.games.entry(key).or_default();
        match named {
            Some(preset) => o.split_layout = preset,
            None => {
                o.split_custom_layout = encoded;
                o.split_layout = "custom".into();
            }
        }
    });
    cur.send(&HostMsg::Note {
        text: format!("session: saved {what} split-screen layout for this game"),
    });
}

/// Runs one tick of Layout Studio while it is open.
pub(super) fn frame_studio(host: &mut SessionHost) {
    let Some((bounds, monitor_count, zoomed)) =
        host.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
            let mons = c.monitors();
            let active = host
                .shell
                .studio
                .active_monitor
                .min(mons.len().saturating_sub(1));
            (
                mons.get(active).copied().unwrap_or_else(|| c.bounds()),
                mons.len().max(1),
                c.zoomed().then_some(c.focused()),
            )
        })
    else {
        close_layout_studio(host);
        return;
    };
    let (w, h) = (
        i32::try_from(bounds.width).unwrap_or(i32::MAX),
        i32::try_from(bounds.height).unwrap_or(i32::MAX),
    );
    let rect = Rect {
        left: bounds.x,
        top: bounds.y,
        right: bounds.x.saturating_add(w),
        bottom: bounds.y.saturating_add(h),
    };
    let total = host.shell.studio.slots.len().max(host.instances.len());
    let info = build_studio_info_for(host, bounds, monitor_count, zoomed, total);
    let pad = studio_pad(&host.prefs, &host.input.pads, &mut host.input.hub);
    let active_mon = host
        .shell
        .studio
        .active_monitor
        .min(monitor_count.saturating_sub(1));
    host.shell.studio_platform.clear_if_changed(
        host.compositor.as_ref(),
        active_mon,
        &mut host.shell.studio,
    );
    let use_gpu = host
        .compositor
        .as_ref()
        .is_some_and(|c| c.supports_gpu_overlay(active_mon));
    let actions = if use_gpu {
        let (actions, frame) = host.shell.studio.tick_gpu(
            rect,
            host.prefs.overlay_scale,
            host.lifecycle.started.elapsed().as_secs_f64(),
            pad,
            &info,
        );
        if let Some((layer, delta)) = frame
            && let Some(c) = host.compositor.as_ref()
        {
            c.set_overlay_ui(active_mon, Some(layer), delta);
            host.shell.studio_platform.record_gpu_monitor(active_mon);
        }
        actions
    } else {
        let acts = host.shell.studio.tick(
            rect,
            host.prefs.overlay_scale,
            host.lifecycle.started.elapsed().as_secs_f64(),
            pad,
            &info,
        );
        host.shell.studio_platform.present_software_studio(
            host.compositor.as_ref(),
            active_mon,
            monitor_count,
            &mut host.shell.studio,
        );
        acts
    };
    for action in actions {
        session_actions::apply_studio_action(host, action);
    }
}

fn build_studio_players(
    instances: &[InstanceConn],
    routing: &InputRoutingState,
    audio: &AudioState,
    total: usize,
) -> Vec<PlayerInfo> {
    (0..total)
        .map(|i| {
            let input_summary = routing.profiles.get(i).map_or_else(String::new, |p| {
                if p.mode == InstanceInputMode::WatchOnly {
                    "Watch".into()
                } else if p.is_auto() {
                    "Auto".into()
                } else {
                    let mut parts = Vec::new();
                    if matches!(p.keyboard, KbmDeviceBinding::Pinned(_)) {
                        parts.push("KB".into());
                    }
                    if matches!(p.mouse, KbmDeviceBinding::Pinned(_)) {
                        parts.push("Mouse".into());
                    }
                    if parts.is_empty()
                        && p.keyboard == KbmDeviceBinding::Shared
                        && p.mouse == KbmDeviceBinding::Shared
                        && p.pads.is_empty()
                    {
                        parts.push("KB/M".into());
                    }
                    if !p.pads.is_empty() {
                        parts.push(if p.pads.len() == 1 {
                            "1 Pad".into()
                        } else {
                            format!("{} Pads", p.pads.len())
                        });
                    }
                    parts.join(" + ")
                }
            });
            match instances.get(i) {
                Some(inst) => {
                    let name = if !inst.state.me.is_empty() {
                        inst.state.me.clone()
                    } else {
                        inst.spec.identity_override.clone().unwrap_or_default()
                    };
                    PlayerInfo {
                        name,
                        muted: audio.is_slot_muted(i, inst.pid),
                        starting: false,
                        gone: inst.is_gone(),
                        input_summary,
                    }
                }
                None => PlayerInfo {
                    name: String::new(),
                    muted: false,
                    starting: true,
                    gone: false,
                    input_summary,
                },
            }
        })
        .collect()
}

fn build_studio_info_for(
    host: &SessionHost,
    bounds: MonitorBounds,
    monitor_count: usize,
    zoomed: Option<usize>,
    total: usize,
) -> StudioInfo {
    StudioInfo {
        players: build_studio_players(&host.instances, &host.input.routing, &host.audio, total),
        screen: (bounds.width, bounds.height),
        monitor_count,
        keyboard: (!*host.input.routing.kbm_off).then_some(*host.focus),
        zoomed,
        sync: host.perf.studio_sync(),
        pictures: (0..total)
            .map(|i| {
                host.instances
                    .get(i)
                    .and_then(|inst| inst.viewport.as_ref())
                    .map(|v| (v.width, v.height))
                    .filter(|&(w, h)| w > 0 && h > 0)
            })
            .collect(),
    }
}

/// Builds the `StudioInfo` snapshot shared by `LayoutStudio` and the Unified Zoom-Out Shell.
pub(super) fn build_studio_info(host: &SessionHost) -> StudioInfo {
    let (bounds, monitor_count, zoomed) =
        host.compositor
            .as_ref()
            .map_or((MonitorBounds::primary(), 1, None), |c| {
                let mons = c.monitors();
                let active = host
                    .shell
                    .ui
                    .studio
                    .active_monitor
                    .min(mons.len().saturating_sub(1));
                (
                    mons.get(active).copied().unwrap_or_else(|| c.bounds()),
                    mons.len().max(1),
                    c.zoomed().then_some(c.focused()),
                )
            });
    let total = host
        .shell
        .ui
        .studio
        .slots
        .len()
        .max(host.shell.studio.slots.len())
        .max(host.instances.len());
    build_studio_info_for(host, bounds, monitor_count, zoomed, total)
}

fn refresh_kbm_devices_cache(routing: &mut InputRoutingState) {
    input_hub::ensure_kbm_monitor();
    if routing
        .kbm_devices_at
        .is_none_or(|at| at.elapsed() >= Duration::from_millis(80))
    {
        routing.kbm_devices_cache = input_hub::list_kbm_devices();
        routing.kbm_devices_at = Some(Instant::now());
    }
}

fn project_players_view(host: &SessionHost, total_players: usize) -> shell_ui::ShellPlayersView {
    let mut players = Vec::with_capacity(total_players);
    for (i, inst) in host.instances.iter().enumerate() {
        let name = if !inst.state.me.is_empty() {
            inst.state.me.clone()
        } else {
            inst.spec
                .identity_override
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| peerparty_launcher_rt::t!("overlay.player_n", n = i + 1))
        };
        let pad_pressed = (host.pane_pad(i) & PAD_BUTTONS) != 0;
        let visual_state = if inst.is_gone() {
            shell_ui::PaneVisualState::Closed
        } else if host.compositor.as_ref().is_some_and(|c| c.is_gpu_live(i)) {
            shell_ui::PaneVisualState::GpuLive
        } else if host
            .compositor
            .as_ref()
            .is_some_and(|c| c.is_dwm_fallback(i))
        {
            shell_ui::PaneVisualState::FallbackLive
        } else {
            shell_ui::PaneVisualState::Starting
        };
        players.push(shell_ui::ShellPlayerRow {
            index: i,
            name,
            gone: inst.is_gone(),
            visual_state,
            muted: host.audio.is_slot_muted(i, inst.pid),
            zoomed: host
                .compositor
                .as_ref()
                .is_some_and(|c| c.zoomed() && c.focused() == i),
            pad_pressed,
        });
    }
    // Keep staggered copies visible as "Starting…" rows in the Local Players card
    // until `stagger_tick()` spawns them.
    for i in host.instances.len()..*host.lifecycle.stagger.total_count {
        players.push(shell_ui::ShellPlayerRow {
            index: i,
            name: peerparty_launcher_rt::t!("overlay.player_n", n = i + 1),
            gone: false,
            visual_state: shell_ui::PaneVisualState::Waiting,
            muted: false,
            zoomed: false,
            pad_pressed: false,
        });
    }
    let mut invites = Vec::new();
    for (ci, inst) in host.instances.iter().enumerate() {
        for inv in &inst.state.pending {
            invites.push(shell_ui::ShellInviteRow {
                copy_idx: ci,
                seq: inv.id,
                from: inv.from.clone(),
                name: inv.name.clone(),
                kind: inv.kind.clone(),
                code: inv.code.clone(),
            });
        }
    }
    let game = host.cur().state.clone();
    let copies: Vec<ui::GameState> = host.instances.iter().map(|i| i.state.clone()).collect();
    let focus_copy = (*host.focus).min(copies.len().saturating_sub(1));
    let gone_count = host.instances.iter().filter(|i| i.is_gone()).count();
    shell_ui::ShellPlayersView {
        game_name: host.lifecycle.game_title.clone(),
        player_count: total_players.saturating_sub(gone_count).max(1),
        total_players,
        players,
        invites,
        game,
        copies,
        focus_copy,
        firewall: host.firewall.status.clone(),
        room_code: (!host.prefs.room.is_empty()).then(|| host.prefs.room.clone()),
        closing: host.lifecycle.close.is_closing(),
    }
}

fn project_input_view(host: &mut SessionHost, total_players: usize) -> shell_ui::ShellInputView {
    let (inputs_ready, profiles, kbm_devices, pad_devices, seated_pads) = if host.shell.ui.tab
        == shell_ui::ShellTab::Inputs
    {
        refresh_kbm_devices_cache(&mut host.input.routing);
        let seats = host.input.hub.pads().seat_info();
        let pad_devices = host.input.hub.pads().device_list_for_ui(true);
        let seated = (0..total_players)
            .map(|i| {
                host.input
                    .routing
                    .seat_map
                    .get(i)
                    .map(|ports| {
                        ports
                            .iter()
                            .map(|&f| {
                                if let Some(tok) = host.input.hub.pads().seat_pin_token(f)
                                    && let Some(dev) = pad_devices.iter().find(|d| d.id == tok)
                                {
                                    return dev.label.clone();
                                }
                                seats
                                    .get(f)
                                    .and_then(|s| s.as_ref())
                                    .map_or_else(String::new, |s| s.name.clone())
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .collect();
        (
            true,
            host.input.routing.profiles.clone(),
            host.input.routing.kbm_devices_cache.clone(),
            pad_devices,
            seated,
        )
    } else if host.shell.ui.tab == shell_ui::ShellTab::Library && host.shell.ui.input_stage_open() {
        refresh_kbm_devices_cache(&mut host.input.routing);
        let pad_devices = host.input.hub.pads().device_list();
        (
            false,
            Vec::new(),
            host.input.routing.kbm_devices_cache.clone(),
            pad_devices,
            Vec::new(),
        )
    } else {
        (false, Vec::new(), Vec::new(), Vec::new(), Vec::new())
    };
    shell_ui::ShellInputView {
        kbm_off: *host.input.routing.kbm_off,
        kbm_player: (!*host.input.routing.kbm_off).then_some(*host.focus),
        inputs_ready,
        profiles,
        kbm_devices,
        pad_devices,
        seated_pads,
    }
}

fn project_perf_view(host: &SessionHost, total_players: usize) -> shell_ui::ShellPerfView {
    let fps_cap = match *host.perf.fps_cap {
        peerparty_launcher_rt::launch_types::FpsCap::Fixed(n) => n,
        _ => 0,
    };
    let pane_render_scales = (0..total_players)
        .map(|i| {
            host.compositor
                .as_ref()
                .map_or(100, |c| c.pane_render_scale(i))
        })
        .collect();
    let pane_scale_overrides = (0..total_players)
        .map(|i| {
            host.compositor
                .as_ref()
                .and_then(|c| c.pane_render_scale_override(i))
        })
        .collect();
    let pane_fps_caps = (0..total_players)
        .map(|i| host.perf.pane_fps_caps.get(i).copied().flatten())
        .collect();
    shell_ui::ShellPerfView {
        sync: host.perf.studio_sync(),
        fps_cap,
        upscale: host
            .compositor
            .as_ref()
            .is_none_or(CompositorWindow::upscale),
        render_scale: host
            .compositor
            .as_ref()
            .map_or(100, CompositorWindow::render_scale),
        pane_render_scales,
        pane_scale_overrides,
        pane_fps_caps,
        vram_budget_at_launch: *host.perf.vram_budget_at_launch,
        vram_budget_saved: *host.perf.vram_budget_saved,
        cpu_balance_at_launch: *host.perf.cpu_balance_at_launch,
        cpu_balance_live: *host.perf.cpu_balance_live,
        priority_boost: *host.perf.priority_boost,
        perf_hud: perf::PerfHudMode::from_pref(&host.prefs.perf_hud),
        perf_hud_graph: host.prefs.perf_hud_graph,
    }
}

fn project_chrome_view(
    host: &SessionHost,
    mon_count: usize,
    total_players: usize,
) -> shell_ui::ShellChromeView {
    let (audio_per_display, audio_sinks, player_audio_labels) =
        platform::shell_audio_state(&host.audio, total_players);
    shell_ui::ShellChromeView {
        monitor_count: mon_count,
        overlay_hint: host
            .overlay
            .overlay_toast_hint(
                &host.prefs,
                *host.focus,
                host.compositor.is_some(),
                &host.input.pads,
            )
            .unwrap_or_default(),
        audio_per_display,
        audio_sinks,
        player_audio_labels,
    }
}

/// Constructs the full `ShellSessionView` snapshot (called only when `prepare_tick`
/// determines that UI/input state, `view_gen`, or `perf_gen` changed).
fn build_shell_session_view(
    host: &mut SessionHost,
    mon_count: usize,
) -> shell_ui::ShellSessionView {
    let total_players = host
        .lifecycle
        .stagger
        .total_count
        .max(host.instances.len())
        .max(1);
    shell_ui::ShellSessionView {
        session: project_players_view(host, total_players),
        input: project_input_view(host, total_players),
        perf: project_perf_view(host, total_players),
        chrome: project_chrome_view(host, mon_count, total_players),
    }
}

/// Runs one tick of the Unified Zoom-Out Top-Tab Shell (`Session` · `Layout` · `Inputs` ·
/// `Performance` · `Play Together` · `Settings`) on Monitor 0's Layer 2 GPU swap chain.
pub(super) fn frame_shell(host: &mut SessionHost, accept_input: bool) {
    frame_shell_inner(host, accept_input, ShellPresentMode::Normal);
}

pub(super) fn frame_shell_inner(
    host: &mut SessionHost,
    accept_input: bool,
    mode: ShellPresentMode,
) {
    let shell_mon = host.shell.monitor.unwrap_or(0);
    let Some((shell_mon, mon_bounds, mon_count, active_mon_bounds)) =
        host.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
            let mons = c.monitors();
            let clamped = shell_mon.min(mons.len().saturating_sub(1));
            let active = host
                .shell
                .ui
                .studio
                .active_monitor
                .min(mons.len().saturating_sub(1));
            (
                clamped,
                mons[clamped],
                mons.len().max(1),
                mons.get(active).copied().unwrap_or(mons[clamped]),
            )
        })
    else {
        finish_shell_close(host, "compositor unavailable");
        return;
    };
    // Request a background telemetry refresh at most every ~500ms while shell is open
    // so the Performance badge and top-bar FPS readout stay live with zero main-thread blocking.
    if host
        .perf
        .monitor
        .needs_sample(host.instances.len(), perf::SampleMode::Full, Instant::now())
    {
        let target_hz = host
            .perf
            .cached_monitor_refresh_hz(shell_mon, host.compositor.as_ref());
        let diag = host
            .perf
            .diag_context(host.compositor.as_ref(), &host.instances);
        let _ = perf::sample_instances(
            &mut host.perf.monitor,
            &host.instances,
            host.compositor.as_ref(),
            target_hz,
            &host.perf.monitor_refresh_hz,
            diag,
            perf::SampleMode::Full,
        );
    }
    let (perf_gen, perf_snap) = host.perf.monitor.snapshot_with_gen();
    let fast_sig = host.shell.fast_sig(
        shell_mon,
        mon_count,
        active_mon_bounds,
        *host.focus,
        &host.instances,
        host.compositor.as_ref(),
        &host.input.routing,
        &host.input.pads,
        &mut host.input.hub,
    );
    host.shell.sync_fast_sig(fast_sig);
    let view_gen = host.view_gen();
    let pad = host.shell_pad(shell_mon);
    let use_gpu = host
        .compositor
        .as_ref()
        .is_some_and(|c| c.supports_gpu_overlay(shell_mon));
    let comp_hwnd = host
        .compositor
        .as_ref()
        .map_or(0usize, |c| c.hwnd_for_monitor(shell_mon) as usize);
    let dpi_scale = ShellState::dpi_scale(host.compositor.as_ref(), shell_mon, mon_bounds);
    let need_snapshot = host
        .shell
        .monitor_overlay_owner
        .get(shell_mon)
        .copied()
        .flatten()
        != Some(OverlayOwner::Shell);
    if mode != ShellPresentMode::Normal {
        host.shell.ui.mark_dirty();
    }
    platform::mark_shell_dirty_if_needed(&mut host.shell.ui, use_gpu, need_snapshot);
    let hw_cursor = cfg!(windows) && use_gpu && !host.overlay.under_gamebar;
    host.shell
        .ui
        .set_hardware_cursor(hw_cursor, (mon_bounds.x, mon_bounds.y));
    let prev_cursor_vis = host.shell.ui.pointer_visible();
    let prev_cursor_icon = host.shell.ui.cursor_icon();
    let (actions, frame, stage_px) = if let Some(prepared) = host.shell.ui.prepare_tick(
        (mon_bounds.width, mon_bounds.height),
        dpi_scale,
        host.prefs.overlay_scale,
        pad,
        view_gen,
        perf_gen,
        accept_input,
    ) {
        let studio_info = build_studio_info(host);
        let view = build_shell_session_view(host, mon_count);
        host.shell.ui.finish_tick(
            prepared,
            host.lifecycle.started.elapsed().as_secs_f64(),
            &studio_info,
            &view,
            &perf_snap,
            use_gpu,
            comp_hwnd,
        )
    } else {
        (Vec::new(), None, host.shell.ui.last_stage_px())
    };
    if mode == ShellPresentMode::Normal
        && (host.shell.ui.pointer_visible() != prev_cursor_vis
            || host.shell.ui.cursor_icon() != prev_cursor_icon)
    {
        host.update_pointer(desktop::in_front(std::process::id()));
    }
    if mode == ShellPresentMode::WarmupOnly {
        if use_gpu && let Some((_layer, mut delta)) = frame {
            host.shell.tex_cache.apply_delta(delta.clone());
            if let Some(c) = host.compositor.as_mut() {
                c.queue_overlay_delta(shell_mon, delta);
                host.shell.last_gpu_mon = Some(shell_mon);
                host.shell
                    .set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
            } else {
                delta.clear();
            }
        }
        return;
    }
    let prev_gpu_mon = host.shell.last_gpu_mon;
    let clear_old_mon = prev_gpu_mon.filter(|&old| {
        old != shell_mon
            && !host.overlay.panes.iter().enumerate().any(|(i, p)| {
                p.visible
                    && host
                        .compositor
                        .as_ref()
                        .is_some_and(|c| c.pane_monitor(i) == old)
            })
    });
    let gpu_frame = if use_gpu {
        frame.map(|(layer, delta)| {
            let mut out_delta = if need_snapshot {
                host.shell.tex_cache.snapshot_delta()
            } else {
                eframe::egui::TexturesDelta::default()
            };
            host.shell.tex_cache.apply_delta(delta.clone());
            out_delta.append(delta);
            host.shell.last_gpu_mon = Some(shell_mon);
            host.shell
                .set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
            (layer, out_delta)
        })
    } else {
        None
    };
    if let Some(old_mon) = clear_old_mon {
        host.shell.set_monitor_overlay_owner(old_mon, None);
        host.shell.ui.mark_dirty();
    }
    let mut owner_updated = false;
    if let Some(c) = host.compositor.as_mut() {
        if let Some(old_mon) = clear_old_mon {
            c.clear_overlay_ui(old_mon);
        }
        let stage_arg = stage_px.map(|r| ([active_mon_bounds.width, active_mon_bounds.height], r));
        if mode == ShellPresentMode::AtomicHandoff && use_gpu {
            if let Some((layer, delta)) = gpu_frame {
                c.swap_underlay_to_overlay(shell_mon, Some(layer), delta, stage_arg);
            } else {
                c.swap_underlay_to_overlay(
                    shell_mon,
                    None,
                    eframe::egui::TexturesDelta::default(),
                    stage_arg,
                );
            }
        } else {
            owner_updated = platform::present_shell_frame(
                c,
                &mut host.shell.ui,
                shell_mon,
                use_gpu,
                gpu_frame,
                stage_arg,
            );
        }
    }
    if owner_updated {
        host.shell
            .set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
    }
    session_actions::apply_shell_actions(host, actions);
    if !host.shell.ui.is_visible() {
        finish_shell_close(host, "zoom-in animation finished");
    }
}
