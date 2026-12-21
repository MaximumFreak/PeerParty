use super::*;
type ShellUi = super::ShellUi;
use super::chrome::draw_gpu_cursor;
use super::inputs::{layout_pane_chips, next_unassigned_pane, step_target_pane};

#[test]
fn stage_rect_lerps_cleanly_between_fullscreen_and_framed_modes() {
    let screen = vec2(1920.0, 1080.0);
    let full = compute_stage_rect(screen, ShellTab::Players, 0.0);
    assert_eq!(full, Rect::from_min_size(Pos2::ZERO, screen));

    let inputs = compute_stage_rect(screen, ShellTab::Inputs, 1.0);
    assert!(inputs.left() > 0.0 && inputs.top() > TOP_BAR_H);
    assert!(inputs.width() < screen.x * 0.70 && inputs.width() > screen.x * 0.45);
    // Preserves 16:9 monitor aspect ratio accurately.
    let ratio = inputs.width() / inputs.height();
    assert!((ratio - 16.0 / 9.0).abs() < 0.02, "ratio={ratio}");

    let players = compute_stage_rect(screen, ShellTab::Players, 1.0);
    let settings = compute_stage_rect(screen, ShellTab::Settings, 1.0);
    assert_eq!(
        players, settings,
        "Players and Settings share the generous right-side panel geometry"
    );
    assert!(
        players.width() < inputs.width(),
        "Players/Settings give a wider right panel than compact Inputs"
    );

    let layout = compute_stage_rect(screen, ShellTab::Layout, 1.0);
    assert!(
        layout.width() > inputs.width(),
        "Layout tab should give a wider hero stage than side-panel tabs"
    );
    assert!(layout.top() >= TOP_BAR_H + 60.0);

    let mid = compute_stage_rect(screen, ShellTab::Players, 0.5);
    assert!(mid.width() < full.width() && mid.width() > players.width());
}

#[test]
fn shell_ui_renders_all_six_unified_tabs_and_animates_open_close() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open(
        ShellTab::Performance,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((600, 400)),
        0,
        true,
    );
    assert!(shell.is_visible());
    assert_eq!(shell.stage_t, 1.0);
    assert_eq!(shell.pointer.cursor, pos2(600.0, 400.0));

    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 2,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            ..Default::default()
        },
        perf: ShellPerfView {
            render_scale: 100,
            upscale: true,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 2,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    assert_eq!(ShellTab::ALL.len(), 6);
    for tab in ShellTab::ALL {
        shell.tab = tab;
        let (_, layer, stage_px) = shell.tick(
            (1920, 1080),
            1.0,
            1.0,
            1.0,
            StudioPad::default(),
            &info,
            &view,
            &perf,
            true,
            0,
            true,
        );
        assert!(layer.is_some(), "tab {tab:?} should emit a GPU layer");
        assert!(stage_px.is_some(), "tab {tab:?} should emit a stage rect");
        if let Some((_, mut td)) = layer {
            td.clear();
        }
    }
    let close_actions = shell.begin_close(&info);
    assert!(
        close_actions
            .iter()
            .any(|a| matches!(a, ShellAction::Resume))
    );
    assert!(!shell.is_visible());
}

#[test]
fn players_tab_renders_live_session_overlay_features_and_room_settings() {
    let _input_guard = input::TEST_LOCK.lock();
    peerparty_rt::i18n::set("en");
    let mut shell = ShellUi::new(true);
    let slots = vec![
        PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(
            0.0, 0.0, 0.5, 1.0,
        )),
        PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(
            0.5, 0.0, 0.5, 1.0,
        )),
    ];
    shell.open(
        ShellTab::Players,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((900, 400)),
        0,
        true,
    );
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None, None],
    };
    let mut game = peerparty_rt::game_state::GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "p1", "name": "Alice", "ip": "10.240.0.1"},
        "peers": [
            {"id": "lan1", "name": "Casey", "status": "In lobby", "with_me": false, "ip": "192.168.1.25", "same_build": true, "via": "lan"},
            {"id": "pub1", "name": "Morgan", "status": "Playing", "with_me": false, "same_build": true, "via": "public", "fp": "ABCD-1234"},
            {"id": "srv1", "name": "Frontier Dedicated", "status": "", "with_me": false, "ip": "192.168.1.50", "server": true, "via": "lan"}
        ],
        "lobby": {"id": "ROOM9", "kind": "photon.room", "max": 4, "members": [{"id": "p1", "name": "Alice", "owner": true}]},
        "can_invite": true,
        "codes": true,
        "sdks": ["Steam", "Photon"],
        "internet": [{"mode": "public", "online": true, "nat": "hole-punch friendly", "dht_nodes": 24, "found": 1, "peers": [{"name": "Morgan", "rtt_ms": 32, "ipv6": true}]}]
    }));
    game.voice_in_use = true;
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Starlight Co-op".into(),
            player_count: 2,
            total_players: 2,
            players: vec![
                ShellPlayerRow {
                    index: 0,
                    name: "Alice".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
                ShellPlayerRow {
                    index: 1,
                    name: "Bob".into(),
                    gone: false,
                    visual_state: PaneVisualState::Starting,
                    muted: true,
                    zoomed: false,
                    pad_pressed: false,
                },
            ],
            invites: vec![
                ShellInviteRow {
                    copy_idx: 0,
                    seq: 1,
                    from: "lan1".into(),
                    name: "Casey".into(),
                    kind: "invited you".into(),
                    code: String::new(),
                },
                ShellInviteRow {
                    copy_idx: 1,
                    seq: 2,
                    from: "pub1".into(),
                    name: "Morgan".into(),
                    kind: String::new(),
                    code: "XY77".into(),
                },
            ],
            game,
            firewall: Some(peerparty_rt::game_state::Firewall {
                title: "Windows Firewall blocks game.exe".into(),
                detail: "Other players can't connect to you.".into(),
            }),
            ..Default::default()
        },
        perf: ShellPerfView {
            render_scale: 100,
            upscale: true,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(view.has_alerts());
    let perf = PerfSnapshot::default();
    let (_, layer, stage_px) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    assert!(layer.is_some());
    assert!(stage_px.is_some());
    if let Some((_, mut td)) = layer {
        td.clear();
    }
}

