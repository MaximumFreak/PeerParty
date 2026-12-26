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
    let args = build_kscreen_doctor_args(&targets);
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

#[cfg(target_os = "linux")]
#[test]
fn fifo_has_reader_distinguishes_stale_fifo_from_live_ipc_pipe() {
    use std::os::unix::fs::OpenOptionsExt;

    let dir = std::env::temp_dir().join(format!("peerparty-fifo-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let missing = dir.join("missing.pipe");
    assert!(!fifo_has_reader(&missing));

    let regular = dir.join("regular.pipe");
    fs::write(&regular, b"").unwrap();
    assert!(!fifo_has_reader(&regular));

    let fifo = dir.join("steam.pipe");
    peerparty_rt::os::linux::make_fifo(&fifo, 0o600).expect("mkfifo should succeed");

    // Stale FIFO with no reader returns false (ENXIO on O_WRONLY | O_NONBLOCK).
    assert!(!fifo_has_reader(&fifo));

    // Open a non-blocking reader: now a live reader is attached.
    let reader = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .unwrap();
    assert!(fifo_has_reader(&fifo));

    drop(reader);
    assert!(!fifo_has_reader(&fifo));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn steam_linux_runtime_ranking_across_libraries_and_overlay_id_clearing() {
    use peerparty_rt::launch_types::ChildEnv;
    use peerparty_sys::linux_proton::{find_steam_linux_runtime, resolve_for_exe};

    let root = std::env::temp_dir().join(format!(
        "peerparty-steamos-slr-overlay-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);

    let lib1 = root.join("lib1");
    let lib2 = root.join("lib2");
    let mkfile = |p: &Path, content: &str| {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(p, content).expect("write test file");
    };

    // Empty runtime directories without `_v2-entry-point` must be ignored.
    fs::create_dir_all(
        lib1.join("steamapps")
            .join("common")
            .join("SteamLinuxRuntime_sniper"),
    )
    .expect("create empty sniper dir");
    assert_eq!(
        find_steam_linux_runtime(&[lib1.clone(), lib2.clone()]),
        None
    );

    // Soldier in lib1 is chosen when it is the only valid runtime.
    let soldier = lib1
        .join("steamapps")
        .join("common")
        .join("SteamLinuxRuntime_soldier")
        .join("_v2-entry-point");
    mkfile(&soldier, "#!/bin/sh\n");
    assert_eq!(
        find_steam_linux_runtime(&[lib1.clone(), lib2.clone()]),
        Some(soldier)
    );

    // SteamLinuxRuntime_4 in lib2 ranks ahead of soldier in lib1.
    let rt4 = lib2
        .join("steamapps")
        .join("common")
        .join("SteamLinuxRuntime_4")
        .join("_v2-entry-point");
    mkfile(&rt4, "#!/bin/sh\n");
    assert_eq!(
        find_steam_linux_runtime(&[lib1.clone(), lib2.clone()]),
        Some(rt4)
    );

    // Sniper in lib2 ranks ahead of both SteamLinuxRuntime_4 and soldier.
    let sniper = lib2
        .join("steamapps")
        .join("common")
        .join("SteamLinuxRuntime_sniper")
        .join("_v2-entry-point");
    mkfile(&sniper, "#!/bin/sh\n");
    assert_eq!(
        find_steam_linux_runtime(&[lib1.clone(), lib2.clone()]),
        Some(sniper)
    );

    // Verify resolve_for_exe uses SteamLinuxRuntime_4 fallback when sniper is absent and
    // clears SteamOverlayGameId for both Steam and non-Steam Windows executables.
    let steam = root.join("steam_root");
    let data_dir = root.join("peerparty_data");
    let proton = steam
        .join("steamapps")
        .join("common")
        .join("Proton - Experimental")
        .join("proton");
    mkfile(&proton, "#!/bin/sh\n");
    let rt4_only = steam
        .join("steamapps")
        .join("common")
        .join("SteamLinuxRuntime_4")
        .join("_v2-entry-point");
    mkfile(&rt4_only, "#!/bin/sh\n");
    mkfile(
        &steam.join("steamapps").join("appmanifest_12345.acf"),
        "\"AppState\" {\n  \"appid\" \"12345\"\n  \"installdir\" \"SampleCoop\"\n}\n",
    );
    let steam_exe = steam
        .join("steamapps")
        .join("common")
        .join("SampleCoop")
        .join("Game.exe");
    mkfile(&steam_exe, "MZ");

    let resolved_steam =
        resolve_for_exe(&steam_exe, &root, &data_dir, std::slice::from_ref(&steam))
            .expect("resolve Steam game with SteamLinuxRuntime_4");
    assert!(
        resolved_steam
            .prefix_args
            .iter()
            .any(|a| a.to_string_lossy().contains("SteamLinuxRuntime_4")),
        "expected SteamLinuxRuntime_4 in prefix_args: {:?}",
        resolved_steam.prefix_args
    );
    assert!(
        resolved_steam
            .env
            .iter()
            .any(|(k, v)| k == "SteamAppId" && v == "12345")
    );
    assert!(
        resolved_steam
            .env
            .iter()
            .any(|(k, v)| k == "SteamGameId" && v == "12345")
    );
    assert!(
        resolved_steam
            .env
            .iter()
            .any(|(k, v)| k == "SteamOverlayGameId" && v.is_empty()),
        "SteamOverlayGameId must be cleared so Gaming Mode shortcut ID does not leak"
    );

    // ChildEnv propagates the cleared SteamOverlayGameId without dropping it.
    let mut env = ChildEnv::default();
    for (k, v) in &resolved_steam.env {
        env.set(k, v);
    }
    assert_eq!(
        env.get("SteamOverlayGameId"),
        Some(std::ffi::OsString::from(""))
    );
    assert_eq!(
        env.get("SteamAppId"),
        Some(std::ffi::OsString::from("12345"))
    );

    // Non-Steam executable zeroes SteamAppId, unsets SteamGameId (so Proton's steam_helper
    // does not connect to host Steam IPC), and clears SteamOverlayGameId.
    let standalone_exe = root.join("Standalone").join("App.exe");
    mkfile(&standalone_exe, "MZ");
    let resolved_standalone = resolve_for_exe(
        &standalone_exe,
        &root,
        &data_dir,
        std::slice::from_ref(&steam),
    )
    .expect("resolve standalone Windows exe");
    assert!(
        resolved_standalone
            .env
            .iter()
            .any(|(k, v)| k == "SteamAppId" && v == "0")
    );
    assert!(
        !resolved_standalone
            .env
            .iter()
            .any(|(k, _)| k == "SteamGameId")
    );
    assert!(
        resolved_standalone
            .env_remove
            .iter()
            .any(|k| k == "SteamGameId")
    );
    assert!(
        resolved_standalone
            .env
            .iter()
            .any(|(k, v)| k == "SteamOverlayGameId" && v.is_empty())
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn phantom_simpledrm_output_filtering_drm_counting_and_wayland_selection() {
    use peerparty_rt::display::{MonitorBounds, MonitorInfo};
    use peerparty_rt::linux_display::{
        connected_drm_count_in, filter_phantom_monitors, is_phantom_output,
        read_drm_displays_with_edid,
    };

    // Phantom output name classification (case-insensitive, trimmed).
    assert!(is_phantom_output("Unknown"));
    assert!(is_phantom_output("Unknown-1"));
    assert!(is_phantom_output(" unknown-2 "));
    assert!(is_phantom_output("None-1"));
    assert!(is_phantom_output("NONE-0"));
    assert!(!is_phantom_output("eDP-1"));
    assert!(!is_phantom_output("HDMI-A-1"));
    assert!(!is_phantom_output("DP-1"));
    assert!(!is_phantom_output("None"));

    let mon = |name: &str, x: i32, y: i32, w: u32, h: u32, primary: bool| MonitorInfo {
        bounds: MonitorBounds {
            x,
            y,
            width: w,
            height: h,
            dpi: 96,
        },
        name: name.into(),
        refresh_hz: 60,
        primary,
    };

    // Phantom primary is stripped and primary is deterministically reassigned to the
    // top-leftmost real monitor regardless of input ordering.
    let filtered = filter_phantom_monitors(vec![
        mon("Unknown-1", 0, 0, 1024, 768, true),
        mon("HDMI-A-1", 1280, 0, 1920, 1080, false),
        mon("eDP-1", 0, 0, 1280, 800, false),
        mon("None-1", 3200, 0, 800, 600, false),
    ]);
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0].name, "HDMI-A-1");
    assert!(!filtered[0].primary);
    assert_eq!(filtered[1].name, "eDP-1");
    assert!(filtered[1].primary);

    // All-phantom list (e.g. headless VM) is preserved rather than returning empty.
    let all_phantom = filter_phantom_monitors(vec![mon("Unknown-1", 0, 0, 1280, 720, true)]);
    assert_eq!(all_phantom.len(), 1);
    assert_eq!(all_phantom[0].name, "Unknown-1");

    // Sysfs DRM counting & display reading ignore phantom simpledrm connectors when a real
    // connector is connected, and fall back to counting phantom if only phantom exists.
    let drm = std::env::temp_dir().join(format!(
        "peerparty-steamos-drm-phantom-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&drm);
    fs::create_dir_all(drm.join("card0-Unknown-1")).expect("create simpledrm dir");
    fs::write(drm.join("card0-Unknown-1/status"), "connected\n").expect("write status");
    fs::write(drm.join("card0-Unknown-1/modes"), "1280x800\n").expect("write modes");
    assert_eq!(connected_drm_count_in(&drm), 1);

    fs::create_dir_all(drm.join("card1-eDP-1")).expect("create eDP dir");
    fs::write(drm.join("card1-eDP-1/status"), "connected\n").expect("write status");
    fs::write(drm.join("card1-eDP-1/modes"), "1280x800\n").expect("write modes");
    fs::create_dir_all(drm.join("card1-HDMI-A-1")).expect("create HDMI dir");
    fs::write(drm.join("card1-HDMI-A-1/status"), "disconnected\n").expect("write status");

    assert_eq!(connected_drm_count_in(&drm), 1);
    let displays = read_drm_displays_with_edid(&drm);
    assert_eq!(displays.len(), 1);
    assert_eq!(displays[0].connector, "eDP-1");
    let _ = fs::remove_dir_all(&drm);

    // Wayland output selection skips phantom outputs during origin, size, and fallback
    // matching whenever at least one real output exists.
    #[cfg(unix)]
    {
        use peerparty_display::wayland::select_target_output_index;

        let outputs = vec![
            ("Unknown-1".to_string(), 0, 0, 1280, 800),
            ("eDP-1".to_string(), 0, 0, 1280, 800),
            ("HDMI-A-1".to_string(), 1280, 0, 1920, 1080),
        ];
        // Origin (0,0) match skips Unknown-1 and picks eDP-1 (index 1).
        let target_origin = MonitorBounds {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            dpi: 96,
        };
        assert_eq!(
            select_target_output_index(&outputs, None, target_origin, 0),
            Some(1)
        );
        // Fallback index 0 skips Unknown-1 and picks first real output (index 1);
        // fallback index 1 picks second real output (index 2).
        let unmatched = MonitorBounds {
            x: 9999,
            y: 9999,
            width: 640,
            height: 480,
            dpi: 96,
        };
        assert_eq!(
            select_target_output_index(&outputs, None, unmatched, 0),
            Some(1)
        );
        assert_eq!(
            select_target_output_index(&outputs, None, unmatched, 1),
            Some(2)
        );
        // All-phantom list still resolves index 0 cleanly.
        let phantom_only = vec![("Unknown-1".to_string(), 0, 0, 1280, 800)];
        assert_eq!(
            select_target_output_index(&phantom_only, None, unmatched, 0),
            Some(0)
        );
    }
}

#[test]
fn kscreen_60hz_override_handles_multiline_modes_59_94hz_and_internal_skip() {
    let targets = vec![
        ConnectorTarget {
            name: "DSI-1".into(),
            width: 2560,
            height: 1600,
        },
        ConnectorTarget {
            name: "HDMI-A-1".into(),
            width: 3840,
            height: 2160,
        },
        ConnectorTarget {
            name: "DP-2".into(),
            width: 1920,
            height: 1080,
        },
    ];
    // Internal DSI-1 at 30Hz must NOT be overridden; external HDMI-A-1 with wrapped
    // multi-line Modes picks 59.94Hz (closest >=55Hz to 60Hz), and DP-2's X offset uses
    // HDMI-A-1's overridden 1920px width instead of 3840px.
    let sample = "\
Output: 1 DSI-1
    enabled
    Modes:  1:2560x1600@30*!  2:1920x1080@60
Output: 2 HDMI-A-1
    enabled
    Modes:  1:3840x2160@30*!  2:3840x2160@24
            3:1920x1080@50  4:1920x1080@59.94  5:1920x1080@120
";
    let ovs = select_preferred_60hz_modes(sample, &targets);
    assert_eq!(
        ovs,
        vec![KscreenModeOverride {
            connector: "HDMI-A-1".into(),
            mode_id: "4".into(),
            label: "1920x1080@59.94".into(),
            width: 1920,
        }]
    );
    let args = build_kscreen_doctor_args_with_modes(&targets, &ovs);
    assert_eq!(
        args,
        vec![
            "output.DSI-1.enable",
            "output.DSI-1.position.0,0",
            "output.DSI-1.primary",
            "output.HDMI-A-1.enable",
            "output.HDMI-A-1.mode.4",
            "output.HDMI-A-1.position.2560,0",
            "output.DP-2.enable",
            "output.DP-2.position.4480,0",
        ]
    );
}

#[test]
fn duplicate_resume_waits_for_atomic_running_sentinel_before_treating_as_stale() {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-handoff-sentinel-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let sentinel = dir.join(APPLIANCE_SENTINEL_FILENAME);

    // 1. Stale pending sentinel with no owner committing phase=running -> Stale.
    fs::write(&sentinel, "phase=pending\n").unwrap();
    assert_eq!(
        wait_for_handoff_sentinel_state(
            &sentinel,
            100,
            std::time::Duration::from_millis(30),
            std::time::Duration::from_millis(5),
            |_| true,
        ),
        DuplicateSentinelState::Stale
    );

    // 2. Concurrent winner commits phase=running atomically during grace window -> ActiveOwner.
    let dir_clone = dir.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_running_sentinel_atomic(&dir_clone, 4242).unwrap();
    });
    assert_eq!(
        wait_for_handoff_sentinel_state(
            &sentinel,
            100,
            std::time::Duration::from_millis(400),
            std::time::Duration::from_millis(5),
            |pid| pid == 4242,
        ),
        DuplicateSentinelState::ActiveOwner(4242)
    );
    writer.join().unwrap();

    // 3. Sentinel removed by owner before grace window expires -> Cleared.
    fs::remove_file(&sentinel).unwrap();
    assert_eq!(
        wait_for_handoff_sentinel_state(
            &sentinel,
            100,
            std::time::Duration::from_millis(30),
            std::time::Duration::from_millis(5),
            |_| true,
        ),
        DuplicateSentinelState::Cleared
    );

    let _ = fs::remove_dir_all(&dir);
}
