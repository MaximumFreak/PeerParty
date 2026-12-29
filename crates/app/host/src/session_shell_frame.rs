use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;
use peerparty_input::input_hub;
use peerparty_overlay as ui;
use peerparty_shell_ui as shell_ui;

/// Opens the live Layout Studio inside the Unified Zoom-Out Shell (`Layout` tab).
pub(super) fn open_layout_studio(host: &mut SessionHost) {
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
pub(super) fn close_layout_studio(host: &mut SessionHost) {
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
pub(super) fn save_custom_layout(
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
                .unwrap_or_else(|| peerparty_rt::t!("overlay.player_n", n = i + 1))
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
            name: peerparty_rt::t!("overlay.player_n", n = i + 1),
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
    let game = host.cur().map(|c| c.state.clone()).unwrap_or_default();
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
        peerparty_rt::launch_types::FpsCap::Fixed(n) => n,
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
        perf_hud_graph: host.prefs.ui.perf_hud_graph,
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
        companion: host.companion.ui_view(host.compositor.as_ref()),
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
    let Some((shell_mon, mon_bounds, mon_count, active_mon_bounds)) = host
        .compositor
        .as_ref()
        .filter(|c| c.hwnd() != 0)
        .and_then(|c| {
            let mons = c.monitors();
            let clamped = shell_mon.min(mons.len().saturating_sub(1));
            let active = host
                .shell
                .ui
                .studio
                .active_monitor
                .min(mons.len().saturating_sub(1));
            let clamped_bounds = mons.get(clamped).copied()?;
            Some((
                clamped,
                clamped_bounds,
                mons.len().max(1),
                mons.get(active).copied().unwrap_or(clamped_bounds),
            ))
        })
    else {
        session_shell::finish_shell_close(host, "compositor unavailable");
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
    let fast_sig = host.shell.fast_sig(super::session_shell::FastSigCtx {
        shell_mon,
        mon_count,
        active_mon_bounds,
        focus: *host.focus,
        instances: &host.instances,
        compositor: host.compositor.as_ref(),
        routing: &host.input.routing,
        pads: &host.input.pads,
        input: &mut host.input.hub,
    });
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
    let (actions, frame, stage_px) = if let Some(prepared) =
        host.shell.ui.prepare_tick(shell_ui::ShellPrepareTickArgs {
            screen_px: (mon_bounds.width, mon_bounds.height),
            dpi_scale,
            overlay_scale: host.prefs.overlay_scale,
            pad,
            view_gen,
            perf_gen,
            accept_input,
        }) {
        let studio_info = build_studio_info(host);
        let view = build_shell_session_view(host, mon_count);
        host.shell.ui.finish_tick(shell_ui::ShellFinishTickArgs {
            prepared,
            time: host.lifecycle.started.elapsed().as_secs_f64(),
            studio_info: &studio_info,
            view: &view,
            perf: &perf_snap,
            gpu_mode: use_gpu,
            hwnd: comp_hwnd,
        })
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
        if use_gpu
            && let Some((_layer, delta)) = frame
            && let Some(c) = host.compositor.as_mut()
        {
            host.shell.tex_cache.apply_delta(delta.clone());
            c.queue_overlay_delta(shell_mon, delta);
            host.shell.last_gpu_mon = Some(shell_mon);
            host.shell
                .set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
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
        session_shell::finish_shell_close(host, "zoom-in animation finished");
    }
}
