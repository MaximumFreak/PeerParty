use crate::*;
#[cfg(unix)]
use peerparty_display::unix::input;
#[cfg(windows)]
use peerparty_input::input;
use peerparty_layout::{StudioInfo, StudioPad, StudioSync};
use peerparty_perf::PerfSnapshot;
type ShellUi = crate::ShellUi;

#[test]
fn performance_tab_renders_live_stage_osd_and_per_player_controls() {
    use peerparty_perf::{
        CaptureKind, CopyPerf, IssueKind, IssueSeverity, PerfFix, PerfHudMode, PerfIssue,
        SystemPerf,
    };
    let mut shell = ShellUi::new();
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open(
        ShellTab::Performance,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: true,
        },
    );
    shell.perf_tab.selected_pane = Some(0);
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![Some((960, 1080)), Some((960, 1080))],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Split Test".into(),
            player_count: 2,
            total_players: 2,
            ..Default::default()
        },
        perf: ShellPerfView {
            render_scale: 85,
            pane_render_scales: vec![100, 75],
            pane_scale_overrides: vec![Some(100), Some(75)],
            pane_fps_caps: vec![None, Some(60)],
            vram_budget_at_launch: true,
            vram_budget_saved: false,
            cpu_balance_at_launch: true,
            cpu_balance_live: true,
            priority_boost: true,
            perf_hud: PerfHudMode::Full,
            perf_hud_graph: true,
            upscale: true,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let copy = |i: usize, fps: f32, scale: u8| CopyPerf {
        index: i,
        name: format!("Player {}", i + 1),
        pid: 2000 + i as u32,
        gone: false,
        fps,
        frame_ms: 1000.0 / fps,
        fps_1pct_low: fps * 0.9,
        frame_ms_p99: 1000.0 / (fps * 0.9),
        pacing_jitter_ms: 0.4,
        has_ring_perf: true,
        cpu_pct: 21.0,
        gpu_pct: Some(41.0),
        vram_mib: Some(2100),
        ram_mib: 3100,
        threads: 28,
        capture: CaptureKind::GpuShared,
        api: "d3d11".into(),
        viewport: (960, 1080),
        render_scale: scale,
        monitor: 0,
        monitor_hz: 60,
        fps_history: vec![60.0, 59.0, 60.0, 58.0, 60.0],
        frame_ms_history: vec![16.6, 16.9, 16.7, 17.2, 16.7],
    };
    let perf = PerfSnapshot {
        copies: vec![copy(0, 60.0, 100), copy(1, 58.0, 75)],
        system: SystemPerf {
            logical_cores: 16,
            cpu_pct: 46.0,
            gpu_pct: Some(82.0),
            gpu_name: "Test GPU".into(),
            gpu_temp_c: Some(64.0),
            gpu_power_w: Some(140.0),
            ram_used_mib: 14000,
            ram_total_mib: 32768,
            vram_used_mib: 5400,
            vram_budget_mib: 12288,
            target_hz: 60,
            cpu_history: vec![44.0, 46.0],
            gpu_history: vec![80.0, 82.0],
        },
        issues: vec![PerfIssue {
            kind: IssueKind::GpuBottleneck,
            severity: IssueSeverity::Warning,
            title: "Test issue".into(),
            detail: "Test detail".into(),
            fix: Some(PerfFix::SetRenderScale(75)),
        }],
    };
    for frametime_graph in [false, true] {
        shell.perf_tab.graph_frametime = frametime_graph;
        shell.mark_dirty();
        let (_, layer, stage_px) = shell.tick(ShellTickArgs {
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: 2.0 + f64::from(u8::from(frametime_graph)),
            pad: StudioPad::default(),
            studio_info: &info,
            view: &view,
            perf: &perf,
            gpu_mode: true,
            hwnd: 0,
            accept_input: true,
        });
        assert!(layer.is_some(), "Performance tab should emit a GPU layer");
        assert!(
            stage_px.is_some(),
            "Performance tab should emit a Live Stage rect"
        );
        if let Some((_, mut td)) = layer {
            td.clear();
        }
    }

    // Expanding notices pins them and controller B collapses the drawer without closing the shell.
    shell.perf_tab.notices = Some(PerfNoticesDrawer {
        pinned: perf.issues.clone(),
        applied: Vec::new(),
    });
    shell.mark_dirty();
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 4.0,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(shell.perf_tab.notices.is_some());
    let pad_b = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::EAST,
        ..Default::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 4.1,
        pad: pad_b,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell.perf_tab.notices.is_none(),
        "B should collapse the notices drawer first"
    );
    assert!(
        shell.is_opening(),
        "B collapsing notices must not close the shell"
    );
}

