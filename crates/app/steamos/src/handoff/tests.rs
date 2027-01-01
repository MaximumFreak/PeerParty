use std::fs;
use std::path::{Path, PathBuf};

use super::*;

#[test]
fn ticket_roundtrip_ttl_and_atomic_consume() {
    let dir = std::env::temp_dir().join(format!("peerparty-handoff-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let t_path = dir.join(TICKET_FILENAME);
    let a_path = dir.join(AUTOSTART_FILENAME);

    let connectors = vec![
        ConnectorTarget {
            name: "HDMI-A-1".into(),
            width: 3840,
            height: 2160,
        },
        ConnectorTarget {
            name: "eDP-1".into(),
            width: 1280,
            height: 800,
        },
    ];
    let ticket = HandoffTicket::new(
        "Co-op Test".into(),
        vec![
            "--split-screen".into(),
            "--layout".into(),
            "monitors".into(),
            "/games/test.exe".into(),
        ],
        connectors.clone(),
        1_700_000_000,
    );
    assert!(ticket.is_valid_at(1_700_000_010));
    assert!(ticket.is_valid_at(1_700_000_180));
    assert!(
        !ticket.is_valid_at(1_700_000_181),
        "expired ticket must be rejected"
    );
    assert!(
        !ticket.is_valid_at(1_699_999_900),
        "far-future ticket must be rejected"
    );

    write_handoff_files(
        &ticket,
        &t_path,
        &a_path,
        Path::new("/home/deck/.local/share/peerparty/peerparty"),
    )
    .unwrap();
    assert!(t_path.is_file());
    assert!(a_path.is_file());
    let desktop = fs::read_to_string(&a_path).unwrap();
    assert!(desktop.contains("Exec=/home/deck/.local/share/peerparty/peerparty --resume-handoff"));
    assert!(desktop.contains("NoDisplay=true"));

    let consumed = consume_handoff_files(&t_path, &a_path, 1_700_000_020);
    assert_eq!(consumed, Some(ticket));
    assert!(!t_path.exists(), "ticket must be deleted on consume");
    assert!(!a_path.exists(), "autostart must be deleted on consume");
    assert_eq!(consume_handoff_files(&t_path, &a_path, 1_700_000_021), None);

    // Stale ticket still cleans up both files and returns None.
    let stale = HandoffTicket::new("Old".into(), vec!["/a.exe".into()], connectors, 1_000);
    write_handoff_files(
        &stale,
        &t_path,
        &a_path,
        Path::new("/opt/My Apps/peerparty"),
    )
    .unwrap();
    let quoted = fs::read_to_string(&a_path).unwrap();
    assert!(quoted.contains("Exec=\"/opt/My Apps/peerparty\" --resume-handoff"));
    assert_eq!(consume_handoff_files(&t_path, &a_path, 2_000), None);
    assert!(!t_path.exists());
    assert!(!a_path.exists());

    // Failing to write autostart_path (here a directory) must remove the ticket file.
    let bad_autostart = dir.join("autostart-is-dir");
    fs::create_dir_all(&bad_autostart).unwrap();
    let orphan = HandoffTicket::new(
        "Orphan".into(),
        vec!["/a.exe".into()],
        Vec::new(),
        1_700_000_000,
    );
    assert!(
        write_handoff_files(
            &orphan,
            &t_path,
            &bad_autostart,
            Path::new("/bin/peerparty")
        )
        .is_err()
    );
    assert!(
        !t_path.exists(),
        "ticket must be cleaned up if autostart write fails"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn kscreen_doctor_args_and_handoff_predicates() {
    let targets = vec![
        ConnectorTarget {
            name: "HDMI-A-1".into(),
            width: 3840,
            height: 2160,
        },
        ConnectorTarget {
            name: "eDP-1".into(),
            width: 1280,
            height: 800,
        },
        ConnectorTarget {
            name: "bad;rm -rf".into(),
            width: 1920,
            height: 1080,
        },
    ];
    let args = build_kscreen_doctor_args_with_modes(&targets, &[]);
    assert_eq!(
        args,
        vec![
            "output.HDMI-A-1.enable",
            "output.HDMI-A-1.position.0,0",
            "output.HDMI-A-1.primary",
            "output.eDP-1.enable",
            "output.eDP-1.position.3840,0",
        ]
    );

    assert!(layout_targets_multiple_monitors("monitors", "", 0, 2, 2));
    assert!(layout_targets_multiple_monitors("horizontal", "", 2, 2, 2));
    assert!(!layout_targets_multiple_monitors("horizontal", "", 0, 2, 2));
    let custom_multi = peerparty_protocol::session::LayoutPreset::format_slots(
        &peerparty_rt::launch_types::SplitScreen::layout_named("monitors")
            .unwrap()
            .to_slots_for(2, 2),
    );
    let custom_single = peerparty_protocol::session::LayoutPreset::format_slots(
        &peerparty_protocol::session::LayoutPreset::Horizontal.to_slots_for(2, 1),
    );
    assert!(layout_targets_multiple_monitors(
        "custom",
        &custom_multi,
        0,
        2,
        2
    ));
    assert!(!layout_targets_multiple_monitors(
        "custom",
        &custom_single,
        0,
        2,
        2
    ));

    assert!(needs_gamescope_handoff(true, true, 2, true, 2));
    assert!(!needs_gamescope_handoff(false, true, 2, true, 2));
    assert!(!needs_gamescope_handoff(true, false, 2, true, 2));
    assert!(!needs_gamescope_handoff(true, true, 2, false, 2));
    assert!(!needs_gamescope_handoff(true, true, 2, true, 1));

    // Companion Screen stays inside Gaming Mode (no Plasma handoff) on a docked Steam Deck
    // (`drm_n = 2`: Deck=0, TV=1, Companion=2) for 2-player "monitors" or custom layouts
    // that only target Deck (0) and Companion (2), while still handing off to Plasma for:
    // - 3-4 player "monitors" (needs Deck + TV + Companion)
    // - explicit physical anchor `split_monitor >= 2`
    // - custom layouts targeting any secondary physical display (`1..drm_n`).
    assert!(!companion_suppresses_handoff(
        false, "monitors", "", 0, 2, 2
    ));
    assert!(companion_suppresses_handoff(true, "monitors", "", 0, 2, 2));
    assert!(!companion_suppresses_handoff(true, "monitors", "", 0, 3, 2));
    assert!(!companion_suppresses_handoff(true, "monitors", "", 0, 4, 2));
    assert!(companion_suppresses_handoff(
        true,
        "horizontal",
        "",
        0,
        2,
        2
    ));
    assert!(!companion_suppresses_handoff(true, "monitors", "", 2, 2, 2));

    // Docked (`drm_n = 2`): custom P1=Deck(0), P2=TV(1) -> targets secondary physical TV -> handoff!
    assert!(!companion_suppresses_handoff(
        true,
        "custom",
        &custom_multi,
        0,
        2,
        2
    ));
    // Docked (`drm_n = 2`): custom P1=Deck(0), P2=Companion(2) -> no secondary physical display -> stay in Gaming Mode!
    let slot_on = |monitor: u8| peerparty_protocol::session::PaneSlot {
        monitor,
        ..peerparty_protocol::session::PaneSlot::new(peerparty_protocol::session::NormRect::FULL)
    };
    let custom_deck_and_companion =
        peerparty_protocol::session::LayoutPreset::format_slots(&[slot_on(0), slot_on(2)]);
    assert!(
        peerparty_protocol::session::LayoutPreset::parse_slots(&custom_deck_and_companion)
            .is_some()
    );
    assert!(companion_suppresses_handoff(
        true,
        "custom",
        &custom_deck_and_companion,
        0,
        2,
        2
    ));
    // Docked (`drm_n = 2`): custom 3-display P1=Deck(0), P2=TV(1), P3=Companion(2) -> handoff!
    let custom_three_mon = peerparty_protocol::session::LayoutPreset::format_slots(
        &peerparty_rt::launch_types::SplitScreen::layout_named("monitors")
            .unwrap()
            .to_slots_for(3, 3),
    );
    assert!(!companion_suppresses_handoff(
        true,
        "custom",
        &custom_three_mon,
        0,
        3,
        2
    ));
    // 3 physical displays (`drm_n = 3`, Companion=3): P1=Deck(0), P2=Companion(3) stays in Gaming Mode,
    // while P1=Deck(0), P2=physical M3(2) hands off to Plasma.
    let custom_deck_and_mon3 =
        peerparty_protocol::session::LayoutPreset::format_slots(&[slot_on(0), slot_on(3)]);
    assert!(companion_suppresses_handoff(
        true,
        "custom",
        &custom_deck_and_mon3,
        0,
        2,
        3
    ));
    assert!(!companion_suppresses_handoff(
        true,
        "custom",
        &custom_deck_and_companion,
        0,
        2,
        3
    ));

    // Session switcher prefers steamosctl (Wayland Desktop Mode on SteamOS 3.8+/3.9+)
    // and falls back to steamos-session-select.
    assert_eq!(
        session_switch_commands(true, true, true),
        vec![
            ("steamosctl", "switch-to-desktop-mode"),
            ("steamos-session-select", "plasma")
        ]
    );
    assert_eq!(
        session_switch_commands(true, true, false),
        vec![
            ("steamosctl", "switch-to-game-mode"),
            ("steamos-session-select", "gamescope")
        ]
    );
    assert_eq!(
        session_switch_commands(false, true, true),
        vec![("steamos-session-select", "plasma")]
    );
    assert_eq!(
        session_switch_commands(true, false, false),
        vec![("steamosctl", "switch-to-game-mode")]
    );
    assert!(session_switch_commands(false, false, true).is_empty());

    // AppImage path takes precedence over ephemeral mount current_exe.
    assert_eq!(
        handoff_exec_path(
            Some(Path::new("/home/deck/Applications/PeerParty.AppImage")),
            Some(Path::new("/tmp/.mount_PeerPa1234/usr/bin/peerparty")),
        ),
        Some(PathBuf::from("/home/deck/Applications/PeerParty.AppImage"))
    );
    assert_eq!(
        handoff_exec_path(
            Some(Path::new("relative.AppImage")),
            Some(Path::new("/usr/bin/peerparty"))
        ),
        Some(PathBuf::from("/usr/bin/peerparty"))
    );
    assert_eq!(
        handoff_exec_path(
            None,
            Some(Path::new("/home/deck/.local/share/peerparty/peerparty"))
        ),
        Some(PathBuf::from("/home/deck/.local/share/peerparty/peerparty"))
    );
    assert_eq!(
        handoff_exec_path(
            Some(Path::new("/tmp/bad\nExec=evil")),
            Some(Path::new("/usr/bin/peerparty"))
        ),
        Some(PathBuf::from("/usr/bin/peerparty"))
    );
}

#[test]
fn appliance_runtime_dropins_service_and_cleanup_roundtrip() {
    let dir = std::env::temp_dir().join(format!("peerparty-appliance-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let exe = Path::new("/opt/My Apps/peerparty 100%");
    let exec_line = systemd_exec_start(exe);
    assert_eq!(
        exec_line,
        "\"/opt/My Apps/peerparty 100%%\" --resume-handoff"
    );

    let desktop = autostart_desktop_content(Path::new("/usr/bin/peerparty"));
    assert!(desktop.contains("X-KDE-autostart-phase=0"));

    let created = install_appliance_runtime(
        &dir,
        Path::new("/usr/bin/peerparty"),
        &["app-steam@autostart.service"],
    )
    .unwrap();
    assert!(
        created.len() >= 7,
        "sentinel + 4 drop-ins + service + 2 target wants: {created:?}"
    );
    assert!(dir.join(APPLIANCE_SENTINEL_FILENAME).is_file());
    let dropin = fs::read_to_string(
        dir.join("systemd/user/plasma-plasmashell.service.d")
            .join(APPLIANCE_DROPIN_NAME),
    )
    .unwrap();
    assert!(dropin.contains("ConditionPathExists=!%t/peerparty-handoff.active"));
    assert!(
        dir.join("systemd/user/app-steam@autostart.service.d")
            .join(APPLIANCE_DROPIN_NAME)
            .is_file()
    );
    let svc = fs::read_to_string(dir.join("systemd/user").join(APPLIANCE_SERVICE_NAME)).unwrap();
    assert!(svc.contains("After=plasma-kwin_wayland.service"));
    assert!(
        svc.contains("Type=simple"),
        "service must not block plasma targets with Type=oneshot"
    );
    assert!(
        svc.contains("KillMode=none"),
        "service must survive cleanup without self-termination"
    );
    assert!(!svc.contains("PartOf=graphical-session.target"));
    assert!(svc.contains("ExecStart=/usr/bin/peerparty --resume-handoff"));
    assert!(svc.contains("ExecStopPost=-/bin/rm -f %t/peerparty-handoff.active"));

    #[cfg(unix)]
    {
        let legacy_mask = dir.join("systemd/user/plasma-kscreen-osd.service");
        std::os::unix::fs::symlink("/dev/null", &legacy_mask).unwrap();
        assert!(remove_legacy_kscreen_osd_mask(&dir));
        assert!(!legacy_mask.exists());
        // Non-/dev/null symlink is left untouched.
        std::os::unix::fs::symlink("/tmp/other", &legacy_mask).unwrap();
        assert!(!remove_legacy_kscreen_osd_mask(&dir));
        let _ = fs::remove_file(&legacy_mask);
    }

    remove_appliance_service(&dir);
    assert!(
        !dir.join("systemd/user")
            .join(APPLIANCE_SERVICE_NAME)
            .exists()
    );
    assert!(
        dir.join(APPLIANCE_SENTINEL_FILENAME).exists(),
        "sentinel stays until full cleanup"
    );

    fs::write(dir.join(CURTAIN_DISMISS_FILENAME), b"ready\n").unwrap();
    cleanup_appliance_runtime(&dir, &["app-steam@autostart.service"]);
    assert!(!dir.join(APPLIANCE_SENTINEL_FILENAME).exists());
    assert!(!dir.join(CURTAIN_DISMISS_FILENAME).exists());
    assert!(
        !dir.join("systemd/user/plasma-plasmashell.service.d")
            .exists()
    );
    assert!(
        !dir.join("systemd/user/app-steam@autostart.service.d")
            .exists()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn classifies_steam_vs_standalone_and_roundtrips_handoff_exec() {
    assert!(game_requires_steam_client(true, false, false, &[]));
    assert!(game_requires_steam_client(false, true, false, &[]));
    assert!(game_requires_steam_client(false, false, true, &[]));
    assert!(game_requires_steam_client(
        false,
        false,
        false,
        &["--set".into(), "steam=official".into()]
    ));
    assert!(game_requires_steam_client(
        false,
        false,
        false,
        &["--set".into(), "network=official".into()]
    ));
    assert!(!game_requires_steam_client(
        false,
        false,
        false,
        &["--split-screen".into(), "/games/local.exe".into()]
    ));
    assert!(APPLIANCE_SUPPRESSED_UNITS.contains(&STEAM_AUTOSTART_UNIT));

    // Older tickets without `requires_steam_client` deserialize safely to `true`.
    let legacy = r#"{"version":1,"created_unix":100,"ttl_secs":180,"game_name":"Test","args":["/g.exe"],"connectors":[{"name":"DP-1","width":1920,"height":1080},{"name":"eDP-1","width":1280,"height":800}],"return_to_gaming_mode":true}"#;
    let parsed: HandoffTicket = serde_json::from_str(legacy).unwrap();
    assert!(parsed.requires_steam_client);

    // HandoffExec atomic write, consume, and TTL check.
    let dir = std::env::temp_dir().join(format!(
        "peerparty-handoff-exec-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let exec_path = dir.join(HANDOFF_EXEC_FILENAME);
    let exec = HandoffExec {
        created_unix: 1_700_000_000,
        ttl_secs: 60,
        args: vec!["--split-screen".into(), "/games/steam_coop.exe".into()],
        pid_file: Some("/run/user/1000/peerparty-steam-session.pid".into()),
    };
    write_handoff_exec(&exec, &exec_path).unwrap();
    assert!(exec_path.is_file());
    assert_eq!(
        consume_handoff_exec(&exec_path, 1_700_000_010),
        Some(exec.clone())
    );
    assert!(!exec_path.exists());

    write_handoff_exec(&exec, &exec_path).unwrap();
    assert_eq!(
        consume_handoff_exec(&exec_path, 1_700_000_200),
        None,
        "expired exec rejected"
    );
    assert!(!exec_path.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn selects_1080p60_override_only_for_30hz_external_4k_displays() {
    let targets = vec![
        ConnectorTarget {
            name: "eDP-1".into(),
            width: 1280,
            height: 800,
        },
        ConnectorTarget {
            name: "DP-1".into(),
            width: 3840,
            height: 2160,
        },
    ];
    // ANSI-colored kscreen-doctor -o output with DP-1 stuck at 4K@30Hz.
    let sample_30hz = "\
\x1b[01;32mOutput:\x1b[0;0m 1 eDP-1
    enabled
    Modes:  1:1280x800@90*!  2:1280x800@60
\x1b[01;32mOutput:\x1b[0;0m 2 DP-1
    enabled
    Modes:  1:3840x2160@30*!  2:3840x2160@24  3:1920x1080@60  4:1920x1080@59.94  5:1920x1080@50
";
    let ovs = select_preferred_60hz_modes(sample_30hz, &targets);
    assert_eq!(
        ovs,
        vec![KscreenModeOverride {
            connector: "DP-1".into(),
            mode_id: "3".into(),
            label: "1920x1080@60".into(),
            width: 1920,
        }]
    );
    let args = build_kscreen_doctor_args_with_modes(&targets, &ovs);
    assert_eq!(
        args,
        vec![
            "output.eDP-1.enable",
            "output.eDP-1.position.0,0",
            "output.eDP-1.primary",
            "output.DP-1.enable",
            "output.DP-1.mode.3",
            "output.DP-1.position.1280,0",
        ]
    );

    // External 4K@60Hz is left untouched (no mode override).
    let sample_60hz = "\
Output: 2 DP-1
    Modes:  1:3840x2160@60*!  2:1920x1080@60
";
    assert!(select_preferred_60hz_modes(sample_60hz, &targets).is_empty());

    // Sentinel owner parsing distinguishes active handoff owners from pending/stale sentinels.
    assert_eq!(
        parse_running_sentinel_pid("phase=running\npid=26977\n"),
        Some(26977)
    );
    assert_eq!(parse_running_sentinel_pid("pid=26977\n"), None);
    assert_eq!(parse_running_sentinel_pid("phase=running\npid=1\n"), None);
    assert!(APPLIANCE_SUPPRESSED_UNITS.contains(&"plasma-xdg-desktop-portal-kde.service"));

    // Gaming Mode Steam cmdline detection distinguishes `-gamepadui` / `-steamos3`
    // teardown from a live Desktop Steam client, and ignores transient CLI wrappers.
    assert!(cmdline_is_gamepadui(
        b"/home/deck/.local/share/Steam/ubuntu12_32/steam\0-gamepadui\0-steamos3\0"
    ));
    assert!(cmdline_is_gamepadui(b"steam\0-tenfoot\0"));
    assert!(!cmdline_is_gamepadui(
        b"/home/deck/.local/share/Steam/ubuntu12_32/steam\0-silent\0-nochatui\0"
    ));
    assert!(!cmdline_is_gamepadui(b""));
    assert!(cmdline_is_transient_steam(
        b"/usr/bin/steam\0-ifrunning\0steam://rungameid/1\0"
    ));
    assert!(cmdline_is_transient_steam(b"/usr/bin/steam\0-shutdown\0"));
    assert!(!cmdline_is_transient_steam(
        b"/home/deck/.local/share/Steam/ubuntu12_32/steam\0-silent\0"
    ));
}

#[test]
fn systemd_exec_start_escapes_dollar_signs() {
    assert_eq!(
        systemd_exec_start(Path::new("/home/deck/$FOO/peerparty.AppImage")),
        "\"/home/deck/$$FOO/peerparty.AppImage\" --resume-handoff"
    );
    assert_eq!(
        systemd_exec_start(Path::new("/home/deck/${BAR}/peerparty")),
        "\"/home/deck/$${BAR}/peerparty\" --resume-handoff"
    );
}

#[test]
fn kscreen_ignores_non_finite_refresh_rates() {
    let targets = vec![ConnectorTarget {
        name: "DP-1".into(),
        width: 3840,
        height: 2160,
    }];
    let sample_inf = "\
Output: 1 DP-1
    enabled
    Modes:  1:3840x2160@inf*!  2:1920x1080@60
";
    assert!(select_preferred_60hz_modes(sample_inf, &targets).is_empty());
}

#[path = "tests_display.rs"]
mod display;
