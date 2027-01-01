use super::*;
use std::path::PathBuf;

/// Where Windows' peerparty.exe is in these tests.
fn test_exe() -> PathBuf {
    PathBuf::from("/opt/peerparty/peerparty.exe")
}

fn os(v: &[&str]) -> Vec<OsString> {
    v.iter().map(OsString::from).collect()
}

#[test]
fn unix_paths_are_on_wines_drive_z() {
    assert_eq!(
        linux_to_wine_path(Path::new("/run/user/1000/peerparty/frame-1.bin")),
        r"Z:\run\user\1000\peerparty\frame-1.bin"
    );
    assert_eq!(
        linux_to_wine_path(Path::new("/home/player/Games/Lantern Keep/Lantern.exe")),
        r"Z:\home\player\Games\Lantern Keep\Lantern.exe"
    );
    assert_eq!(linux_to_wine_path(Path::new("logs/today")), r"logs\today");
    assert_eq!(
        linux_to_wine_path(Path::new("//server/share")),
        r"\\server\share"
    );
}

/// In Steam's Proton chain the game is the first Windows program; its own arguments
/// stay after it, and peerparty.exe starts it.
#[test]
fn the_game_in_steams_command_is_started_by_peerparty_exe() {
    let command = os(&[
        "/home/player/.local/share/Steam/ubuntu12_32/reaper",
        "SteamLaunch",
        "AppId=1234570",
        "--",
        "/home/player/.local/share/Steam/steamapps/common/Proton 9.0/proton",
        "waitforexitandrun",
        "/home/player/Games/Lantern Keep/Lantern.exe",
        "-windowed",
        "save.exe",
    ]);
    let exists = |p: &Path| p.to_string_lossy().contains("Lantern");
    assert_eq!(game_exe_in(&command, exists), Some(6));
    let empty_wine = inject_via(
        &os(&["/home/player/Games/Lantern.exe"]),
        0,
        &test_exe(),
        Some(OsStr::new("")),
    );
    assert_eq!(empty_wine[0], OsString::from("wine"));
    let wrapped = inject_via(&command, 6, &test_exe(), None);
    assert_eq!(&wrapped[..6], &command[..6], "Proton's part is as it was");
    assert_eq!(
        &wrapped[6..],
        &os(&[
            "/opt/peerparty/peerparty.exe",
            "--hosted",
            r"Z:\home\player\Games\Lantern Keep\Lantern.exe",
            "-windowed",
            "save.exe"
        ])[..]
    );
    assert_eq!(
        game_exe_in(&os(&["/usr/bin/native-game", "--fast"]), |_| true),
        None
    );
}

/// A Windows program on its own runs under Wine (or the runner named).
#[test]
fn a_plain_windows_program_runs_under_wine() {
    let command = os(&["/games/Tidewatch/Tidewatch.EXE", "-x"]);
    assert_eq!(game_exe_in(&command, |_| true), Some(0));
    assert_eq!(
        inject_via(&command, 0, &test_exe(), None),
        os(&[
            "wine",
            "/opt/peerparty/peerparty.exe",
            "--hosted",
            r"Z:\games\Tidewatch\Tidewatch.EXE",
            "-x"
        ])
    );
    assert_eq!(
        inject_via(
            &command,
            0,
            &test_exe(),
            Some(OsStr::new("/opt/wine/bin/wine"))
        )[0],
        "/opt/wine/bin/wine"
    );
    assert!(is_windows_program(b"MZ\x90\0") && !is_windows_program(b"\x7fELF"));
}

/// The hook's paths go into the environment as Wine names them; unset or relative
/// ones are left alone.
#[test]
fn the_hooks_paths_are_wines() {
    let get = |k: &str| match k {
        "PEERPARTY_LOG_DIR" => Some(OsString::from("/tmp/peerparty/logs")),
        "PEERPARTY_GAME_ROOT" => Some(OsString::from("relative/root")),
        _ => None,
    };
    assert_eq!(
        wine_paths(
            &[
                "PEERPARTY_LOG_DIR",
                "PEERPARTY_GAME_ROOT",
                "PEERPARTY_OTHER"
            ],
            get
        ),
        // On Windows a path starting with `/` isn't absolute: nothing to change there.
        if cfg!(unix) {
            vec![(
                "PEERPARTY_LOG_DIR".to_string(),
                r"Z:\tmp\peerparty\logs".to_string(),
            )]
        } else {
            vec![]
        }
    );
}

