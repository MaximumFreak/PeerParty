use peerparty_display::desktop::Rect;
use peerparty_protocol::ipc::HostMsg;
use peerparty_shell_ui as shell_ui;

use crate::{
    AudioState, CompositorWindow, InputRoutingState, InstanceConn, InstanceInputMode,
    KbmDeviceBinding, LayoutPreset, MonitorBounds, PaneSlot, PlayerInfo, SessionHost, StudioInfo,
    session_actions, session_shell,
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

/// Matches `slots` against built-in layout presets (accounting for single-pane Companion
/// enforcement so 4P+ `Across screens` still recognizes `"monitors"` instead of `"custom"`).
pub(crate) fn match_named_layout_preset(
    slots: &[PaneSlot],
    monitors: usize,
    companion_mon: Option<usize>,
) -> Option<&'static str> {
    let count = slots.len();
    [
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
    .find(|(_, p, ok)| {
        if !*ok {
            return false;
        }
        let mut expected = p.to_slots_for(count, monitors);
        if let Some(cm) = companion_mon {
            CompositorWindow::enforce_single_companion_pane(&mut expected, cm, monitors);
        }
        expected == slots
    })
    .map(|(name, _, _)| name)
}

/// Saves the chosen split-screen layout for this game in `ui.json` (using a clean
/// preset name when it matches a built-in preset, else `"custom"` + `slots:...`).
pub(crate) fn save_custom_layout(
    slots: &[PaneSlot],
    prefs_key: &str,
    compositor: Option<&CompositorWindow>,
    cur: &InstanceConn,
) {
    let monitors = compositor.map_or(1, |c| c.monitors().len());
    let companion_mon = compositor.and_then(CompositorWindow::companion_monitor);
    let named = match_named_layout_preset(slots, monitors, companion_mon).map(str::to_string);
    let encoded = LayoutPreset::format_slots(slots);
    let key = prefs_key.to_string();
    let uses_companion =
        companion_mon.is_some_and(|cm| slots.iter().any(|s| usize::from(s.monitor) == cm));
    let mut skipped_transient = false;
    peerparty_rt::store::Settings::update(|s| {
        let o = s.games.entry(key).or_default();
        // When Companion Screen was enabled only transiently mid-session (`split_companion == false`
        // in `ui.json`), avoid overwriting the game's saved desktop layout with virtual Companion
        // monitor assignments.
        if uses_companion && !o.split_companion {
            skipped_transient = true;
            return;
        }
        match named.clone() {
            Some(preset) => o.split_layout = preset,
            None => {
                o.split_custom_layout = encoded;
                o.split_layout = "custom".into();
            }
        }
    });
    if skipped_transient {
        cur.send(&HostMsg::Note {
            text: "session: skipped saving transient Companion Screen layout to game options"
                .into(),
        });
    } else {
        let what = named.unwrap_or_else(|| "custom".into());
        cur.send(&HostMsg::Note {
            text: format!("session: saved {what} split-screen layout for this game"),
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
    let info = build_studio_info_for(host, bounds, monitor_count, zoomed, total);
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
                    let mut summary = String::new();
                    let push_part = |dst: &mut String, part: &str| {
                        if !dst.is_empty() {
                            dst.push_str(" + ");
                        }
                        dst.push_str(part);
                    };
                    if matches!(p.keyboard, KbmDeviceBinding::Pinned(_)) {
                        push_part(&mut summary, "KB");
                    }
                    if matches!(p.mouse, KbmDeviceBinding::Pinned(_)) {
                        push_part(&mut summary, "Mouse");
                    }
                    if summary.is_empty()
                        && p.keyboard == KbmDeviceBinding::Shared
                        && p.mouse == KbmDeviceBinding::Shared
                        && p.pads.is_empty()
                    {
                        summary.push_str("KB/M");
                    }
                    if !p.pads.is_empty() {
                        if p.pads.len() == 1 {
                            push_part(&mut summary, "1 Pad");
                        } else {
                            if !summary.is_empty() {
                                summary.push_str(" + ");
                            }
                            use std::fmt::Write as _;
                            let _ = write!(&mut summary, "{} Pads", p.pads.len());
                        }
                    }
                    summary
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