#[test]
fn players_tab_command_centre_deduplicates_local_peers_and_tracks_multi_copy_alerts() {
    let _input_guard = input::TEST_LOCK.lock();
    peerparty_rt::i18n::set("en");
    let mut shell = ShellUi::new(true);
    let slots = vec![
        PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(
            0.0, 0.0, 0.5, 1.0,
        )),
        PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(
            0.5, 0.0, 0.5, 1.0,
        )),
    ];
    shell.open(
        ShellTab::Players,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((900, 400)),
        0,
        true,
    );
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None, None],
    };
    let copy0 = peerparty_rt::game_state::GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "p1", "name": "Timber", "ip": "10.251.9.41"},
        "peers": [
            {"id": "p2_peer", "name": "Timber2", "status": "In menu", "with_me": false, "ip": "10.251.9.42", "this_pc": true, "same_build": true, "via": "lan"},
            {"id": "osrv1", "name": "Cloud Arena", "status": "", "with_me": false, "server": true, "via": "public", "fp": "CAFE-BEEF"}
        ],
        "can_invite": true,
        "codes": true
    }));
    let mut copy1 = peerparty_rt::game_state::GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "p2", "name": "Timber2", "ip": "10.251.9.42"},
        "peers": [
            {"id": "p1_peer", "name": "Timber", "status": "In lobby", "with_me": false, "ip": "10.251.9.41", "this_pc": true, "same_build": true, "via": "lan"}
        ],
        "lobby": {"id": "ABCD", "kind": "photon.room", "max": 4, "members": [{"id": "p2", "name": "Timber2", "owner": true}]},
        "codes": true
    }));
    copy1.other_version = 1;
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            total_players: 2,
            focus_copy: 1,
            players: vec![
                ShellPlayerRow {
                    index: 0,
                    name: "Timber".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
                ShellPlayerRow {
                    index: 1,
                    name: "Timber2".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
            ],
            game: copy0.clone(),
            copies: vec![copy0, copy1],
            ..Default::default()
        },
        perf: ShellPerfView {
            render_scale: 100,
            upscale: true,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(
        view.has_alerts(),
        "alerts on copy 1 must surface via has_alerts()"
    );
    let perf = PerfSnapshot::default();
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    assert!(layer.is_some());
    assert_eq!(
        shell.players_tab.active_copy, 1,
        "active_copy should initialize to focus_copy on open"
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
}

#[test]
fn launch_mode_starts_framed_on_players_tab_and_cancels_auto_zoom_on_tab_switch() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open_launching(
        slots,
        StudioSync::Full,
        true,
        (1920, 1080),
        1.0,
        1.0,
        Some((600, 400)),
        0,
        true,
    );
    assert!(shell.is_visible());
    assert_eq!(shell.tab, ShellTab::Players);
    assert_eq!(shell.stage_t, 1.0);
    assert!(shell.is_auto_zoom_pending());
    assert!(shell.is_animating());

    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            total_players: 2,
            ..Default::default()
        },
        perf: ShellPerfView {
            render_scale: 100,
            upscale: true,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    // Switching away from Session cancels auto-zoom so user stays in the shell uninterrupted.
    shell.tab = ShellTab::Layout;
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    assert!(!shell.is_auto_zoom_pending());
    if let Some((_, mut td)) = layer {
        td.clear();
    }
}

#[test]
fn unfocused_shell_ignores_input_and_syncs_cursor_on_return() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open_launching(
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((200, 150)),
        0,
        true,
    );
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            total_players: 2,
            ..Default::default()
        },
        perf: ShellPerfView {
            render_scale: 100,
            upscale: true,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    // While unfocused (a startup dialog owns foreground), gamepad Back/B must not close the shell.
    let b_pad = StudioPad {
        buttons: peerparty_input::pad::BACK,
        ..StudioPad::default()
    };
    let (acts, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        b_pad,
        &info,
        &view,
        &perf,
        true,
        0,
        false,
    );
    assert!(acts.is_empty());
    assert!(shell.is_visible());
    assert!(shell.is_opening());
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    // Returning focus re-syncs the software cursor to the real cursor position.
    shell.sync_cursor_rel((1920, 1080), Some((960, 540)));
    assert_eq!(shell.pointer.cursor, pos2(960.0, 540.0));
}

#[test]
fn pane_placeholders_map_strictly_inside_stage_rect_at_125_dpi() {
    let ppp = 1.25f32;
    let screen_pt = vec2(3440.0 / ppp, 1440.0 / ppp);
    let stage = compute_stage_rect(screen_pt, ShellTab::Players, 1.0);
    let left_slot = PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(
        0.0, 0.0, 0.5, 1.0,
    ));
    let right_slot = PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(
        0.5, 0.0, 0.5, 1.0,
    ));

    let left = map_slot_to_stage(&left_slot, stage);
    let right = map_slot_to_stage(&right_slot, stage);

    assert!(stage.contains_rect(left), "left={left:?} stage={stage:?}");
    assert!(
        stage.contains_rect(right),
        "right={right:?} stage={stage:?}"
    );
    assert!((left.right() - right.left()).abs() < 0.01);
    assert!((left.width() + right.width() - stage.width()).abs() < 0.5);
    assert!((left.height() - stage.height()).abs() < 0.5);
    assert!((right.height() - stage.height()).abs() < 0.5);
}

#[test]
fn gpu_cursor_renders_all_contextual_icons() {
    let ctx = egui::Context::default();
    let icons = [
        egui::CursorIcon::Default,
        egui::CursorIcon::PointingHand,
        egui::CursorIcon::Text,
        egui::CursorIcon::Crosshair,
        egui::CursorIcon::ResizeHorizontal,
        egui::CursorIcon::ResizeVertical,
        egui::CursorIcon::ResizeNwSe,
        egui::CursorIcon::ResizeNeSw,
        egui::CursorIcon::Grab,
        egui::CursorIcon::Grabbing,
    ];
    for icon in icons {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            draw_gpu_cursor(ui.ctx(), pos2(120.0, 80.0), icon);
        });
        assert!(
            !out.shapes.is_empty(),
            "icon {icon:?} should emit cursor shapes"
        );
        out.textures_delta.clear();
    }
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| {
        draw_gpu_cursor(ui.ctx(), pos2(120.0, 80.0), egui::CursorIcon::None);
    });
    assert!(
        out.shapes.is_empty(),
        "CursorIcon::None should emit no cursor shapes"
    );
    out.textures_delta.clear();
}

fn sample_inputs_view() -> (Vec<PaneSlot>, StudioInfo, ShellSessionView) {
    let slots = vec![
        PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(
            0.0, 0.0, 0.5, 1.0,
        )),
        PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(
            0.5, 0.0, 0.5, 1.0,
        )),
    ];
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None, None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Starlight Co-op".into(),
            player_count: 2,
            total_players: 2,
            players: vec![
                ShellPlayerRow {
                    index: 0,
                    name: "Alice".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
                ShellPlayerRow {
                    index: 1,
                    name: "Bob".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    pad_pressed: false,
                },
            ],
            ..Default::default()
        },
        input: ShellInputView {
            inputs_ready: true,
            profiles: vec![InstanceInputs::auto(), InstanceInputs::auto()],
            kbm_devices: vec![
                KbmDeviceInfo {
                    key: 0x1111,
                    token: "kb:0000000000001111".into(),
                    kind: KbmKind::Keyboard,
                    label: "Mechanical Keyboard".into(),
                    badge: "USB".into(),
                    active: true,
                    last_activity: "W".into(),
                },
                KbmDeviceInfo {
                    key: 0x2222,
                    token: "mouse:0000000000002222".into(),
                    kind: KbmKind::Mouse,
                    label: "Optical Mouse".into(),
                    badge: "USB".into(),
                    active: false,
                    last_activity: String::new(),
                },
            ],
            pad_devices: vec![DeviceInfo {
                id: "xinput:0".into(),
                label: "Wireless Gamepad #1".into(),
                badge: "XInput #1".into(),
                kind: peerparty_input::pad::DeviceKind::Gamepad,
                style: Style::Xbox,
                active: false,
            }],
            seated_pads: vec![vec![], vec!["Wireless Gamepad #1".into()]],
            ..Default::default()
        },
        perf: ShellPerfView {
            render_scale: 100,
            upscale: true,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
    };
    (slots, info, view)
}

#[test]
fn inputs_tab_renders_categorized_devices_and_dimmed_live_panes() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        true,
        (1920, 1080),
        1.0,
        1.0,
        Some((200, 200)),
        0,
        true,
    );
    shell.stage_t = 1.0;

    let perf = PerfSnapshot::default();
    let (acts, layer, stage_px) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    assert!(acts.is_empty());
    assert!(layer.is_some());
    assert!(stage_px.is_some());
    assert_eq!(
        shell.inputs_tab.pane_rects.len(),
        2,
        "both dimmed live panes should be registered"
    );
    assert!(shell.inputs_tab.pane_rects[0].1.max.x <= shell.inputs_tab.pane_rects[1].1.min.x + 1.0);
    assert!(
        shell.inputs_tab.any_active,
        "active keyboard should keep Touch-to-Identify pulse alive"
    );
    assert!(shell.is_animating());
    if let Some((_, mut td)) = layer {
        td.clear();
    }
}

