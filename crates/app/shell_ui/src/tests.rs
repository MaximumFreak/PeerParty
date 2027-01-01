mod inputs;
mod layout;
mod perf;
mod session;

use super::chrome::draw_gpu_cursor;
use super::*;
use eframe::egui::{self, Pos2, Rect, pos2, vec2};
#[cfg(unix)]
use peerparty_display::unix::input;
#[cfg(windows)]
use peerparty_input::input;
use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_input::pad::{DeviceInfo, Style};
use peerparty_layout::{StudioInfo, StudioPad, StudioSync};
use peerparty_perf::PerfSnapshot;
use peerparty_protocol::session::PaneSlot;
use peerparty_rt::launch_types::InstanceInputs;
use peerparty_ui_kit::shell_chrome::TOP_BAR_H;
type ShellUi = super::ShellUi;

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
    let mut shell = ShellUi::new();
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open(
        ShellTab::Performance,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((600, 400)),
            initial_pad: 0,
            show_pointer: true,
        },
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
        let (_, layer, stage_px) = shell.tick(ShellTickArgs {
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: 1.0,
            pad: StudioPad::default(),
            studio_info: &info,
            view: &view,
            perf: &perf,
            gpu_mode: true,
            hwnd: 0,
            accept_input: true,
        });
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
    let mut shell = ShellUi::new();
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
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((900, 400)),
            initial_pad: 0,
            show_pointer: true,
        },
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
    game.voice.in_use = true;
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
    let (_, layer, stage_px) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.0,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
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
    let mut shell = ShellUi::new();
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
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((900, 400)),
            initial_pad: 0,
            show_pointer: true,
        },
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
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.0,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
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
    let mut shell = ShellUi::new();
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open_launching(ShellOpenArgs {
        slots,
        sync: StudioSync::Full,
        animations: true,
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        cursor_rel_px: Some((600, 400)),
        initial_pad: 0,
        show_pointer: true,
    });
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
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.0,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    assert!(!shell.is_auto_zoom_pending());
    if let Some((_, mut td)) = layer {
        td.clear();
    }
}

#[test]
fn unfocused_shell_ignores_input_and_syncs_cursor_on_return() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open_launching(ShellOpenArgs {
        slots,
        sync: StudioSync::Full,
        animations: false,
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        cursor_rel_px: Some((200, 150)),
        initial_pad: 0,
        show_pointer: true,
    });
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
    let (acts, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.0,
        pad: b_pad,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: false,
    });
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

pub(super) fn sample_inputs_view() -> (Vec<PaneSlot>, StudioInfo, ShellSessionView) {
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