#[test]
fn the_hooks_path_lists_are_wines() {
    let get = |k: &str| match k {
        "PEERPARTY_SAVE_PATHS" => Some(OsString::from(r"/home/deck/Saves; C:\Games\Save;")),
        "PEERPARTY_SHARED_SAVE_PATHS" => Some(OsString::from(r"C:\Shared;relative/dir")),
        _ => None,
    };
    assert_eq!(
        wine_path_lists(
            &[
                "PEERPARTY_SAVE_PATHS",
                "PEERPARTY_SHARED_SAVE_PATHS",
                "PEERPARTY_OTHER"
            ],
            get
        ),
        if cfg!(unix) {
            vec![(
                "PEERPARTY_SAVE_PATHS".to_string(),
                r"Z:\home\deck\Saves;C:\Games\Save".to_string(),
            )]
        } else {
            vec![]
        }
    );
}

#[test]
fn proc_ppid_and_descendants_handle_parens_cycles_and_self() {
    use peerparty_rt::os::linux::{collect_descendants, parse_proc_ppid};
    assert_eq!(
        parse_proc_ppid("4200 (foo (bar)) S 3100 3100 3100"),
        Some(3100)
    );
    assert_eq!(parse_proc_ppid("1 (init) S 0 0 0"), None);
    assert_eq!(parse_proc_ppid("malformed"), None);

    let mut tree = std::collections::HashMap::new();
    tree.insert(100, vec![200, 300, 999]);
    tree.insert(200, vec![400, 1, 100]); // includes pid 1 and cycle back to root
    tree.insert(400, vec![500]);
    let mut got = collect_descendants(100, 999, &tree);
    got.sort_unstable();
    assert_eq!(got, vec![200, 300, 400, 500]);
}

#[test]
fn recommended_worker_cores_matches_fair_share_rules() {
    assert_eq!(recommended_worker_cores(4, 2), None);
    assert_eq!(recommended_worker_cores(8, 2), Some(4));
    assert_eq!(recommended_worker_cores(16, 2), Some(8));
    assert_eq!(recommended_worker_cores(16, 4), Some(4));
    assert_eq!(recommended_worker_cores(12, 4), Some(4));
    assert_eq!(recommended_worker_cores(16, 1), None);
    assert_eq!(recommended_worker_cores(0, 2), None);
    assert_eq!(recommended_worker_cores(16, 8), Some(2));
}

#[test]
fn wine_fullscreen_hack_disabled_only_when_compositor_capture_resizes_pane() {
    assert!(should_disable_wine_fullscreen_hack(
        true,
        Some((960, 1080)),
        Some((1920, 1080))
    ));
    assert!(should_disable_wine_fullscreen_hack(
        true,
        Some((1280, 720)),
        Some((1920, 1080))
    ));
    // Native monitor size matches virtual size: no resize conflict.
    assert!(!should_disable_wine_fullscreen_hack(
        true,
        Some((1920, 1080)),
        Some((1920, 1080))
    ));
    // Compositor capture disabled: leave Proton fullscreen hack untouched.
    assert!(!should_disable_wine_fullscreen_hack(
        false,
        Some((960, 1080)),
        Some((1920, 1080))
    ));
    assert!(!should_disable_wine_fullscreen_hack(
        true,
        None,
        Some((1920, 1080))
    ));
    assert!(!should_disable_wine_fullscreen_hack(
        true,
        Some((0, 1080)),
        Some((1920, 1080))
    ));
}