#[test]
fn inputs_tab_drag_drop_assigns_to_pane_and_snaps_back_on_miss() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        true,
        (1920, 1080),
        1.0,
        1.0,
        Some((1500, 300)),
        0,
        true,
    );
    shell.stage_t = 1.0;
    let perf = PerfSnapshot::default();
    // Initial frame populates `pane_rects`.
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let p2_center = shell.inputs_tab.pane_rects[1].1.center();
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };

    // Simulate active sidebar drag released directly onto P2's dimmed live pane.
    shell.inputs_tab.input_drag = Some(InputDrag {
        device: kb.clone(),
        from_pane: None,
        origin: pos2(1500.0, 300.0),
        start_pos: pos2(1500.0, 300.0),
        ghost_pos: p2_center,
        phase: DragPhase::Active {
            picked_at: Instant::now(),
        },
    });
    shell.pointer.cursor = p2_center;
    shell.pointer.down = false;
    let mut actions = Vec::new();
    let stage_rect = compute_stage_rect(vec2(1920.0, 1080.0), ShellTab::Inputs, 1.0);
    shell.draw_inputs_stage_overlay(
        &shell.ctx.clone(),
        stage_rect,
        1.0,
        &info,
        &view,
        p2_center,
        false,
        false,
        true,
        false,
        &mut actions,
    );
    assert!(
        actions.iter().any(
            |a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)
        ),
        "dropping onto P2 should emit AssignInputDevice"
    );
    assert_eq!(
        shell.inputs_tab.drop_ripples.len(),
        1,
        "drop should spawn an expanding ripple"
    );

    // Simulate active sidebar drag released outside all panes -> snap-back animation.
    shell.inputs_tab.input_drag = Some(InputDrag {
        device: kb.clone(),
        from_pane: None,
        origin: pos2(1500.0, 300.0),
        start_pos: pos2(1500.0, 300.0),
        ghost_pos: pos2(1600.0, 900.0),
        phase: DragPhase::Active {
            picked_at: Instant::now(),
        },
    });
    actions.clear();
    shell.draw_inputs_stage_overlay(
        &shell.ctx.clone(),
        stage_rect,
        1.0,
        &info,
        &view,
        pos2(1600.0, 900.0),
        false,
        false,
        true,
        false,
        &mut actions,
    );
    assert!(
        actions.is_empty(),
        "missing all panes from sidebar should not assign"
    );
    assert_eq!(
        shell.inputs_tab.snap_backs.len(),
        1,
        "miss should trigger smooth snap-back"
    );
}

#[test]
fn inputs_tab_controller_pick_step_assign_and_cancel_flow() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        false,
    );
    let perf = PerfSnapshot::default();
    // Frame 1: focus lands on first device card (Mechanical Keyboard).
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    // Frame 2: press South (A) on focused device card -> enters pane-targeting mode on P1 (0).
    let pad_a = StudioPad {
        buttons: peerparty_input::pad::SOUTH,
        connected: true,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.1,
        pad_a,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell.inputs_tab.selected_device.is_some(),
        "pressing A on device card should pick it up"
    );
    assert_eq!(
        shell.inputs_tab.pad_target_pane,
        Some(0),
        "initial target should be unassigned P1"
    );

    // Release A, then press Right on D-pad -> target moves to P2 (1).
    let pad_idle = StudioPad {
        connected: true,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.2,
        pad_idle,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let pad_right = StudioPad {
        buttons: peerparty_input::pad::RIGHT,
        connected: true,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.3,
        pad_right,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert_eq!(
        shell.inputs_tab.pad_target_pane,
        Some(1),
        "D-pad Right should move halo to P2"
    );

    // Press B (East) -> cancels pane-targeting mode WITHOUT closing the shell!
    let pad_b = StudioPad {
        buttons: peerparty_input::pad::EAST,
        connected: true,
        ..StudioPad::default()
    };
    let (acts, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.4,
        pad_b,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(acts.is_empty());
    assert!(
        shell.is_opening(),
        "B while targeting must cancel targeting, not close shell"
    );
    assert!(shell.inputs_tab.pad_target_pane.is_none());
    assert!(shell.inputs_tab.selected_device.is_none());

    // Pick again and press A -> assigns to P2!
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };
    shell.inputs_tab.selected_device = Some(kb.clone());
    shell.inputs_tab.pad_target_pane = Some(1);
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.5,
        pad_idle,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let (acts, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.6,
        pad_a,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        acts.iter().any(
            |a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)
        ),
        "pressing A in pane-targeting mode should assign device to targeted pane"
    );
    assert!(shell.inputs_tab.pad_target_pane.is_none());
    assert!(shell.inputs_tab.selected_device.is_none());
}

#[test]
fn inputs_tab_quick_assign_pills_toggle_assign_and_unassign() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, mut view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((200, 200)),
        0,
        true,
    );
    let perf = PerfSnapshot::default();
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };
    let (tok, _) = kb.name_entry();

    // Render twice so egui ScrollArea / Area layout settles before reading P1 pill rect.
    for t in [1.0, 1.05] {
        shell.cache.dirty = true;
        let (_, layer, _) = shell.tick(
            (1920, 1080),
            1.0,
            1.0,
            t,
            StudioPad::default(),
            &info,
            &view,
            &perf,
            true,
            0,
            true,
        );
        if let Some((_, mut td)) = layer {
            td.clear();
        }
    }
    let p1_rect = shell
        .ctx
        .data(|d| d.get_temp::<Rect>(egui::Id::unique(("shell-inputs-pill", &tok, 0usize))))
        .expect("P1 quick-assign pill rect recorded");

    // Click P1 pill when unassigned -> emits AssignInputDevice { target: 0 }.
    let mut actions = Vec::new();
    let click_at = |shell: &mut ShellUi,
                    view: &ShellSessionView,
                    pos: Pos2,
                    t0: f64,
                    actions: &mut Vec<ShellAction>| {
        let stage_rect = compute_stage_rect(vec2(1920.0, 1080.0), ShellTab::Inputs, 1.0);
        for (dt, down, pressed, released) in [
            (0.0, false, false, false),
            (0.05, true, true, false),
            (0.10, false, false, true),
        ] {
            let mut evs = vec![egui::Event::PointerMoved(pos)];
            if pressed || released {
                evs.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: down,
                    modifiers: Modifiers::NONE,
                });
            }
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0))),
                time: Some(t0 + dt),
                focused: true,
                events: evs,
                ..Default::default()
            };
            let mut out = shell.ctx.clone().run_ui(raw, |ui| {
                let mut sa = Vec::new();
                let mut ask_close = false;
                shell.draw_shell(
                    ui,
                    vec2(1920.0, 1080.0),
                    stage_rect,
                    &info,
                    view,
                    &perf,
                    Style::Xbox,
                    false,
                    pos,
                    down,
                    pressed,
                    released,
                    false,
                    &mut sa,
                    actions,
                    &mut ask_close,
                );
            });
            out.textures_delta.clear();
        }
    };
    click_at(&mut shell, &view, p1_rect.center(), 1.2, &mut actions);
    assert!(
        actions.iter().any(
            |a| matches!(a, ShellAction::AssignInputDevice { target: 0, device } if device == &kb)
        ),
        "clicking unassigned P1 pill should emit AssignInputDevice"
    );

    // Apply assignment to view and click P1 pill again -> emits UnassignInputDevice { target: 0 }.
    peerparty_input::stage::assign_device_to_instance(&mut view.input.profiles, 0, &kb);
    actions.clear();
    click_at(&mut shell, &view, p1_rect.center(), 1.6, &mut actions);
    assert!(
        actions.iter().any(
            |a| matches!(a, ShellAction::UnassignInputDevice { target: 0, device } if device == &kb)
        ),
        "clicking already-assigned P1 pill should toggle/unassign it"
    );
}

#[test]
fn inputs_tab_single_esc_cancels_drag_or_selection_without_closing_shell() {
    let mut shell = ShellUi::new(true);
    let (slots, _, _) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((200, 200)),
        0,
        true,
    );
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };

    // Active drag: calling handle_esc_dismiss twice with the same `esc_handled` guard
    // (simulating both `esc_now` polling and `Input::Key { vk: 0x1B }` arriving on one tick)
    // must cancel only the drag and leave the shell open.
    shell.inputs_tab.input_drag = Some(InputDrag {
        device: kb.clone(),
        from_pane: None,
        origin: pos2(1500.0, 300.0),
        start_pos: pos2(1500.0, 300.0),
        ghost_pos: pos2(900.0, 400.0),
        phase: DragPhase::Active {
            picked_at: Instant::now(),
        },
    });
    let mut esc_handled = false;
    let mut events = Vec::new();
    let mut close_reason = None;
    shell.handle_esc_dismiss(
        &mut esc_handled,
        false,
        false,
        false,
        true,
        &mut events,
        &mut close_reason,
    );
    shell.handle_esc_dismiss(
        &mut esc_handled,
        false,
        false,
        false,
        false,
        &mut events,
        &mut close_reason,
    );
    assert!(
        shell.inputs_tab.input_drag.is_none(),
        "Esc should cancel active drag"
    );
    assert!(
        close_reason.is_none(),
        "single Esc press must not cascade into closing shell"
    );

    // Selected device + pane targeting: same single-Esc guard cancels only targeting.
    shell.inputs_tab.selected_device = Some(kb);
    shell.inputs_tab.pad_target_pane = Some(0);
    esc_handled = false;
    shell.handle_esc_dismiss(
        &mut esc_handled,
        false,
        false,
        false,
        true,
        &mut events,
        &mut close_reason,
    );
    shell.handle_esc_dismiss(
        &mut esc_handled,
        false,
        false,
        false,
        false,
        &mut events,
        &mut close_reason,
    );
    assert!(shell.inputs_tab.selected_device.is_none());
    assert!(shell.inputs_tab.pad_target_pane.is_none());
    assert!(
        close_reason.is_none(),
        "single Esc press must not close shell while clearing selection"
    );
}

