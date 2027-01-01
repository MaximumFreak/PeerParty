use std::time::{Duration, Instant};

use peerparty_display::desktop;
use peerparty_protocol::ipc::HostMsg;
use peerparty_shell_ui as shell_ui;

use crate::{
    CompositorWindow, PAD_BUTTONS, SessionHost, ShellPresentMode, ShellState,
    current_cursor_rel_to, input, is_couch_session, platform, session_actions,
    session_shell_frame::{build_studio_info, frame_shell_inner},
};

/// Immediately opens `ShellUi` on the `Session` tab at `stage_t = 1.0` when launching
/// from the desktop Unified Shell, renders the first GPU frame before hiding the launcher
/// window, and arms automatic zoom-in once live game panes appear.
pub(crate) fn open_shell_launching(host: &mut SessionHost) {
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
pub(crate) fn open_shell_on(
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
pub(crate) fn close_shell(host: &mut SessionHost, why: &str) {
    if !host.shell.ui.is_visible() || host.lifecycle.close.is_closing() {
        return;
    }
    peerparty_rt::logging::shell_note(&format!("session: unified shell begin_close ({why})"));
    let info = build_studio_info(host);
    let acts = host.shell.ui.begin_close(&info);
    let fx = session_actions::apply_shell_actions(host, acts);
    if let Some(reason) = fx.close_shell {
        finish_shell_close(host, reason);
    }
    if fx.close_studio {
        crate::session_shell_frame::close_layout_studio(host);
    }
    if !host.shell.ui.is_visible() {
        finish_shell_close(host, why);
    }
}

pub(crate) fn finish_shell_close(host: &mut SessionHost, why: &str) {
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
    let mut eviction = host.shell.ui.drain_eviction_delta();
    host.shell.opened_by_guide_at = None;
    host.shell.unfocused = false;
    host.shell.monitor = None;
    host.shell.last_gpu_mon = None;
    let delta_for_cache = if host.compositor.is_some() && shell_mon_opt.is_some() {
        eviction.clone()
    } else {
        eviction.take()
    };
    if let Some(delta) = delta_for_cache {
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
        }
        c.set_shell_host_monitor(None);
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