#[test]
fn patch_wine_user_reg_x11_grab_updates_appends_and_is_idempotent() {
    // Missing section: appends cleanly with both keys.
    let base = concat!(
        "WINE REGISTRY Version 2\n\n",
        "[Software\\\\Wine\\\\Direct3D] 1700000000\n",
        "\"csmt\"=dword:00000001\n",
    );
    let added = patch_wine_user_reg_x11_grab(base);
    assert!(added.contains(
        "[Software\\\\Wine\\\\X11 Driver]\n\"GrabFullscreen\"=\"N\"\n\"GrabPointer\"=\"N\"\n"
    ));
    assert_eq!(patch_wine_user_reg_x11_grab(&added), added);

    // Existing section with Y values + other keys + timestamp: updates in place and preserves rest.
    let existing = concat!(
        "WINE REGISTRY Version 2\n\n",
        "[Software\\\\Wine\\\\X11 Driver] 1700000000\n",
        "\"Managed\"=\"Y\"\n",
        "\"GrabPointer\"=\"Y\"\n",
        "\"GrabFullscreen\"=\"Y\"\n\n",
        "[Software\\\\Wine\\\\DirectSound] 1700000000\n",
        "\"MaxShadowSize\"=\"2\"\n",
    );
    let updated = patch_wine_user_reg_x11_grab(existing);
    assert!(updated.contains("[Software\\\\Wine\\\\X11 Driver] 1700000000\n"));
    assert!(updated.contains("\"Managed\"=\"Y\"\n"));
    assert!(updated.contains("\"GrabPointer\"=\"N\"\n"));
    assert!(updated.contains("\"GrabFullscreen\"=\"N\"\n"));
    assert!(!updated.contains("\"GrabPointer\"=\"Y\""));
    assert!(!updated.contains("\"GrabFullscreen\"=\"Y\""));
    assert!(updated.contains("[Software\\\\Wine\\\\DirectSound] 1700000000\n"));
    assert_eq!(patch_wine_user_reg_x11_grab(&updated), updated);

    // Existing section with only one key: inserts the missing key before the next section.
    let partial = concat!(
        "WINE REGISTRY Version 2\n\n",
        "[Software\\\\Wine\\\\X11 Driver] 1700000000\n",
        "\"GrabPointer\"=\"Y\"\n\n",
        "[Software\\\\Wine\\\\Other]\n",
    );
    let completed = patch_wine_user_reg_x11_grab(partial);
    assert!(completed.contains(
        "\"GrabPointer\"=\"N\"\n\"GrabFullscreen\"=\"N\"\n\n[Software\\\\Wine\\\\Other]\n"
    ));
    assert_eq!(patch_wine_user_reg_x11_grab(&completed), completed);
}

#[test]
fn container_runtime_mount_skips_tmp_only() {
    assert_eq!(container_runtime_mount(Path::new("/tmp")), None);
    assert_eq!(
        container_runtime_mount(Path::new("/tmp/peerparty-1000")),
        None
    );
    assert_eq!(
        container_runtime_mount(Path::new("/mnt/fast/peerparty-rt")),
        Some(Path::new("/mnt/fast/peerparty-rt"))
    );
    assert_eq!(
        container_runtime_mount(Path::new("/tmpfs-custom/peerparty")),
        Some(Path::new("/tmpfs-custom/peerparty"))
    );
}

#[test]
fn merge_vk_implicit_layer_path_only_sets_when_already_non_empty() {
    let dir = Path::new("/home/player/.local/share/peerparty/vk_layer");
    assert_eq!(merge_vk_implicit_layer_path(None, dir), None);
    assert_eq!(merge_vk_implicit_layer_path(Some(""), dir), None);
    assert_eq!(merge_vk_implicit_layer_path(Some("   "), dir), None);
    assert_eq!(
        merge_vk_implicit_layer_path(Some("/usr/share/vulkan/implicit_layer.d"), dir),
        Some(
            "/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"
                .to_string()
        )
    );
    assert_eq!(
        merge_vk_implicit_layer_path(
            Some("/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"),
            dir
        ),
        Some(
            "/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"
                .to_string()
        )
    );
}

#[test]
fn resolve_initial_display_sink_matches_connector_name_when_monitor_order_is_rotated() {
    use peerparty_sys::linux_audio_map::DisplayAudioRoute;

    let routes = vec![
        DisplayAudioRoute {
            connector: "eDP-1".into(),
            sink_name: Some("deck-speakers".into()),
            ..DisplayAudioRoute::default()
        },
        DisplayAudioRoute {
            connector: "DP-1".into(),
            sink_name: Some("tv-hdmi".into()),
            ..DisplayAudioRoute::default()
        },
        DisplayAudioRoute {
            connector: "HDMI-A-1".into(),
            sink_name: None,
            ..DisplayAudioRoute::default()
        },
    ];

    // Session rotated monitor 0 to the external TV (DP-1) and monitor 1 to eDP-1.
    let rotated = vec![Some("DP-1".to_string()), Some("eDP-1".to_string())];
    assert_eq!(
        resolve_initial_display_sink(&routes, &rotated, 0).as_deref(),
        Some("tv-hdmi")
    );
    assert_eq!(
        resolve_initial_display_sink(&routes, &rotated, 1).as_deref(),
        Some("deck-speakers")
    );

    // A known connector with no audio sink must return None, not another monitor's sink.
    let speakerless = vec![Some("HDMI-A-1".to_string())];
    assert_eq!(resolve_initial_display_sink(&routes, &speakerless, 0), None);

    // When connector names are unavailable, fall back to positional lookup.
    let unnamed = vec![None, None];
    assert_eq!(
        resolve_initial_display_sink(&routes, &unnamed, 0).as_deref(),
        Some("deck-speakers")
    );
    assert_eq!(
        resolve_initial_display_sink(&routes, &unnamed, 1).as_deref(),
        Some("tv-hdmi")
    );
}

