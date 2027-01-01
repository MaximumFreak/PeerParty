use std::time::{Duration, Instant};

use peerparty_input::input_hub;
use peerparty_overlay as ui;
use peerparty_shell_ui as shell_ui;

use crate::{CompositorWindow, InputRoutingState, PAD_BUTTONS, SessionHost, perf, platform};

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
    let copies: Vec<ui::GameState> = host.instances.iter().map(|i| i.state.clone()).collect();
    let focus_copy = (*host.focus).min(copies.len().saturating_sub(1));
    let game = copies
        .get(*host.focus)
        .or_else(|| copies.first())
        .cloned()
        .unwrap_or_default();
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
pub(super) fn build_shell_session_view(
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