#[test]
fn inputs_tab_keyboard_pane_targeting_arrows_and_enter() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        false,
    );
    let perf = PerfSnapshot::default();
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };
    shell.inputs_tab.selected_device = Some(kb.clone());
    shell.inputs_tab.pad_target_pane = Some(0);

    let mut actions = Vec::new();
    // Right arrow (0x27) steps from P1 (0) to P2 (1).
    assert!(shell.handle_inputs_targeting_key(0x27, &view, &mut actions));
    assert_eq!(shell.inputs_tab.pad_target_pane, Some(1));
    assert!(actions.is_empty());

    // Enter (0x0D) commits assignment to P2 (1) and clears targeting.
    assert!(shell.handle_inputs_targeting_key(0x0D, &view, &mut actions));
    assert!(
        actions.iter().any(
            |a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)
        ),
        "Enter in keyboard pane-targeting mode should assign device to targeted pane"
    );
    assert!(shell.inputs_tab.pad_target_pane.is_none());
    assert!(shell.inputs_tab.selected_device.is_none());
}

#[test]
fn step_target_pane_stays_on_single_visible_pane() {
    let only_p2 = vec![(
        1usize,
        Rect::from_min_size(pos2(20.0, 60.0), vec2(800.0, 450.0)),
    )];
    assert_eq!(
        step_target_pane(1, peerparty_input::pad::RIGHT, &only_p2, 4),
        1
    );
    assert_eq!(
        step_target_pane(0, peerparty_input::pad::LEFT, &only_p2, 4),
        1
    );
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "KB".into(),
    };
    let profiles = vec![InstanceInputs::auto(); 4];
    assert_eq!(next_unassigned_pane(&profiles, &kb, 4, &only_p2), 1);
}

#[test]
fn open_launching_warmup_passes_produce_deltas_and_final_layer() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open_launching(
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        true,
    );
    let perf = PerfSnapshot::default();
    let mut saw_font_delta = false;
    for pass in 0..3 {
        shell.mark_dirty();
        let (actions, frame, stage_px) = shell.tick(
            (1920, 1080),
            1.0,
            1.0,
            1.0 + pass as f64 * 0.016,
            StudioPad::default(),
            &info,
            &view,
            &perf,
            true,
            0,
            pass == 2,
        );
        assert!(actions.is_empty());
        assert!(stage_px.is_some());
        let (layer, mut delta) = frame.expect("marked-dirty launching pass must emit a GPU layer");
        assert!(!layer.shapes.is_empty());
        if !delta.set.is_empty() {
            saw_font_delta = true;
        }
        delta.clear();
    }
    assert!(
        saw_font_delta,
        "offscreen warm-up passes should emit initial font/texture deltas"
    );
}

#[test]
fn tracked_modifier_keys_drive_current_modifiers_for_shift_tab_close() {
    let mut shell = ShellUi::new(true);
    assert!(!shell.current_modifiers().shift);
    shell.input.shift_down = true;
    assert!(
        shell.current_modifiers().shift,
        "tracked Shift state must be visible to Shift+Tab close even when OS key_down is false"
    );
    shell.input.ctrl_down = true;
    assert!(shell.current_modifiers().ctrl);
    shell.input.alt_down = true;
    assert!(shell.current_modifiers().alt);
    shell.input.shift_down = false;
    assert!(!shell.current_modifiers().shift);
}

#[test]
fn inputs_tab_controller_nav_skips_player_mini_pills() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        false,
    );
    let perf = PerfSnapshot::default();
    let mut t = 1.0;
    // Frame 1 & 2: panel-first focus lands on the first device card (Mechanical Keyboard).
    for _ in 0..2 {
        let (_, layer, _) = shell.tick(
            (1920, 1080),
            1.0,
            1.0,
            t,
            StudioPad::default(),
            &info,
            &view,
            &perf,
            true,
            0,
            true,
        );
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        t += 0.05;
    }
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };
    let mouse = StageDevice::Mouse {
        key: 0x2222,
        label: "Optical Mouse".into(),
    };
    assert_eq!(
        shell.inputs_tab.focused_device,
        Some(kb),
        "initial panel-first focus should land on first device card"
    );

    // Press D-pad Down once: must step straight to the second device card, never onto P1/P2 pills.
    let down = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::DOWN,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        t,
        down,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        t,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert_eq!(
        shell.inputs_tab.focused_device,
        Some(mouse),
        "D-pad Down should skip mouse-only P1..PN pills and move directly to the next device card"
    );
}

#[test]
fn layout_pane_chips_adapts_between_horizontal_rows_and_vertical_stack() {
    // Wide pane with 2 chips that fit side-by-side -> 1 horizontal row.
    let rows = layout_pane_chips(&[180.0, 160.0], 520.0, 8.0);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0], vec![(0, 180.0), (1, 160.0)]);

    // Wide pane with 3 chips where first 2 fit on row 1 and 3rd wraps -> 2 rows.
    let rows = layout_pane_chips(&[180.0, 170.0, 190.0], 400.0, 8.0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], vec![(0, 180.0), (1, 170.0)]);
    assert_eq!(rows[1], vec![(2, 190.0)]);

    // Narrow pane (< 320) -> vertical stack (1 chip per row).
    let rows = layout_pane_chips(&[120.0, 120.0], 280.0, 8.0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], vec![(0, 120.0)]);
    assert_eq!(rows[1], vec![(1, 120.0)]);

    // Wide pane but long chip labels that don't fit side-by-side -> vertical stack.
    let rows = layout_pane_chips(&[260.0, 240.0], 420.0, 8.0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], vec![(0, 260.0)]);
    assert_eq!(rows[1], vec![(1, 240.0)]);
}

#[cfg(unix)]
#[test]
fn take_overlay_pixels_returns_none_while_idle_until_marked_dirty() {
    let mut shell = ShellUi::new(false);
    assert!(shell.take_overlay_pixels().is_none());

    let mut canvas = peerparty_gfx::raster::Canvas::new(2, 2);
    canvas.px.fill(0xFF_11_22_33); // ARGB: A=FF, R=11, G=22, B=33
    let built = ShellUi::build_overlay_rgba(&canvas).expect("2x2 overlay");
    assert_eq!((built.width, built.height), (2, 2));
    assert_eq!(&built.rgba[0..4], &[0x11, 0x22, 0x33, 0xFF]);

    shell.cache.overlay_rgba = Some(built);
    shell.cache.overlay_dirty = true;
    assert!(
        shell.take_overlay_pixels().is_some(),
        "first take yields updated overlay"
    );
    assert!(
        shell.take_overlay_pixels().is_none(),
        "idle second take avoids redundant upload"
    );

    shell.mark_dirty();
    assert!(
        shell.take_overlay_pixels().is_some(),
        "mark_dirty re-arms overlay upload for recreated outputs"
    );
}

#[test]
fn stage_rect_for_aspect_preserves_target_monitor_aspect_ratio() {
    // Host monitor is 16:10 (Steam Deck 1280x800), previewing a 16:9 TV or 9:16 portrait display.
    let deck = vec2(1280.0, 800.0);
    let tv_stage = compute_stage_rect_for_aspect(deck, 16.0 / 9.0, ShellTab::Layout, 1.0);
    let tv_ratio = tv_stage.width() / tv_stage.height();
    assert!(
        (tv_ratio - 16.0 / 9.0).abs() < 0.02,
        "expected 16:9 stage ratio, got {tv_ratio:.3}"
    );

    let portrait_stage = compute_stage_rect_for_aspect(deck, 9.0 / 16.0, ShellTab::Players, 1.0);
    let portrait_ratio = portrait_stage.width() / portrait_stage.height();
    assert!(
        (portrait_ratio - 9.0 / 16.0).abs() < 0.02,
        "expected 9:16 stage ratio, got {portrait_ratio:.3}"
    );
    assert!(
        portrait_stage.width() < tv_stage.width(),
        "portrait preview should be narrower than landscape"
    );
}