#[test]
fn is_umu_command_detects_umu_run_before_game_exe() {
    assert!(is_umu_command(&os(&[
        "/usr/bin/umu-run",
        "/games/Lantern/Lantern.exe"
    ])));
    assert!(is_umu_command(&os(&[
        "umu-run",
        "/opt/peerparty/peerparty.exe",
        "--hosted",
        r"Z:\games\Lantern\Lantern.exe",
    ])));
    assert!(is_umu_command(&os(&[
        "gamemoderun",
        "/home/player/.local/share/umu/umu-run",
        "/games/Lantern/Lantern.exe",
    ])));
    // `umu-run` appearing after the Windows `.exe` is a game argument, not the runner.
    assert!(!is_umu_command(&os(&[
        "/home/player/.local/share/Steam/steamapps/common/Proton 9.0/proton",
        "waitforexitandrun",
        "/games/Lantern/Lantern.exe",
        "umu-run",
    ])));
    assert!(!is_umu_command(&os(&[
        "wine",
        "/games/Lantern/Lantern.exe"
    ])));
    assert!(!is_umu_command(&[]));
}

#[test]
fn merge_pressure_vessel_rw_preserves_order_and_deduplicates() {
    assert_eq!(
        merge_pressure_vessel_rw(None, "/mnt/data:/mnt/logs"),
        "/mnt/data:/mnt/logs"
    );
    assert_eq!(
        merge_pressure_vessel_rw(Some("/mnt/existing:/mnt/data:"), "/mnt/data:/mnt/logs:"),
        "/mnt/existing:/mnt/data:/mnt/logs"
    );
    assert_eq!(merge_pressure_vessel_rw(Some(""), ""), "");
}

#[test]
fn is_gamescope_desktop_matches_current_or_session_case_insensitively() {
    assert!(is_gamescope_desktop(Some("gamescope"), None));
    assert!(is_gamescope_desktop(Some("Steam:Gamescope"), None));
    assert!(is_gamescope_desktop(Some("KDE"), Some("GAMESCOPE")));
    assert!(!is_gamescope_desktop(Some("KDE"), Some("plasma")));
    assert!(!is_gamescope_desktop(None, None));
}

#[test]
fn append_wine_dll_overrides_preserves_existing_and_deduplicates() {
    let eos = ["EOSOVH-Win64-Shipping=d", "EOSOVH-Win32-Shipping=d"];
    assert_eq!(
        append_wine_dll_overrides(None, &eos),
        "EOSOVH-Win64-Shipping=d;EOSOVH-Win32-Shipping=d"
    );
    assert_eq!(
        append_wine_dll_overrides(Some("d3d11=n,b;winmm=n,b;"), &eos),
        "d3d11=n,b;winmm=n,b;EOSOVH-Win64-Shipping=d;EOSOVH-Win32-Shipping=d"
    );
    assert_eq!(
        append_wine_dll_overrides(Some("d3d11=n,b;eosovh-win64-shipping=d"), &eos),
        "d3d11=n,b;eosovh-win64-shipping=d;EOSOVH-Win32-Shipping=d"
    );
}