#[test]
fn performance_notices_appearing_do_not_steal_or_shift_dpad_focus() {
    use peerparty_perf::{
        CaptureKind, CopyPerf, IssueKind, IssueSeverity, PerfFix, PerfIssue, SystemPerf,
    };
    let mut shell = ShellUi::new();
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open(
        ShellTab::Performance,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: false,
        },
    );
    let info = StudioInfo {
        screen: (1280, 800),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![Some((640, 800)), Some((640, 800))],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Deck Test".into(),
            player_count: 2,
            total_players: 2,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let copy = |i: usize| CopyPerf {
        index: i,
        name: format!("Player {}", i + 1),
        pid: 3000 + i as u32,
        gone: false,
        fps: 45.0,
        frame_ms: 22.2,
        fps_1pct_low: 35.0,
        frame_ms_p99: 28.5,
        pacing_jitter_ms: 0.5,
        has_ring_perf: true,
        cpu_pct: 30.0,
        gpu_pct: Some(80.0),
        vram_mib: Some(500),
        ram_mib: 1024,
        threads: 16,
        capture: CaptureKind::PixelCopy,
        api: "vulkan".into(),
        viewport: (640, 800),
        render_scale: 100,
        monitor: 0,
        monitor_hz: 90,
        fps_history: vec![45.0, 44.0, 46.0],
        frame_ms_history: vec![22.2, 22.7, 21.7],
    };
    let mut perf = PerfSnapshot {
        copies: vec![copy(0), copy(1)],
        system: SystemPerf {
            logical_cores: 8,
            target_hz: 90,
            ..Default::default()
        },
        issues: Vec::new(),
    };

    // Initial render with 0 issues, then D-pad down to focus the first control in Per-Player Telemetry.
    let pad_down = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::DOWN,
        ..Default::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.0,
        pad: pad_down,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.05,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let focused_before = shell.ctx.memory(|m| m.focused());
    assert!(
        focused_before.is_some(),
        "D-pad should focus a Performance panel control"
    );

    // Suddenly surface 4 live notices: notices stay collapsed and focused widget ID must remain unchanged.
    perf.issues = vec![
        PerfIssue {
            kind: IssueKind::UnevenFps,
            severity: IssueSeverity::Warning,
            title: "Uneven".into(),
            detail: "d".into(),
            fix: Some(PerfFix::LockSharedFps(30)),
        },
        PerfIssue {
            kind: IssueKind::HighVram,
            severity: IssueSeverity::Warning,
            title: "VRAM".into(),
            detail: "d".into(),
            fix: Some(PerfFix::SetRenderScale(33)),
        },
        PerfIssue {
            kind: IssueKind::GpuBottleneck,
            severity: IssueSeverity::Warning,
            title: "GPU".into(),
            detail: "d".into(),
            fix: Some(PerfFix::SetRenderScale(33)),
        },
        PerfIssue {
            kind: IssueKind::FrameStutter,
            severity: IssueSeverity::Info,
            title: "Stutter".into(),
            detail: "d".into(),
            fix: Some(PerfFix::EnablePriorityBoost),
        },
    ];
    shell.mark_dirty();
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.5,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell.perf_tab.notices.is_none(),
        "notices must not auto-expand"
    );
    assert_eq!(
        shell.ctx.memory(|m| m.focused()),
        focused_before,
        "new notices must not shift or steal D-pad focus"
    );
}

