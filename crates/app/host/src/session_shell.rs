use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;
use peerparty_input::pad;
use peerparty_shell_ui as shell_ui;

pub(super) use session_shell_frame::{
    build_studio_info, close_layout_studio, frame_shell, frame_shell_inner, frame_studio,
    open_layout_studio, save_custom_layout,
};

/// Narrow borrows needed to compute the external shell state fingerprint.
pub(super) struct FastSigCtx<'a> {
    pub shell_mon: usize,
    pub mon_count: usize,
    pub active_mon_bounds: MonitorBounds,
    pub focus: usize,
    pub instances: &'a [InstanceConn],
    pub compositor: Option<&'a CompositorWindow>,
    pub routing: &'a InputRoutingState,
    pub pads: &'a PadFrame,
    pub input: &'a mut InputHub,
}

impl ShellState {
    /// Records which UI layer currently owns monitor `mon`'s GPU Layer 2 texture cache.
    pub(crate) fn set_monitor_overlay_owner(&mut self, mon: usize, owner: Option<OverlayOwner>) {
        if self.monitor_overlay_owner.len() <= mon {
            self.monitor_overlay_owner.resize(mon + 1, None);
        }
        if let Some(slot) = self.monitor_overlay_owner.get_mut(mon) {
            *slot = owner;
        }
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
            instances.get(inv).is_some_and(|c| {
                !c.is_gone()
                    && (routing.seat_map.get(inv).is_some_and(|p| !p.is_empty())
                        || matches!(c.spec.input_assignment, InputAssignment::Controller { .. }))
            })
        });
        !invoker_has_seat && pads.spare == 0
    }

    /// Computes Unix/SteamOS `ShellUi` DPI scale for `mon`.
    ///
    /// Honors an explicit `PEERPARTY_UI_SCALE` override first. In couch / Gamescope mode,
    /// matches `peerparty_rt::shell_state::couch_target_ppp` 1:1 so the launcher window and in-game
    /// `ShellUi` share the exact same scale with zero jump (and never inflate from bogus
    /// XWayland EDID physical dimensions). In desktop mode, honors `per_output_dpi`
    /// directly or clamps global `Xft.dpi` by `mon.height / 640` so a docked 4K TV at 200%
    /// never overflows a 1280×800 handheld internal display.
    #[cfg_attr(
        all(windows, not(test)),
        expect(dead_code, reason = "used only on non-Windows or in unit tests")
    )]
    pub(super) fn unix_dpi_scale_ex(
        mon: MonitorBounds,
        per_output_dpi: bool,
        couch: bool,
        env_scale: Option<&str>,
    ) -> f32 {
        let couch_ppp = peerparty_rt::shell_state::couch_target_ppp(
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
                    && let Some(slot) = next_owners.get_mut(new_m)
                {
                    *slot = owner;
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
    pub(super) fn fast_sig(&self, ctx: FastSigCtx<'_>) -> u64 {
        let FastSigCtx {
            shell_mon,
            mon_count,
            active_mon_bounds,
            focus,
            instances,
            compositor,
            routing,
            pads,
            input,
        } = ctx;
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
            mix(peerparty_input::pad::input_seq());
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
    for (i, inst) in instances.iter().enumerate() {
        if inst.is_gone() {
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
        && let Some(inv_inst) = instances.get(inv).filter(|c| !c.is_gone())
    {
        buttons |= routing.pane_pad(inv, focus, instances, compositor, pads);
        if let Some(ports) = routing.seat_map.get(inv) {
            for &seat in ports {
                if !seats.contains(&seat) {
                    seats.push(seat);
                }
            }
        } else if let InputAssignment::Controller { index } = inv_inst.spec.input_assignment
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
    host.shell.ui.open_launching(shell_ui::ShellOpenArgs {
        slots,
        sync: host.perf.studio_sync(),
        animations: host.prefs.ui.effects,
        screen_px: (mon0.width, mon0.height),
        dpi_scale,
        overlay_scale: host.prefs.overlay_scale,
        cursor_rel_px: cursor_rel,
        initial_pad: init_pad,
        show_pointer,
    });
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

/// Resolves `(shell_host_mon, layout_studio_mon)` when opening `ShellUi` targeting `target_mon`.
/// The virtual Companion Screen has no native OS output window (`outputs[cm] = None`), so
/// `shell_host_mon` is always redirected to Monitor 0 while `Layout` still previews `target_mon`.
pub(crate) fn resolve_shell_open_monitors(
    c: &CompositorWindow,
    target_mon: usize,
    tab: shell_ui::ShellTab,
) -> (usize, usize) {
    let requested = target_mon.min(c.monitors().len().saturating_sub(1));
    let shell_mon = if c.is_companion_monitor(requested) {
        0
    } else {
        requested
    };
    let studio_mon = if tab == shell_ui::ShellTab::Layout {
        requested
    } else {
        shell_mon
    };
    (shell_mon, studio_mon)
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
    let tab = if host.shell.ui.tabs().contains(&tab) {
        tab
    } else {
        shell_ui::ShellTab::Players
    };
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
                peerparty_rt::logging::shell_note(&format!(
                    "shell: retargeted Layout tab to monitor {target_mon} via {why}"
                ));
            } else if allow_toggle {
                close_shell(host, why);
            } else {
                peerparty_rt::logging::shell_note(&format!(
                    "shell: {why} pressed while already open on {} tab (kept open; Guide never closes shell)",
                    tab.label()
                ));
            }
        } else {
            peerparty_rt::logging::shell_note(&format!(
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
    let Some((shell_mon, studio_mon, mon_bounds, slots)) =
        host.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
            let (shell_mon, studio_mon) = resolve_shell_open_monitors(c, target_mon, tab);
            (
                shell_mon,
                studio_mon,
                c.monitors()
                    .get(shell_mon)
                    .copied()
                    .unwrap_or_else(|| c.bounds()),
                c.slots().to_vec(),
            )
        })
    else {
        return;
    };
    if slots.is_empty() {
        return;
    }
    host.shell.monitor = Some(shell_mon);
    if let Some(c) = host.compositor.as_mut() {
        c.set_shell_host_monitor(Some(shell_mon));
        if studio_mon != shell_mon {
            c.set_stage_monitor_on(shell_mon, Some(studio_mon), &host.instances);
        }
    }
    host.shell.invoker = invoker;
    let cursor_rel = current_cursor_rel_to(shell_mon, mon_bounds);
    let init_pad = host.shell_pad(shell_mon).buttons;
    let animations = host.prefs.ui.effects;
    let dpi_scale = ShellState::dpi_scale(host.compositor.as_ref(), shell_mon, mon_bounds);
    let show_pointer = !from_guide && !is_couch_session() && !why.ends_with(" held");
    host.shell.ui.open(
        tab,
        shell_ui::ShellOpenArgs {
            slots,
            sync: host.perf.studio_sync(),
            animations,
            screen_px: (mon_bounds.width, mon_bounds.height),
            dpi_scale,
            overlay_scale: host.prefs.overlay_scale,
            cursor_rel_px: cursor_rel,
            initial_pad: init_pad,
            show_pointer,
        },
    );
    host.shell.ui.studio.active_monitor = studio_mon;
    if let Some(inv) = invoker {
        host.shell.ui.studio.selected = inv.min(host.shell.ui.studio.slots.len().saturating_sub(1));
    }
    host.shell.opened_by_guide_at = from_guide.then(Instant::now);
    host.shell.unfocused = false;
    // Close any compact overlay on `shell_mon` while leaving other monitors' overlays alone.
    for i in 0..host.overlay.panes.len() {
        let on_target = host
            .compositor
            .as_ref()
            .is_none_or(|c| c.pane_monitor(i) == shell_mon);
        if host.overlay.panes.get(i).is_some_and(|p| p.visible) && on_target {
            host.hide(i);
        }
    }
    host.update_capture();
    host.shell.ui.sync_modifiers();
    let line = format!(
        "session: unified shell opened on {} tab via {why} (mon={shell_mon} studio_mon={studio_mon} cursor_rel={cursor_rel:?} {}x{} guide={from_guide})",
        tab.label(),
        mon_bounds.width,
        mon_bounds.height
    );
    peerparty_rt::logging::shell_note(&line);
    if let Some(cur) = host.cur() {
        cur.send(&HostMsg::Note { text: line });
    }
}

/// Begins zooming back into the live game from the Unified Shell.
pub(super) fn close_shell(host: &mut SessionHost, why: &str) {
    if !host.shell.ui.is_visible() || host.lifecycle.close.is_closing() {
        return;
    }
    peerparty_rt::logging::shell_note(&format!("session: unified shell begin_close ({why})"));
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
        if (on_mon || invoker == Some(i) || fallback_all)
            && !host.overlay.panes.get(i).is_some_and(|p| p.visible)
        {
            let pad = host.pane_pad(i);
            if pad & PAD_BUTTONS != 0 {
                if let Some(pane) = host.overlay.panes.get_mut(i) {
                    pane.nav.pads_held = Some(now);
                }
                if let Some(inst) = host.instances.get_mut(i) {
                    inst.send(&HostMsg::PadsHeld { on: true });
                }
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
    peerparty_rt::logging::shell_note(&line);
    if let Some(cur) = host.cur() {
        cur.send(&HostMsg::Note { text: line });
    }
    host.maybe_show_overlay_hint_toast();
}