#[cfg(unix)]
#[test]
fn off_monitor_esc_does_not_dismiss_shell_ui() {
    struct UnixInputGuard(
        #[allow(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for UnixInputGuard {
        fn drop(&mut self) {
            input::capture(false);
            input::set_capture_monitor(None);
            input::clear_keys();
            let _ = input::take();
        }
    }

    let _guard = UnixInputGuard(input::TEST_LOCK.lock());
    input::clear_keys();
    input::set_capture_monitor(Some(1));
    input::capture(true);
    let _ = input::take();

    let mut shell = ShellUi::new(false);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open(
        ShellTab::Players,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        true,
    );
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 2,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 2,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();

    // Warm up initial frame so ShellUi is rendered and idle.
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(shell.is_visible() && shell.is_opening());

    // Esc pressed on unblocked Monitor 0 sets KEYS_DOWN[0x1B] but must not dismiss Monitor 1's ShellUi.
    assert!(!input::push_key_on(0, 0x1B, true));
    assert!(peerparty_display::desktop::key_down(0x1B));
    assert!(!input::global_esc_down());
    let (actions, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.05,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        actions.is_empty(),
        "Monitor 0 Esc must not close Monitor 1 ShellUi (got {} actions)",
        actions.len()
    );
    assert!(shell.is_visible() && shell.is_opening());
    assert!(!input::push_key_on(0, 0x1B, false));

    // Esc pressed on captured Monitor 1 enters QUEUE and dismisses ShellUi.
    assert!(input::push_key_on(1, 0x1B, true));
    let (actions, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.10,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        actions.iter().any(|a| matches!(a, ShellAction::Resume)),
        "Monitor 1 Esc must dismiss ShellUi (got {} actions)",
        actions.len()
    );
    assert!(!shell.is_opening());
}

#[cfg(unix)]
#[test]
fn off_monitor_modifiers_and_tab_do_not_leak_into_shell_ui() {
    struct UnixInputGuard(
        #[allow(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for UnixInputGuard {
        fn drop(&mut self) {
            input::capture(false);
            input::set_capture_monitor(None);
            input::clear_keys();
            let _ = input::take();
        }
    }

    let _guard = UnixInputGuard(input::TEST_LOCK.lock());
    input::clear_keys();
    input::set_capture_monitor(Some(1));
    input::capture(true);
    let _ = input::take();

    // Monitor 0 holds Shift, Ctrl, Alt, and Tab while Monitor 1 opens ShellUi.
    assert!(!input::push_key_on(0, 0xA0, true));
    assert!(!input::push_key_on(0, 0xA2, true));
    assert!(!input::push_key_on(0, 0xA4, true));
    assert!(!input::push_key_on(0, 0x09, true));

    let mut shell = ShellUi::new(false);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open(
        ShellTab::Layout,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        true,
    );
    assert!(!shell.input.shift_down && !shell.input.ctrl_down && !shell.input.alt_down);
    assert!(
        shell.input.tab_armed,
        "Monitor 0 Tab must not disarm Monitor 1 ShellUi"
    );
    let mods = shell.current_modifiers();
    assert!(
        !mods.shift && !mods.ctrl && !mods.alt,
        "Monitor 0 modifiers must not leak into current_modifiers()"
    );

    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 2,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 2,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        !shell.input.alt_down,
        "Monitor 0 Alt must not flip ShellUi alt_down during tick"
    );

    // Monitor 1 pressing Alt still toggles ShellUi alt_down cleanly.
    assert!(input::push_key_on(1, 0xA4, true));
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.05,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell.input.alt_down,
        "Monitor 1 Alt must toggle ShellUi alt_down"
    );
    assert!(shell.current_modifiers().alt);
}

#[test]
fn performance_tab_renders_live_stage_osd_and_per_player_controls() {
    use peerparty_perf::{
        CaptureKind, CopyPerf, IssueKind, IssueSeverity, PerfFix, PerfHudMode, PerfIssue,
        SystemPerf,
    };
    let mut shell = ShellUi::new(false);
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open(
        ShellTab::Performance,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        true,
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
        let (_, layer, stage_px) = shell.tick(
            (1920, 1080),
            1.0,
            1.0,
            2.0 + f64::from(u8::from(frametime_graph)),
            StudioPad::default(),
            &info,
            &view,
            &perf,
            true,
            0,
            true,
        );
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
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        4.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(shell.perf_tab.notices.is_some());
    let pad_b = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::EAST,
        ..Default::default()
    };
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        4.1,
        pad_b,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
    let mut shell = ShellUi::new(false);
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open(
        ShellTab::Performance,
        slots,
        StudioSync::Full,
        false,
        (1280, 800),
        1.0,
        1.0,
        None,
        0,
        false,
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
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        1.0,
        pad_down,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        1.05,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        1.5,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
fn shift_from_os_self_heals_while_hook_shift_persists() {
    let _lock = input::TEST_LOCK.lock();
    let _ = input::take();
    let mut shell = ShellUi::new(false);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test".into(),
            player_count: 1,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    shell.open(
        ShellTab::Players,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((1500, 400)),
        0,
        true,
    );
    // Simulate Shift held when Shift+Tab opened the shell, whose OS release was missed.
    shell.input.shift_down = true;
    shell.input.shift_from_os = true;
    shell.mark_dirty();
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    if input::allow_global_key_poll() && !peerparty_display::desktop::key_down(0x10) {
        assert!(
            !shell.input.shift_down && !shell.input.shift_from_os,
            "OS-seeded shift_down must self-heal once OS Shift is up"
        );
    }
    // Shift pressed via hook while ShellUi is open (`shift_from_os == false`) must persist.
    shell.input.shift_down = true;
    shell.input.shift_from_os = false;
    shell.mark_dirty();
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.05,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell.input.shift_down,
        "hook-tracked shift_down must persist for Shift+Tab close"
    );
}

#[test]
fn wheel_scroll_stays_vertical_after_reopen_and_arms_fast_anim() {
    struct CleanupGuard(
        #[allow(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            #[cfg(unix)]
            input::capture(false);
            let _ = input::take();
        }
    }
    let _lock = CleanupGuard(input::TEST_LOCK.lock());
    let _ = input::take();
    let mut shell = ShellUi::new(false);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test".into(),
            player_count: 1,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    // Open (launch), close + evict (zoom into game), then reopen (Shift+Tab).
    shell.open_launching(
        slots.clone(),
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((1500, 400)),
        0,
        true,
    );
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    shell.close_now();
    if let Some(mut td) = shell.drain_eviction_delta() {
        td.clear();
    }
    shell.open(
        ShellTab::Players,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((1500, 400)),
        0,
        true,
    );
    // Even with Shift held (e.g. immediately after Shift+Tab), wheel must scroll vertically.
    shell.input.shift_down = true;
    shell.input.shift_from_os = false;
    #[cfg(windows)]
    input::push_local(input::Input::Wheel(-1.0));
    #[cfg(unix)]
    {
        input::capture(true);
        input::push_wheel(-1.0);
    }
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        2.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let wheel = shell.ctx.input(|i| {
        i.events.iter().find_map(|ev| match ev {
            egui::Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } => Some((*unit, *delta, *modifiers)),
            _ => None,
        })
    });
    assert_eq!(
        wheel,
        Some((
            egui::MouseWheelUnit::Point,
            vec2(0.0, -120.0),
            egui::Modifiers::NONE
        )),
        "vertical wheel after reopen must emit 120pt Point delta with no Shift modifier"
    );
    shell.cache.egui_fast_anim = true;
    assert!(
        shell.is_fast_animating(),
        "active egui smooth-scroll/tween must arm fast 8ms tick pacing"
    );
}