#[test]
fn local_player_with_this_pc_false_matches_by_me_id_without_duplicating_in_your_network() {
    let copy0 = peerparty_rt::game_state::GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "0e044255d791193587641c41eeb82667", "name": "PlayerOne", "ip": "10.243.174.220"},
        "peers": []
    }));
    let copy1 = peerparty_rt::game_state::GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "1f6b79b90ebb7869101fad7f5248381c", "name": "PlayerOne (2)", "ip": "10.255.160.1"},
        "peers": [
            {"id": "0e044255d791193587641c41eeb82667", "name": "PlayerOne", "status": "#Status_InLobby", "with_me": false, "ip": "10.243.174.220", "this_pc": false, "same_build": true, "via": "lan"},
            {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "name": "RemoteFriend", "status": "In menu", "with_me": false, "ip": "192.168.1.99", "this_pc": false, "same_build": true, "via": "lan"}
        ]
    }));
    let players = vec![
        ShellPlayerRow {
            index: 0,
            name: "PlayerOne".into(),
            gone: false,
            visual_state: PaneVisualState::GpuLive,
            muted: false,
            zoomed: false,
            pad_pressed: false,
        },
        ShellPlayerRow {
            index: 1,
            name: "PlayerOne (2)".into(),
            gone: false,
            visual_state: PaneVisualState::GpuLive,
            muted: false,
            zoomed: false,
            pad_pressed: false,
        },
    ];
    let copies = vec![copy0, copy1.clone()];
    let (matched, extra) = crate::players::partition_local_peers(&copy1, &players, &copies, 1);
    assert_eq!(matched.len(), 2);
    assert_eq!(
        matched[0].map(|p| p.id.as_str()),
        Some("0e044255d791193587641c41eeb82667"),
        "P1 must match onto its Local Players row"
    );
    assert!(
        matched[1].is_none(),
        "active copy P2 has no peer row for itself"
    );
    assert_eq!(
        extra.len(),
        1,
        "P1 must not appear as a duplicate in YOUR NETWORK"
    );
    assert_eq!(extra[0].id, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
}

#[test]
fn players_panel_traps_dpad_up_and_keeps_focus_when_alerts_appear() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open(
        ShellTab::Players,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: false,
        },
    );
    let info = StudioInfo {
        screen: (1280, 800),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![Some((640, 800)), Some((640, 800))],
    };
    let mut view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Spatial Nav Test".into(),
            player_count: 2,
            total_players: 2,
            players: vec![
                ShellPlayerRow {
                    index: 0,
                    name: "P1".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
                ShellPlayerRow {
                    index: 1,
                    name: "P2".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
            ],
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    let mut t = 1.0;

    // Land initial panel-first focus inside Players panel (P1's Zoom button in Local Players).
    for _ in 0..2 {
        let (_, layer, _) = shell.tick(ShellTickArgs {
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: t,
            pad: StudioPad::default(),
            studio_info: &info,
            view: &view,
            perf: &perf,
            gpu_mode: true,
            hwnd: 0,
            accept_input: true,
        });
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        t += 0.05;
    }
    let below_alerts = shell.ctx.memory(|m| m.focused());
    assert!(
        below_alerts.is_some(),
        "Players panel should receive initial focus"
    );

    // Step Up to the top of the Players panel (Close Session), then verify pressing Up
    // once more stays trapped and never escapes into the top bar.
    let up = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::UP,
        ..StudioPad::default()
    };
    for _ in 0..4 {
        let (_, layer, _) = shell.tick(ShellTickArgs {
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: t,
            pad: up,
            studio_info: &info,
            view: &view,
            perf: &perf,
            gpu_mode: true,
            hwnd: 0,
            accept_input: true,
        });
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        t += 0.05;
        let (_, layer, _) = shell.tick(ShellTickArgs {
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: t,
            pad: StudioPad::default(),
            studio_info: &info,
            view: &view,
            perf: &perf,
            gpu_mode: true,
            hwnd: 0,
            accept_input: true,
        });
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        t += 0.05;
    }
    let top_btn = shell.ctx.memory(|m| m.focused());
    assert!(
        top_btn.is_some() && top_btn != below_alerts,
        "Up should reach header controls at top of Players panel"
    );
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: up,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    assert_eq!(
        shell.ctx.memory(|m| m.focused()),
        top_btn,
        "Up at top of Players panel must not escape into top bar"
    );

    // Step Down back into Local Players, then suddenly surface a Firewall alert + Game Bar tip above it.
    let down = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::DOWN,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: down,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let in_local_players = shell.ctx.memory(|m| m.focused());
    assert!(
        in_local_players.is_some() && in_local_players != top_btn,
        "Down should move into Local Players controls"
    );

    shell.gamebar_tip = true;
    view.session.firewall = Some(peerparty_rt::game_state::Firewall {
        title: "Firewall blocked".into(),
        detail: "Allow PeerParty".into(),
    });
    shell.mark_dirty();
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert_eq!(
        shell.ctx.memory(|m| m.focused()),
        in_local_players,
        "suddenly appearing alerts above must not shift or steal D-pad focus"
    );
}