#[test]
fn umu_env_and_wineprefix_rules_apply_for_split_slots() {
    let game = Path::new("/games/Lantern Keep/Lantern.exe");

    // Solo launch: preserves STEAM_COMPAT_INSTALL_PATH without setting split vars.
    let mut solo_env = crate::launch::ChildEnv::default();
    apply_umu_env(&mut solo_env, game, 0, 1, false);
    assert_eq!(solo_env.get("UMU_RUNTIME_UPDATE"), None);
    assert_eq!(solo_env.get("PROTON_VERB"), None);
    assert_eq!(
        solo_env.get("STEAM_COMPAT_INSTALL_PATH"),
        Some(OsString::from("/games/Lantern Keep"))
    );

    // Split-screen slot 0 (staggered): sets UMU_RUNTIME_UPDATE=0, leaves PROTON_VERB alone,
    // and preserves an already-set STEAM_COMPAT_INSTALL_PATH.
    let mut p1_env = crate::launch::ChildEnv::default();
    p1_env.set("STEAM_COMPAT_INSTALL_PATH", "/custom/game/root");
    apply_umu_env(&mut p1_env, game, 0, 2, false);
    assert_eq!(p1_env.get("UMU_RUNTIME_UPDATE"), Some(OsString::from("0")));
    assert_eq!(p1_env.get("PROTON_VERB"), None);
    assert_eq!(
        p1_env.get("STEAM_COMPAT_INSTALL_PATH"),
        Some(OsString::from("/custom/game/root"))
    );

    // Split-screen slot 0 (simultaneous): overrides PROTON_VERB=run.
    let mut sim_env = crate::launch::ChildEnv::default();
    sim_env.set("PROTON_VERB", "waitforexitandrun");
    apply_umu_env(&mut sim_env, game, 0, 2, true);
    assert_eq!(sim_env.get("PROTON_VERB"), Some(OsString::from("run")));
    assert_eq!(sim_env.get("UMU_RUNTIME_UPDATE"), Some(OsString::from("0")));

    // Split-screen secondary slot: overrides PROTON_VERB=run and fills empty install path.
    let mut p2_env = crate::launch::ChildEnv::default();
    p2_env.set("PROTON_VERB", "waitforexitandrun");
    p2_env.set("STEAM_COMPAT_INSTALL_PATH", "");
    apply_umu_env(&mut p2_env, game, 1, 2, false);
    assert_eq!(p2_env.get("PROTON_VERB"), Some(OsString::from("run")));
    assert_eq!(p2_env.get("UMU_RUNTIME_UPDATE"), Some(OsString::from("0")));
    assert_eq!(
        p2_env.get("STEAM_COMPAT_INSTALL_PATH"),
        Some(OsString::from("/games/Lantern Keep"))
    );

    // WINEPREFIX uses <slot_compat> under umu-run, and <slot_compat>/pfx under Proton.
    let compat = Path::new("/home/player/.local/share/peerparty/prefixes/game-p2");
    let pfx = compat.join("pfx");
    assert_eq!(slot_wineprefix_path(compat, &pfx, true), compat);
    assert_eq!(slot_wineprefix_path(compat, &pfx, false), pfx.as_path());
}