#[test]
fn shell_pad_mode_starts_active_on_steamos_and_ignores_synthetic_pointer_jitter() {
    struct CleanupGuard(
        #[allow(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            #[cfg(unix)]
            input::capture(false);
            let _ = input::take();
        }
    }
    let _lock = CleanupGuard(input::TEST_LOCK.lock());
    let _ = input::take();
    let mut shell = ShellUi::new(false);
    shell.on_steamos = true;
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    let info = StudioInfo {
        screen: (1280, 800),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test".into(),
            player_count: 1,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    // Even with show_pointer=true (e.g. SteamOS Desktop Mode), on_steamos starts in pad mode.
    shell.open(
        ShellTab::Layout,
        slots,
        StudioSync::Full,
        false,
        (1280, 800),
        1.0,
        1.0,
        None,
        0,
        true,
    );
    assert!(
        shell.input.last_nav_was_pad,
        "SteamOS should start ShellUi in controller hint mode"
    );
    assert!(
        !shell.pointer.visible,
        "SteamOS should hide software pointer until deliberate mouse move"
    );

    // Initial synthetic Input::Pos establishes baseline without clearing pad mode.
    #[cfg(windows)]
    input::push_local(input::Input::Pos { x: 640, y: 400 });
    #[cfg(unix)]
    {
        input::capture(true);
        input::push_pos(640, 400);
    }
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell.input.last_nav_was_pad,
        "initial Input::Pos must not exit pad mode"
    );

    // Sub-threshold Input::Move jitter stays in pad mode.
    #[cfg(windows)]
    input::push_local(input::Input::Move { dx: 2, dy: 1 });
    #[cfg(unix)]
    input::push_move(2, 1);
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        1.1,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell.input.last_nav_was_pad,
        "sub-threshold pointer jitter must not exit pad mode"
    );

    // Deliberate pointer travel exits pad mode and reveals the pointer.
    #[cfg(windows)]
    input::push_local(input::Input::Pos { x: 680, y: 400 });
    #[cfg(unix)]
    input::push_pos(680, 400);
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        1.2,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        !shell.input.last_nav_was_pad,
        "deliberate pointer move must exit pad mode"
    );
    assert!(
        shell.pointer.visible,
        "deliberate pointer move must reveal pointer"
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
    let (matched, extra) = super::players::partition_local_peers(&copy1, &players, &copies, 1);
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
    let mut shell = ShellUi::new(false);
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open(
        ShellTab::Players,
        slots,
        StudioSync::Full,
        false,
        (1280, 800),
        1.0,
        1.0,
        None,
        0,
        false,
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
        let (_, layer, _) = shell.tick(
            (1280, 800),
            1.0,
            1.0,
            t,
            StudioPad::default(),
            &info,
            &view,
            &perf,
            true,
            0,
            true,
        );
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
        let (_, layer, _) = shell.tick(
            (1280, 800),
            1.0,
            1.0,
            t,
            up,
            &info,
            &view,
            &perf,
            true,
            0,
            true,
        );
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        t += 0.05;
        let (_, layer, _) = shell.tick(
            (1280, 800),
            1.0,
            1.0,
            t,
            StudioPad::default(),
            &info,
            &view,
            &perf,
            true,
            0,
            true,
        );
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
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        up,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        down,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
    let mut shell = ShellUi::new(false);
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open_launching(
        slots,
        StudioSync::Full,
        false,
        (1280, 800),
        1.0,
        1.0,
        None,
        0,
        false,
    );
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
        let (_, layer, _) = shell.tick(
            (1280, 800),
            1.0,
            1.0,
            t,
            StudioPad::default(),
            &info,
            &view,
            &perf,
            true,
            0,
            true,
        );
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
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        right,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        left,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    t += 0.05;
    let (_, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
    let (actions, layer, _) = shell.tick(
        (1280, 800),
        1.0,
        1.0,
        t,
        south,
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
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
fn prepare_tick_gates_idle_view_construction_until_dirty() {
    let mut shell = ShellUi::new(false);
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open(
        ShellTab::Players,
        slots,
        StudioSync::Full,
        false,
        (1280, 800),
        1.0,
        1.0,
        None,
        0,
        false,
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
            game_name: "Gate Test".into(),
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
    let perf = PerfSnapshot::default();
    let pad = StudioPad::default();

    // First frame must prepare and render, then settle once zoom/egui animations finish.
    let mut t = 1.0;
    let mut rendered = false;
    for _ in 0..8 {
        if let Some(prep) = shell.prepare_tick((1280, 800), 1.0, 1.0, pad, 1, 1, true) {
            let (_, layer, _) = shell.finish_tick(prep, t, &info, &view, &perf, true, 0);
            if let Some((_, mut td)) = layer {
                td.clear();
                rendered = true;
            }
            t += 0.2;
        }
    }
    assert!(rendered, "initial shell frame should render");
    // Ensure settled state (clear any remaining egui tween flag).
    shell.cache.dirty = false;
    shell.cache.egui_fast_anim = false;
    shell.stage_t = 1.0;

    // Idle tick with unchanged (view_gen=1, perf_gen=1) must return None so host skips cloning.
    assert!(
        shell
            .prepare_tick((1280, 800), 1.0, 1.0, pad, 1, 1, true)
            .is_none(),
        "idle tick with unchanged generations must skip view construction"
    );

    // Bumping view_gen wakes prepare_tick immediately.
    let prep = shell
        .prepare_tick((1280, 800), 1.0, 1.0, pad, 2, 1, true)
        .expect("view_gen bump must wake prepare_tick");
    let (_, layer, _) = shell.finish_tick(prep, t, &info, &view, &perf, true, 0);
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    // Identical data short-circuits redraw and records view_gen=2, so next idle tick is None again.
    assert!(
        shell
            .prepare_tick((1280, 800), 1.0, 1.0, pad, 2, 1, true)
            .is_none(),
        "subsequent idle tick at view_gen=2 must skip view construction"
    );

    // Bumping perf_gen wakes prepare_tick.
    let prep = shell
        .prepare_tick((1280, 800), 1.0, 1.0, pad, 2, 2, true)
        .expect("perf_gen bump must wake prepare_tick");
    let (_, layer, _) = shell.finish_tick(prep, t + 0.1, &info, &view, &perf, true, 0);
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell
            .prepare_tick((1280, 800), 1.0, 1.0, pad, 2, 2, true)
            .is_none()
    );

    // Changing pad buttons wakes prepare_tick even with unchanged generations.
    let pad_down = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::DOWN,
        ..Default::default()
    };
    assert!(
        shell
            .prepare_tick((1280, 800), 1.0, 1.0, pad_down, 2, 2, true)
            .is_some(),
        "pad button change must wake prepare_tick"
    );

    // Switching tab wakes prepare_tick even with unchanged generations.
    shell.tab = ShellTab::Performance;
    assert!(
        shell
            .prepare_tick((1280, 800), 1.0, 1.0, pad, 2, 2, true)
            .is_some(),
        "tab switch must wake prepare_tick"
    );
}

#[test]
fn idle_and_session_mode_transitions_and_tab_clamping() {
    fn assert_send<T: Send>() {}
    assert_send::<crate::IdleShellUi>();

    let mut shell = ShellUi::new_idle();
    assert_eq!(shell.mode(), ShellMode::Idle);
    assert_eq!(shell.tab, ShellTab::Library);
    assert!(shell.active);
    assert_eq!(ShellTab::tabs_for(ShellMode::Idle), &ShellTab::IDLE);
    assert_eq!(ShellTab::tabs_for(ShellMode::Session), &ShellTab::ALL);

    // Session-only tabs are rejected while in Idle mode.
    for tab in [ShellTab::Layout, ShellTab::Inputs, ShellTab::Performance] {
        assert!(tab.is_session_only());
        shell.switch_tab(tab, false);
        assert_eq!(
            shell.tab,
            ShellTab::Library,
            "Idle mode must ignore session-only tab {tab:?}"
        );
    }

    // Idle cycling wraps strictly across Library -> Players -> Settings -> Library.
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Players);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Settings);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Library);
    assert!(shell.cycle_tab(-1, false));
    assert_eq!(shell.tab, ShellTab::Settings);

    // Opening a session switches to Session mode and unlocks all 6 tabs.
    shell.open(
        ShellTab::Layout,
        vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)],
        StudioSync::default(),
        false,
        (1280, 800),
        1.0,
        1.0,
        None,
        0,
        true,
    );
    assert_eq!(shell.mode(), ShellMode::Session);
    assert_eq!(shell.tab, ShellTab::Layout);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Inputs);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Performance);

    // Exiting session returns to Idle mode and clamps session-only tab back to Library.
    shell.exit_session();
    assert_eq!(shell.mode(), ShellMode::Idle);
    assert_eq!(shell.tab, ShellTab::Library);
    assert!(shell.active);

    // Exiting session from a shared tab (Settings) preserves it.
    shell.open(
        ShellTab::Settings,
        vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)],
        StudioSync::default(),
        false,
        (1280, 800),
        1.0,
        1.0,
        None,
        0,
        true,
    );
    shell.exit_session();
    assert_eq!(shell.mode(), ShellMode::Idle);
    assert_eq!(shell.tab, ShellTab::Settings);
}

