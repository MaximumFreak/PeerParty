use peerparty_display::desktop::Rect;
use peerparty_protocol::ipc::HostMsg;
use peerparty_shell_ui as shell_ui;

use crate::{
    AudioState, InputRoutingState, InstanceConn, InstanceInputMode, KbmDeviceBinding,
    MonitorBounds, PlayerInfo, SessionHost, StudioInfo, session_actions, session_shell,
};

/// Opens the live Layout Studio inside the Unified Zoom-Out Shell (`Layout` tab).
pub(crate) fn open_layout_studio(host: &mut SessionHost) {
    if host.shell.ui.active || host.compositor.as_ref().is_some_and(|c| c.hwnd() != 0) {
        let target_mon = host
            .compositor
            .as_ref()
            .map_or(0, |c| c.pane_monitor(*host.focus));
        session_shell::open_shell_on(
            host,
            target_mon,
            Some(*host.focus),
            shell_ui::ShellTab::Layout,
            "Ctrl+Alt+E",
            true,
            false,
        );
    }
}

/// Closes Layout Studio / Unified Shell and restores normal session input.
pub(crate) fn close_layout_studio(host: &mut SessionHost) {
    if host.shell.ui.is_visible() {
        session_shell::finish_shell_close(host, "layout studio closed");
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
    if let Some(cur) = host.cur() {
        cur.send(&HostMsg::Note {
            text: "session: Layout Studio closed".into(),
        });
    }
}

/// Runs one tick of Layout Studio while it is open.
pub(crate) fn frame_studio(host: &mut SessionHost) {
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
    let mut players = std::mem::take(&mut host.shell.studio_players);
    let mut pictures = std::mem::take(&mut host.shell.studio_pictures);
    fill_studio_players_into(
        &host.instances,
        &host.input.routing,
        &host.audio,
        total,
        &mut players,
    );
    fill_studio_pictures_into(&host.instances, total, &mut pictures);
    let info = StudioInfo {
        players,
        screen: (bounds.width, bounds.height),
        monitor_count,
        keyboard: (!*host.input.routing.kbm_off).then_some(*host.focus),
        zoomed,
        sync: host.perf.studio_sync(),
        pictures,
    };
    let pad = session_shell::studio_pad(&host.prefs, &host.input.pads, &mut host.input.hub);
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
    host.shell.studio_players = info.players;
    host.shell.studio_pictures = info.pictures;
    let mut close_studio = false;
    for action in actions {
        close_studio |= session_actions::apply_studio_action(host, action);
    }
    if close_studio {
        close_layout_studio(host);
    }
}

fn fill_input_summary(dst: &mut String, routing: &InputRoutingState, i: usize) {
    dst.clear();
    let Some(p) = routing.profiles.get(i) else {
        return;
    };
    if p.mode == InstanceInputMode::WatchOnly {
        dst.push_str("Watch");
    } else if p.is_auto() {
        dst.push_str("Auto");
    } else {
        let push_part = |dst: &mut String, part: &str| {
            if !dst.is_empty() {
                dst.push_str(" + ");
            }
            dst.push_str(part);
        };
        if matches!(p.keyboard, KbmDeviceBinding::Pinned(_)) {
            push_part(dst, "KB");
        }
        if matches!(p.mouse, KbmDeviceBinding::Pinned(_)) {
            push_part(dst, "Mouse");
        }
        if dst.is_empty()
            && p.keyboard == KbmDeviceBinding::Shared
            && p.mouse == KbmDeviceBinding::Shared
            && p.pads.is_empty()
        {
            dst.push_str("KB/M");
        }
        if !p.pads.is_empty() {
            if p.pads.len() == 1 {
                push_part(dst, "1 Pad");
            } else {
                if !dst.is_empty() {
                    dst.push_str(" + ");
                }
                use std::fmt::Write as _;
                let _ = write!(dst, "{} Pads", p.pads.len());
            }
        }
    }
}

fn fill_studio_players_into(
    instances: &[InstanceConn],
    routing: &InputRoutingState,
    audio: &AudioState,
    total: usize,
    out: &mut Vec<PlayerInfo>,
) {
    out.truncate(total);
    for i in 0..total {
        if out.len() <= i {
            out.push(PlayerInfo {
                name: String::new(),
                muted: false,
                starting: false,
                gone: false,
                input_summary: String::new(),
            });
        }
        let Some(slot) = out.get_mut(i) else {
            break;
        };
        fill_input_summary(&mut slot.input_summary, routing, i);
        slot.name.clear();
        match instances.get(i) {
            Some(inst) => {
                if !inst.state.me.is_empty() {
                    slot.name.push_str(&inst.state.me);
                } else if let Some(over) = inst.spec.identity_override.as_deref() {
                    slot.name.push_str(over);
                }
                slot.muted = audio.is_slot_muted(i, inst.pid);
                slot.starting = false;
                slot.gone = inst.is_gone();
            }
            None => {
                slot.muted = false;
                slot.starting = true;
                slot.gone = false;
            }
        }
    }
}

fn fill_studio_pictures_into(
    instances: &[InstanceConn],
    total: usize,
    out: &mut Vec<Option<(u32, u32)>>,
) {
    out.clear();
    out.reserve(total.saturating_sub(out.capacity()));
    for i in 0..total {
        out.push(
            instances
                .get(i)
                .and_then(|inst| inst.viewport.as_ref())
                .map(|v| (v.width, v.height))
                .filter(|&(w, h)| w > 0 && h > 0),
        );
    }
}

fn build_studio_info_for(
    host: &SessionHost,
    bounds: MonitorBounds,
    monitor_count: usize,
    zoomed: Option<usize>,
    total: usize,
) -> StudioInfo {
    let mut players = Vec::new();
    let mut pictures = Vec::new();
    fill_studio_players_into(
        &host.instances,
        &host.input.routing,
        &host.audio,
        total,
        &mut players,
    );
    fill_studio_pictures_into(&host.instances, total, &mut pictures);
    StudioInfo {
        players,
        screen: (bounds.width, bounds.height),
        monitor_count,
        keyboard: (!*host.input.routing.kbm_off).then_some(*host.focus),
        zoomed,
        sync: host.perf.studio_sync(),
        pictures,
    }
}

/// Builds the `StudioInfo` snapshot shared by `LayoutStudio` and the Unified Zoom-Out Shell.
pub(crate) fn build_studio_info(host: &SessionHost) -> StudioInfo {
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
