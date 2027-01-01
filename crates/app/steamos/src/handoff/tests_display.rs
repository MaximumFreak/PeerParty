use std::fs;
use std::path::Path;

use super::*;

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