#[test]
fn idle_tab_transition_direction_and_animation_toggle() {
    let ctx = egui::Context::default();
    let mut shell = ShellUi::new_idle();
    shell.switch_tab(ShellTab::Settings, false);
    assert_eq!(shell.tab, ShellTab::Settings);

    // With animations enabled, transition starts eased < 1.0 with positive slide direction.
    let (ease, slide) = shell.tab_transition(&ctx, true);
    assert!((0.0..=1.0).contains(&ease));
    assert!(slide >= 0.0, "forward tab switch should slide from right");

    // Backward switch flips slide direction negative.
    shell.switch_tab(ShellTab::Library, false);
    let (_ease_b, slide_b) = shell.tab_transition(&ctx, true);
    assert!(slide_b <= 0.0, "backward tab switch should slide from left");

    // Disabling animations immediately settles to (1.0, 0.0).
    let (ease_off, slide_off) = shell.tab_transition(&ctx, false);
    assert_eq!(ease_off, 1.0);
    assert_eq!(slide_off, 0.0);
}

#[test]
fn idle_raw_events_filter_pointer_jitter_and_exit_pad_mode_on_deliberate_move() {
    let mut shell = ShellUi::new_idle();
    let mut pad_mode = true;

    // First pointer move establishes the anchor and keeps pad_mode active.
    let raw_anchor = egui::RawInput {
        focused: true,
        events: vec![egui::Event::PointerMoved(pos2(100.0, 100.0))],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_anchor, &mut pad_mode);
    assert!(pad_mode, "initial pointer anchor must not exit pad_mode");

    // Sub-threshold jitter stays in pad_mode.
    let raw_jitter = egui::RawInput {
        focused: true,
        events: vec![egui::Event::PointerMoved(pos2(104.0, 102.0))],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_jitter, &mut pad_mode);
    assert!(pad_mode, "sub-threshold pointer jitter must keep pad_mode");

    // Deliberate travel past POINTER_EXIT_PAD_DIST exits pad_mode.
    let raw_move = egui::RawInput {
        focused: true,
        events: vec![egui::Event::PointerMoved(pos2(
            100.0 + peerparty_ui_kit::shared::POINTER_EXIT_PAD_DIST + 4.0,
            100.0,
        ))],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_move, &mut pad_mode);
    assert!(!pad_mode, "deliberate pointer move must exit pad_mode");

    // Unfocused pointer move while in pad_mode is ignored and resets the anchor.
    pad_mode = true;
    let raw_unfocused = egui::RawInput {
        focused: false,
        events: vec![egui::Event::PointerMoved(pos2(500.0, 500.0))],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_unfocused, &mut pad_mode);
    assert!(pad_mode, "unfocused pointer move must not exit pad_mode");

    // Arrow key navigation exits pad_mode into keyboard nav_mode.
    let raw_key = egui::RawInput {
        focused: true,
        events: vec![egui::Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_key, &mut pad_mode);
    assert!(!pad_mode, "keyboard arrow must switch off pad_mode");
}

#[test]
fn idle_shortcuts_route_tabs_search_rescan_and_respect_modals() {
    let ctx = egui::Context::default();
    let mut shell = ShellUi::new_idle();

    let key_raw = |key: egui::Key, modifiers: egui::Modifiers| egui::RawInput {
        focused: true,
        events: vec![egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        }],
        ..Default::default()
    };

    // Ctrl+Tab cycles Library -> Players.
    let mut got = IdleShortcutResult::default();
    ctx.run_ui(key_raw(egui::Key::Tab, egui::Modifiers::COMMAND), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert_eq!(got.switched_tab, Some((ShellTab::Players, true)));

    // Ctrl+3 jumps directly to Settings.
    ctx.run_ui(key_raw(egui::Key::Num3, egui::Modifiers::COMMAND), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert_eq!(got.switched_tab, Some((ShellTab::Settings, true)));

    // Ctrl+F switches to Library and focuses search.
    shell.switch_tab(ShellTab::Settings, false);
    ctx.run_ui(key_raw(egui::Key::F, egui::Modifiers::COMMAND), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert_eq!(got.switched_tab, Some((ShellTab::Library, false)));
    assert!(got.focus_search);

    // F5 on Library triggers rescan when not already scanning.
    shell.switch_tab(ShellTab::Library, false);
    ctx.run_ui(key_raw(egui::Key::F5, egui::Modifiers::NONE), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert!(got.rescan);

    // Slash focuses search only when not typing and no modal is open.
    ctx.run_ui(key_raw(egui::Key::Slash, egui::Modifiers::NONE), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, true, true);
    })
    .textures_delta
    .clear();
    assert!(!got.focus_search, "slash while typing must not steal focus");
    ctx.run_ui(key_raw(egui::Key::Slash, egui::Modifiers::NONE), |_| {
        got = shell.handle_idle_shortcuts(&ctx, true, false, false, true);
    })
    .textures_delta
    .clear();
    assert!(
        !got.focus_search,
        "slash with modal open must not steal focus"
    );
    ctx.run_ui(key_raw(egui::Key::Slash, egui::Modifiers::NONE), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert!(got.focus_search);
}

#[test]
fn unified_snack_and_error_toast_lifecycle() {
    let ctx = egui::Context::default();
    let mut shell = ShellUi::new_idle();
    assert!(!shell.has_toast());
    assert!(!shell.has_error_toast());

    // Ok snack is transient and non-dismissible.
    shell.show_snack("Saved!", SnackTone::Ok);
    assert!(shell.has_toast());
    assert!(!shell.has_error_toast());

    // Error snack is persistent and dismissible.
    shell.show_snack("Firewall rule failed", SnackTone::Error);
    assert!(shell.has_toast());
    assert!(shell.has_error_toast());

    // Esc in Session mode dismisses a persistent error toast before closing the shell.
    let mut esc_handled = false;
    let mut events = Vec::new();
    let mut close_reason = None;
    shell.handle_esc_dismiss(
        &mut esc_handled,
        false,
        false,
        false,
        false,
        &mut events,
        &mut close_reason,
    );
    assert!(
        !shell.has_toast(),
        "Esc should dismiss persistent error toast first"
    );
    assert!(
        close_reason.is_none(),
        "dismissing error toast must not close the shell"
    );

    // Second Esc with no error toast requests shell close.
    esc_handled = false;
    shell.handle_esc_dismiss(
        &mut esc_handled,
        false,
        false,
        false,
        false,
        &mut events,
        &mut close_reason,
    );
    assert_eq!(close_reason, Some("Esc"));

    // draw_snack_pill paints active toast and returns None once expired.
    let area = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let mut painted = None;
    ctx.run_ui(egui::RawInput::default(), |_| {
        painted = ShellUi::draw_snack_pill(
            &ctx,
            area,
            "Controller connected",
            SnackTone::PadConnected,
            Instant::now(),
            Some(Duration::from_secs(4)),
        );
    })
    .textures_delta
    .clear();
    let (rect, dismissed) = painted.expect("fresh snack should paint");
    assert!(rect.width() > 40.0 && rect.height() > 20.0);
    assert!(!dismissed);

    let expired_at = Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or_else(Instant::now);
    ctx.run_ui(egui::RawInput::default(), |_| {
        painted = ShellUi::draw_snack_pill(
            &ctx,
            area,
            "Expired",
            SnackTone::Ok,
            expired_at,
            Some(Duration::from_secs(5)),
        );
    })
    .textures_delta
    .clear();
    assert!(painted.is_none(), "expired snack should not paint");
}

#[test]
fn idle_top_and_bottom_bars_render_cleanly_in_desktop_and_pad_modes() {
    let ctx = egui::Context::default();
    let mut shell = ShellUi::new_idle();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(1280.0, 720.0),
        )),
        ..Default::default()
    };

    let mut bar_id_count = 0usize;
    let mut desktop_hints = 0usize;
    let mut pad_hints = 0usize;
    ctx.run_ui(raw.clone(), |ui| {
        let top_out = shell.draw_idle_top_bar(
            ui,
            &IdleTopBarState {
                library_count: 12,
                pad_mode: false,
                pad_style: peerparty_input::pad::Style::Xbox,
                pad_count: 2,
                pad_tooltip: "Pad 1\nPad 2".into(),
                room_summary: "Room ABCD".into(),
                room_dot: Some(peerparty_ui_kit::theme::GOOD),
                version_tag: "v1.0.0".into(),
                custom_chrome: true,
                maximized: false,
                embedded_live_session: false,
                running_sessions: 0,
                confirm_close: false,
                focus_close_cancel: false,
                close_hold_progress: 0.0,
                pending_launch: None,
            },
        );
        bar_id_count = top_out.bar_ids.len();
        desktop_hints = shell.draw_idle_bottom_bar(
            ui,
            &IdleBottomBarState {
                pad_mode: false,
                pad_style: peerparty_input::pad::Style::Xbox,
                visible_count: 12,
                scanning: false,
                version_tag: "v1.0.0".into(),
                has_selected_game: true,
                search_non_empty: false,
                in_grid: true,
                typing: false,
                can_open_osk: false,
                on_danger_confirm: false,
                can_start_play: false,
                show_page_hint: true,
                welcome_open: false,
                input_stage_open: false,
                update_modal_open: false,
                update_restarting: false,
            },
        );
        pad_hints = shell.draw_idle_bottom_bar(
            ui,
            &IdleBottomBarState {
                pad_mode: true,
                pad_style: peerparty_input::pad::Style::PlayStation,
                visible_count: 12,
                scanning: false,
                version_tag: "v1.0.0".into(),
                has_selected_game: true,
                search_non_empty: true,
                in_grid: true,
                typing: false,
                can_open_osk: false,
                on_danger_confirm: false,
                can_start_play: false,
                show_page_hint: true,
                welcome_open: false,
                input_stage_open: false,
                update_modal_open: false,
                update_restarting: false,
            },
        );
    })
    .textures_delta
    .clear();
    assert!(
        bar_id_count >= 3,
        "idle top bar should register at least the 3 global tabs"
    );
    assert!(desktop_hints >= 2, "desktop bottom bar should render hints");
    assert!(pad_hints >= 4, "gamepad bottom bar should render hints");
}