#[test]
fn launching_focuses_stage_pane_and_enters_on_confirm() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open_launching(ShellOpenArgs {
        slots,
        sync: StudioSync::Full,
        animations: false,
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        cursor_rel_px: None,
        initial_pad: 0,
        show_pointer: false,
    });
    let info = StudioInfo {
        screen: (1280, 800),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None, None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Launch Focus Test".into(),
            player_count: 2,
            total_players: 2,
            players: vec![
                ShellPlayerRow {
                    index: 0,
                    name: "P1".into(),
                    gone: false,
                    visual_state: PaneVisualState::Starting,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
                ShellPlayerRow {
                    index: 1,
                    name: "P2".into(),
                    gone: false,
                    visual_state: PaneVisualState::Waiting,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
            ],
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    let mut t = 1.0;

    // Initial focus during split-screen launch lands on the stage pane window.
    for _ in 0..2 {
        let (_, layer, _) = shell.tick(ShellTickArgs {
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: t,
            pad: StudioPad::default(),
            studio_info: &info,
            view: &view,
            perf: &perf,
            gpu_mode: true,
            hwnd: 0,
            accept_input: true,
        });
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        t += 0.05;
    }
    let stage_id = shell.ctx.memory(|m| m.focused());
    assert!(
        stage_id.is_some(),
        "Stage pane window should receive initial focus while starting"
    );

    // Pressing Right bridges into the Players panel, and Left returns to the stage pane window.
    let right = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::RIGHT,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: right,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let panel_id = shell.ctx.memory(|m| m.focused());
    assert!(
        panel_id.is_some() && panel_id != stage_id,
        "Right from stage pane should move focus into Players panel"
    );

    let left = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::LEFT,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: left,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    assert_eq!(
        shell.ctx.memory(|m| m.focused()),
        stage_id,
        "Left from Players panel should return focus to stage pane"
    );

    // Pressing South (A) while focused on the stage pane enters the game immediately.
    let south = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::SOUTH,
        ..StudioPad::default()
    };
    let (actions, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: south,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        actions.iter().any(|a| matches!(a, ShellAction::Resume)),
        "Confirming focused stage pane should enter the session"
    );
    assert!(
        !shell.is_opening(),
        "Shell should begin closing when entering from focused stage pane"
    );
}

#[test]
fn one_copy_hides_the_sharing_switches() {
    use eframe::egui;
    fn texts(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => out.push_str(t.galley.text()),
            egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
            _ => {}
        }
    }
    peerparty_rt::i18n::set("en");
    for sharing in [false, true] {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 800.0),
            )),
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut shown = String::new();
        // A first frame lets the card size itself.
        for _ in 0..2 {
            let mut out = ctx.run_ui(input.clone(), |ui| {
                crate::perf_cards::draw_perf_hardware_card(
                    ui,
                    &ShellSessionView::default(),
                    sharing,
                    &mut actions,
                );
            });
            shown.clear();
            out.shapes.iter().for_each(|s| texts(&s.shape, &mut shown));
            out.textures_delta.clear();
        }
        for label in [
            peerparty_rt::t!("game.adv_vram_budget"),
            peerparty_rt::t!("game.adv_cpu_balance"),
        ] {
            assert_eq!(shown.contains(label), sharing, "{label}: {shown}");
        }
        assert!(shown.contains(peerparty_rt::t!("perf.priority_boost")));
    }
}