#[test]
fn proton_client_install_path_fallback_populates_missing_and_preserves_existing() {
    let proton_cmd = os(&[
        "/opt/proton/proton",
        "run",
        "/games/Lantern Keep/Lantern.exe",
    ]);
    let wine_cmd = os(&["wine", "/games/Lantern Keep/Lantern.exe"]);
    let steam_root = Path::new("/home/player/.local/share/Steam");
    let home = Path::new("/home/player");
    let data_dir = Path::new("/var/lib/peerparty");

    assert!(is_proton_command(&proton_cmd));
    assert!(!is_proton_command(&wine_cmd));

    // Missing STEAM_COMPAT_CLIENT_INSTALL_PATH with SteamGameId set -> uses discovered steam_root.
    let mut env = crate::launch::ChildEnv::default();
    env.set("SteamGameId", "48000");
    env.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
    env.remove("STEAM_COMPAT_DATA_PATH");
    ensure_proton_client_install_path(
        &mut env,
        &proton_cmd,
        Some(steam_root),
        Some(home),
        data_dir,
    );
    assert_eq!(
        env.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
        Some(OsString::from("/home/player/.local/share/Steam"))
    );

    // Empty STEAM_COMPAT_CLIENT_INSTALL_PATH with no steam_root -> falls back to compatdata parent.
    let mut env_compat = crate::launch::ChildEnv::default();
    env_compat.set("SteamGameId", "48000");
    env_compat.set("STEAM_COMPAT_CLIENT_INSTALL_PATH", "");
    env_compat.set("STEAM_COMPAT_DATA_PATH", "/mnt/ssd/compatdata/48000");
    ensure_proton_client_install_path(&mut env_compat, &proton_cmd, None, Some(home), data_dir);
    assert_eq!(
        env_compat.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
        Some(OsString::from("/mnt/ssd/compatdata"))
    );

    // No steam_root and no compatdata -> falls back to $HOME/.local/share/Steam, then data_dir.
    let mut env_home = crate::launch::ChildEnv::default();
    env_home.set("SteamGameId", "48000");
    env_home.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
    env_home.remove("STEAM_COMPAT_DATA_PATH");
    ensure_proton_client_install_path(&mut env_home, &proton_cmd, None, Some(home), data_dir);
    assert_eq!(
        env_home.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
        Some(OsString::from(
            home.join(".local/share/Steam").to_string_lossy().as_ref()
        ))
    );

    let mut env_data = crate::launch::ChildEnv::default();
    env_data.set("SteamGameId", "48000");
    env_data.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
    env_data.remove("STEAM_COMPAT_DATA_PATH");
    ensure_proton_client_install_path(&mut env_data, &proton_cmd, None, None, data_dir);
    assert_eq!(
        env_data.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
        Some(OsString::from("/var/lib/peerparty"))
    );

    // Existing non-empty STEAM_COMPAT_CLIENT_INSTALL_PATH is preserved verbatim.
    let mut env_existing = crate::launch::ChildEnv::default();
    env_existing.set("SteamGameId", "48000");
    env_existing.set("STEAM_COMPAT_CLIENT_INSTALL_PATH", "/custom/steam");
    ensure_proton_client_install_path(
        &mut env_existing,
        &proton_cmd,
        Some(steam_root),
        Some(home),
        data_dir,
    );
    assert_eq!(
        env_existing.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
        Some(OsString::from("/custom/steam"))
    );

    // Without SteamGameId (or for plain wine without STEAM_COMPAT_DATA_PATH), stays unset.
    let mut env_no_id = crate::launch::ChildEnv::default();
    env_no_id.remove("SteamGameId");
    env_no_id.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
    ensure_proton_client_install_path(
        &mut env_no_id,
        &proton_cmd,
        Some(steam_root),
        Some(home),
        data_dir,
    );
    assert_eq!(env_no_id.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"), None);

    let mut env_wine = crate::launch::ChildEnv::default();
    env_wine.set("SteamGameId", "48000");
    env_wine.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
    env_wine.remove("STEAM_COMPAT_DATA_PATH");
    ensure_proton_client_install_path(
        &mut env_wine,
        &wine_cmd,
        Some(steam_root),
        Some(home),
        data_dir,
    );
    assert_eq!(env_wine.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"), None);
}

#[test]
fn slot_capture_and_focus_spoof_enables_spoof_for_1p_compositor_capture() {
    assert_eq!(slot_capture_and_focus_spoof(1, None), (true, true));
    assert_eq!(slot_capture_and_focus_spoof(1, Some("gpu")), (true, true));
    assert_eq!(slot_capture_and_focus_spoof(1, Some("dwm")), (false, false));
    assert_eq!(
        slot_capture_and_focus_spoof(1, Some(" off ")),
        (false, false)
    );
    assert_eq!(
        slot_capture_and_focus_spoof(1, Some("NONE")),
        (false, false)
    );
    assert_eq!(slot_capture_and_focus_spoof(2, Some("dwm")), (false, true));
    assert_eq!(slot_capture_and_focus_spoof(2, None), (true, true));
}

#[cfg(unix)]
#[test]
fn prepare_command_fallback_leaves_unix_env_and_exe_untouched() {
    use peerparty_protocol::env as penv;

    let command = os(&["/usr/bin/native-game", "--flag"]);
    let target = run::Target {
        listed: PathBuf::from("/usr/bin/native-game"),
        exe: PathBuf::from("/usr/bin/native-game"),
        command: command.clone(),
        game: None,
    };
    let mut env = crate::launch::ChildEnv::default();
    env.set(penv::LOG_DIR, "/tmp/pp/logs");
    env.set(penv::GAME_ROOT, "/games/native");
    env.set(penv::DATA_DIR, "/tmp/pp/data");
    env.set(penv::SAVE_PATHS, "/tmp/saves/a:/tmp/saves/b");
    env.set(penv::SHARED_SAVE_PATHS, "/tmp/shared/a");
    env.set(penv::EXE, "/usr/local/bin/peerparty");

    let out = run::prepare_command(&target, &mut env);
    assert_eq!(out, command);
    assert_eq!(env.get(penv::LOG_DIR), Some(OsString::from("/tmp/pp/logs")));
    assert_eq!(
        env.get(penv::GAME_ROOT),
        Some(OsString::from("/games/native"))
    );
    assert_eq!(
        env.get(penv::DATA_DIR),
        Some(OsString::from("/tmp/pp/data"))
    );
    assert_eq!(
        env.get(penv::SAVE_PATHS),
        Some(OsString::from("/tmp/saves/a:/tmp/saves/b"))
    );
    assert_eq!(
        env.get(penv::SHARED_SAVE_PATHS),
        Some(OsString::from("/tmp/shared/a"))
    );
    assert_eq!(
        env.get(penv::EXE),
        Some(OsString::from("/usr/local/bin/peerparty"))
    );
}