#[test]
fn embedded_desktop_slot_and_command_routes_through_shell() {
    use std::sync::Arc;
    let mut shell = super::ShellUi::new(true);
    let desktop = crate::desktop::DesktopState::new_embedded(
        egui::Context::default(),
        Arc::new(crate::backend::NoopAppBackend),
    );
    shell.set_desktop_slot(crate::desktop::DesktopSlot::Owned(Box::new(desktop)));
    shell.tab = ShellTab::Library;
    assert!(!shell.input_stage_open());

    shell.forget_cached_images();
    shell.arm_panel_focus();
    shell.input.last_nav_was_pad = true;
    shell.input.pad_scroll_y = 240.0;
    shell.close_now();
    let pad_mode = shell.with_desktop_ref(|d| d.nav.pad_mode).unwrap_or(false);
    let pad_scroll = shell
        .with_desktop_ref(|d| d.nav.pad_scroll_y)
        .unwrap_or(-1.0);
    let focus_first = shell
        .with_desktop_ref(|d| d.nav.focus_first)
        .unwrap_or(false);
    assert!(
        pad_mode,
        "close_now must preserve controller pad_mode for the desktop state"
    );
    assert_eq!(pad_scroll, 0.0, "close_now must clear pad scroll velocity");
    assert!(focus_first, "arm_panel_focus must set nav.focus_first");
    shell.detach_desktop();
    assert!(shell.with_desktop_ref(|_| ()).is_none());
}

#[test]
fn idle_osk_helpers_honor_explicit_steamos_flag() {
    assert!(crate::IdleShellUi::can_open_osk_for(true, true));
    assert!(!crate::IdleShellUi::can_open_osk_for(false, true));
    let mut shell = crate::IdleShellUi::new_desktop();
    shell.on_steamos = true;
    assert!(
        !shell.trigger_osk_for(true, false),
        "explicit on_steamos=false must override shell.on_steamos when not in Gamescope"
    );
    assert!(!shell.osk_triggered());
}

#[test]
fn losing_accept_input_releases_pointer_and_cancels_active_drag() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        f32::NAN,
        f32::INFINITY,
        Some((1500, 300)),
        0,
        true,
    );
    assert!(shell.ppp.is_finite() && shell.ppp >= 0.75);
    shell.stage_t = 1.0;
    let perf = PerfSnapshot::default();
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let p2_center = shell.inputs_tab.pane_rects[1].1.center();
    shell.pointer.cursor = p2_center;
    shell.pointer.down = true;
    shell.inputs_tab.input_drag = Some(InputDrag {
        device: StageDevice::Keyboard {
            key: 0x1111,
            label: "Mechanical Keyboard".into(),
        },
        from_pane: None,
        origin: pos2(1500.0, 300.0),
        start_pos: pos2(1500.0, 300.0),
        ghost_pos: p2_center,
        phase: DragPhase::Active {
            picked_at: Instant::now(),
        },
    });

    // System overlay takes input focus (`accept_input = false`): pointer.down must reset
    // and active input_drag must cancel without accidentally assigning to P2.
    let (actions, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.1,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        false,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        !shell.pointer.down,
        "pointer.down must reset when accept_input drops"
    );
    assert!(
        shell.inputs_tab.input_drag.is_none(),
        "active input drag must cancel when accept_input drops"
    );
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, ShellAction::AssignInputDevice { .. })),
        "cancelling drag on focus loss must not drop-assign onto the hovered pane"
    );
}

#[test]
fn losing_accept_input_releases_primary_and_secondary_without_clicking() {
    struct CleanupGuard(
        #[allow(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            #[cfg(unix)]
            input::capture(false);
            let _ = input::take();
        }
    }
    let _guard = CleanupGuard(input::TEST_LOCK.lock());
    let _ = input::take();

    let push_btn = |left: bool, down: bool| {
        #[cfg(windows)]
        input::push_local(input::Input::Button { left, down });
        #[cfg(unix)]
        {
            input::capture(true);
            input::push_button(left, down);
        }
    };

    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        Some((400, 300)),
        0,
        true,
    );
    shell.stage_t = 1.0;
    let perf = PerfSnapshot::default();
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.0,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }

    // Press both primary and secondary mouse buttons while input is accepted.
    push_btn(true, true);
    push_btn(false, true);
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.05,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        true,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(shell.pointer.down);
    assert!(
        shell
            .ctx
            .input(|i| i.pointer.button_down(egui::PointerButton::Primary))
    );
    assert!(
        shell
            .ctx
            .input(|i| i.pointer.button_down(egui::PointerButton::Secondary))
    );

    // Dropping accept_input must release both buttons without generating a click.
    let (_, layer, _) = shell.tick(
        (1920, 1080),
        1.0,
        1.0,
        1.1,
        StudioPad::default(),
        &info,
        &view,
        &perf,
        true,
        0,
        false,
    );
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(!shell.pointer.down);
    assert!(
        !shell.ctx.input(|i| i.pointer.any_down()),
        "all egui pointer buttons must be released when accept_input drops"
    );
    assert!(
        !shell.ctx.input(|i| i.pointer.any_click()),
        "focus-loss release must not trigger an egui click on the widget under the cursor"
    );
    assert!(
        shell.ctx.input(|i| i.pointer.latest_pos()).is_none(),
        "focus-loss release must clear pointer hover via PointerGone"
    );
}
