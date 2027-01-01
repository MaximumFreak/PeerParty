use super::*;

/// Launches at the same moment each keep their line and the ones before them (a
/// rewrite used to drop the list when another launch read it half written), and the
/// file is trimmed to its newest lines.
#[test]
fn recent_launches_at_once_all_stay() {
    let dir = env::temp_dir().join(format!("peerparty-recent-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("recent.tsv");
    fs::write(&file, "1\tC:\\older.exe\n").unwrap();
    std::thread::scope(|s| {
        for t in 0..8 {
            let file = &file;
            s.spawn(move || {
                for i in 0..20 {
                    note_recent(file, &format!("2\tC:\\game-{t}-{i}.exe"), 1000);
                }
            });
        }
    });
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 161, "every launch noted, none lost");
    assert!(
        text.starts_with("1\tC:\\older.exe\n"),
        "the earlier launches are still there"
    );
    note_recent(&file, "3\tC:\\newest.exe", 80);
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 80);
    assert!(text.ends_with("3\tC:\\newest.exe\n"));
    let _ = fs::remove_dir_all(&dir);
}

/// `--set internet=off|on` flips the internet switch for one run; it's on by default.
#[test]
fn set_switches_internet_play() {
    let mut p = Prefs::default();
    assert!(p.internet);
    apply_set(&mut p, "internet", "off").unwrap();
    assert!(!p.internet);
    apply_set(&mut p, "internet", "on").unwrap();
    assert!(p.internet);
    // Saved settings without the field read as on.
    let old: Prefs = serde_json::from_str(r#"{"room": "x"}"#).unwrap();
    assert!(old.internet);
}

#[test]
fn exit_lines_name_crashes() {
    let ran = Some(std::time::Duration::from_millis(12_340));
    assert_eq!(
        exit_line(Some(0), ran),
        "game exited after 12.3 s with exit code 0 (0x00000000), normal exit"
    );
    assert_eq!(
        exit_line(Some(0xC000_0005), None),
        "game exited with exit code 3221225477 (0xC0000005), crash: access violation"
    );
    assert_eq!(
        exit_line(Some(7), None),
        "game exited with exit code 7 (0x00000007)"
    );
    assert!(exit_line(None, None).contains("couldn't be read"));
}

#[test]
fn exit_goes_into_the_hooks_log_for_that_process() {
    let dir = env::temp_dir().join(format!("peerparty-exitlog-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let hook_log = dir.join("game-20261031-101010-4242.log");
    fs::write(&hook_log, "[   0.001 t1    ] peerparty hook loaded\r\n").unwrap();
    fs::write(dir.join("game-20261031-101010-14242.log"), "").unwrap();
    let game = Path::new("Games").join("game.exe");
    log_exit(&dir, &game, 4242, "game exited with exit code 0");
    let text = fs::read_to_string(&hook_log).unwrap();
    assert!(text.contains("hook loaded"), "{text}");
    assert!(
        text.contains("] game exited with exit code 0\r\n"),
        "{text}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("game-20261031-101010-14242.log")).unwrap(),
        ""
    );
    // No hook log for that process: one is started for the line.
    log_exit(&dir, &game, 99, "game exited with exit code 1");
    let started = find_log(&dir, 99).unwrap();
    assert!(
        started
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("game-")
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Each reason reads back in the window as it did when the reasons were noted in a
/// global: the same English line, the same `peerparty-why:` line.
#[test]
fn reasons_keep_their_lines() {
    let gone = std::io::Error::from(std::io::ErrorKind::NotFound);
    let e = LaunchError::missing(Path::new(r"C:\x.exe"), &gone);
    assert_eq!(e.to_string(), format!(r"C:\x.exe: {gone}"));
    assert_eq!(e.why(), Some(("missing", r"C:\x.exe".to_string())));
    let elevated = std::io::Error::from_raw_os_error(740);
    assert!(matches!(
        LaunchError::os("CreateProcess failed".into(), &elevated),
        LaunchError::Elevation(_)
    ));
    let denied = std::io::Error::from_raw_os_error(5);
    let e = LaunchError::os(format!("CreateProcess failed: {denied}"), &denied);
    assert_eq!(e.why(), Some(("os", denied.to_string())));
    assert_eq!(
        LaunchError::Room("PP1-x".into()).to_string(),
        r#""PP1-x" isn't a room code (peerparty --new-room makes one)"#
    );
    assert_eq!(
        LaunchError::Machine(0xaa64).to_string(),
        "unsupported machine type 0xaa64"
    );
    assert_eq!(LaunchError::from("no -p").why(), None);
    assert_eq!(
        Exited(Some(0xC000_0135)).why(),
        Some(("exit_dll", "0xC0000135".to_string()))
    );
    assert_eq!(
        Exited(Some(1)).why(),
        Some(("exit", "0x00000001".to_string()))
    );
    assert_eq!(
        (
            Exited(Some(0)).why(),
            Exited(None).why(),
            Exited(None).code()
        ),
        (None, None, 1)
    );
    assert_eq!(
        why_line("os", "two\tparts\r\n"),
        "peerparty-why: os\ttwo parts  "
    );
}

/// The game's environment: values already there win over the settings', removals
/// take a variable away, and on Windows a name matches in any case.
#[test]
fn the_childs_environment_is_its_own() {
    let mut e = ChildEnv::default();
    // PATH is always set where tests run: a default doesn't replace it.
    let path = env::var_os("PATH").unwrap();
    e.set_default("PATH", "nope");
    assert_eq!(e.get("PATH"), Some(path.clone()));
    e.set("PEERPARTY_TEST_CHILD_ENV", "1");
    e.set_default("PEERPARTY_TEST_CHILD_ENV", "2");
    assert_eq!(e.get("PEERPARTY_TEST_CHILD_ENV"), Some("1".into()));
    assert!(
        env::var_os("PEERPARTY_TEST_CHILD_ENV").is_none(),
        "this process's own environment is untouched"
    );
    e.remove("PATH");
    assert!(!e.is_set("PATH"));
    let vars = e.vars();
    assert!(
        vars.iter()
            .any(|(k, v)| k == "PEERPARTY_TEST_CHILD_ENV" && v == "1")
    );
    assert!(!vars.iter().any(|(k, _)| k.eq_ignore_ascii_case("PATH")));
    if cfg!(windows) {
        assert_eq!(e.get("peerparty_test_child_env"), Some("1".into()));
    }
    #[cfg(windows)]
    {
        let block = e.block();
        assert_eq!(&block[block.len() - 2..], [0, 0]);
        let text = String::from_utf16_lossy(&block);
        assert!(text.contains("PEERPARTY_TEST_CHILD_ENV=1\0"));
    }
}

/// `--set screen.<id>=off` and the game page's switches reach the hook as
/// `PEERPARTY_SCREEN_OFF`, on top of the environment's own, with Official Servers too.
#[test]
fn screen_methods_turned_off_reach_the_hook() {
    let mut game = store::GameOptions::default();
    set_screen_method(&mut game, "guess", "off").unwrap();
    set_screen_method(&mut game, "frame_fit", "0").unwrap();
    assert!(set_screen_method(&mut game, "nonsense", "off").is_err());
    assert!(set_screen_method(&mut game, "guess", "maybe").is_err());
    assert_eq!(
        game.screen_off,
        vec!["guess".to_string(), "frame_fit".to_string()]
    );
    set_screen_method(&mut game, "guess", "on").unwrap();
    assert_eq!(game.screen_off, vec!["frame_fit".to_string()]);
    let get = |e: &ChildEnv| {
        e.get(penv::SCREEN_OFF)
            .map(|v| v.to_string_lossy().into_owned())
    };
    let mut e = ChildEnv::default();
    e.set(penv::SCREEN_OFF, "dpi");
    settings_env(&mut e, &Prefs::default(), &game).unwrap();
    assert_eq!(get(&e).as_deref(), Some("dpi,frame_fit"));
    game.official_servers = true;
    let mut e = ChildEnv::default();
    settings_env(&mut e, &Prefs::default(), &game).unwrap();
    assert_eq!(get(&e).as_deref(), Some("frame_fit"));
    set_screen_method(&mut game, "all", "off").unwrap();
    assert_eq!(
        game.screen_off.len(),
        peerparty_protocol::catalog::SCREEN_METHODS.len()
    );
    let mut none = store::GameOptions::default();
    none.screen_off.clear();
    let mut e = ChildEnv::default();
    settings_env(&mut e, &Prefs::default(), &none).unwrap();
    assert!(!e.is_set(penv::SCREEN_OFF));
}

/// Official Servers: every networking layer off and every service official, whatever
/// the game's Advanced says, no internet play or voice, the game's own local parts
/// still off; PeerParty Network leaves the game's Advanced as it is.
#[test]
fn official_servers_turn_peerpartys_networking_off() {
    let prefs = Prefs {
        room: "not a room code".into(),
        public: true,
        voice: true,
        public_voice: true,
        ..Prefs::default()
    };
    let mut game = store::GameOptions {
        skip: vec!["present".into()],
        ..Default::default()
    };
    game.modes.insert("photon".into(), "lan".into());
    game.official_servers = true;
    let mut e = ChildEnv::default();
    settings_env(&mut e, &prefs, &game)
        .expect("a bad room code doesn't matter with Official Servers");
    let get = |e: &ChildEnv, k: &str| e.get(k).map(|v| v.to_string_lossy().into_owned());
    assert_eq!(get(&e, penv::NETWORK).as_deref(), Some("official"));
    let skip = get(&e, penv::SKIP).unwrap_or_default();
    for id in [
        "present", "steam", "eos", "photon", "ipfwd", "dns", "invite", "curl", "swap", "steamown",
        "xboxlive",
    ] {
        assert!(penv::list_contains_ci(&skip, id), "{id} in {skip}");
    }
    assert!(
        !penv::list_contains_ci(&skip, "padblock"),
        "a local part stays on"
    );
    for (sdk, _, _) in store::sdk_modes() {
        assert_eq!(
            get(&e, &penv::mode_env_key(sdk)).as_deref(),
            Some("official"),
            "{sdk}"
        );
    }
    assert_eq!(get(&e, penv::VOICE).as_deref(), Some("0"));
    assert!(!e.is_set(penv::ROOM) && !e.is_set(penv::PUBLIC));
    // PeerParty Network: the game's own choices.
    game.official_servers = false;
    let prefs = Prefs {
        voice: true,
        ..Prefs::default()
    };
    let mut e = ChildEnv::default();
    settings_env(&mut e, &prefs, &game).unwrap();
    assert!(!official_servers(&e, &game));
    assert_eq!(
        get(&e, &penv::mode_env_key("photon")).as_deref(),
        Some("lan")
    );
    assert_eq!(get(&e, penv::SKIP).as_deref(), Some("present"));
    // A .bat's own PEERPARTY_NETWORK=official counts too.
    let mut e = ChildEnv::default();
    e.set(penv::NETWORK, "Official");
    assert!(official_servers(&e, &game));
}

#[test]
fn default_player_name_falls_back_to_host_user_on_unix() {
    assert_eq!(
        resolved_default_name("Alice", "deck", true).as_deref(),
        Some("Alice")
    );
    assert_eq!(
        resolved_default_name("  Alice  ", "deck", false).as_deref(),
        Some("Alice")
    );
    assert_eq!(
        resolved_default_name("", "deck", true).as_deref(),
        Some("deck")
    );
    assert_eq!(
        resolved_default_name("   ", "deck", true).as_deref(),
        Some("deck")
    );
    assert_eq!(resolved_default_name("", "", true), None);
    assert_eq!(resolved_default_name("", "deck", false), None);

    // Explicit PEERPARTY_NAME in the environment still takes precedence via set_default.
    let mut e = ChildEnv::default();
    e.set(penv::NAME, "CustomEnv");
    settings_env(&mut e, &Prefs::default(), &store::GameOptions::default()).unwrap();
    assert_eq!(
        e.get(penv::NAME)
            .map(|v| v.to_string_lossy().into_owned())
            .as_deref(),
        Some("CustomEnv")
    );
}

#[test]
fn split_screen_layouts_by_name() {
    assert_eq!(
        SplitScreen::layout_named("Vertical"),
        Some(LayoutPreset::Vertical)
    );
    assert_eq!(
        SplitScreen::layout_named("top2"),
        Some(LayoutPreset::TopTwo)
    );
    assert_eq!(
        SplitScreen::layout_named("1+2"),
        Some(LayoutPreset::BottomTwo)
    );
    assert_eq!(
        SplitScreen::layout_named("grid"),
        Some(LayoutPreset::Grid2x2)
    );
    assert_eq!(SplitScreen::layout_named("diagonal"), None);
    assert_eq!(
        SplitScreen::default(),
        SplitScreen {
            instances: 2,
            layout: LayoutPreset::Horizontal,
            inputs: Vec::new(),
            no_kbm: false,
            names: Vec::new(),
            monitor: None,
            stagger: StaggerMode::Smart,
            no_sync: false,
            render_scale: 100,
            no_upscale: false,
            fps: FpsCap::Display,
            no_vram_budget: false,
            no_cpu_balance: false,
            audio_per_display: false,
            audio_outputs: Vec::new(),
            companion: false,
        }
    );
    assert_eq!(FpsCap::parse("0"), Some(FpsCap::Display));
    assert_eq!(FpsCap::parse("1/2"), Some(FpsCap::Divisor(2)));
    assert_eq!(FpsCap::parse("half"), Some(FpsCap::Divisor(2)));
    assert_eq!(FpsCap::parse("1/3"), Some(FpsCap::Divisor(3)));
    assert_eq!(FpsCap::parse("third"), Some(FpsCap::Divisor(3)));
    assert_eq!(FpsCap::parse("60"), Some(FpsCap::Fixed(60)));
    assert_eq!(FpsCap::parse("1/4"), None);
    assert_eq!(
        (
            FpsCap::Display.sync_divisor(),
            FpsCap::Divisor(2).sync_divisor(),
            FpsCap::Divisor(3).sync_divisor(),
            FpsCap::Fixed(60).sync_divisor()
        ),
        (1, 2, 3, 1)
    );
    assert_eq!(serde_json::to_string(&FpsCap::Display).unwrap(), "0");
    assert_eq!(serde_json::to_string(&FpsCap::Fixed(60)).unwrap(), "60");
    assert_eq!(
        serde_json::to_string(&FpsCap::Divisor(2)).unwrap(),
        "\"1/2\""
    );
    assert_eq!(
        serde_json::to_string(&FpsCap::Divisor(3)).unwrap(),
        "\"1/3\""
    );
    assert_eq!(
        serde_json::from_str::<FpsCap>("0").unwrap(),
        FpsCap::Display
    );
    assert_eq!(
        serde_json::from_str::<FpsCap>("60").unwrap(),
        FpsCap::Fixed(60)
    );
    assert_eq!(
        serde_json::from_str::<FpsCap>("\"1/2\"").unwrap(),
        FpsCap::Divisor(2)
    );
    assert_eq!(
        serde_json::from_str::<FpsCap>("\"1/3\"").unwrap(),
        FpsCap::Divisor(3)
    );
}

#[test]
fn prune_logs_keeps_newest_and_leaves_other_files_alone() {
    let dir = env::temp_dir().join(format!("peerparty-prune-logs-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("subdir")).unwrap();
    // Write 5 log files with ascending names (and timestamps/tie-break order) plus a non-log file.
    for i in 1..=5 {
        fs::write(dir.join(format!("game-2026010{i}-000000-{i}.log")), b"log").unwrap();
    }
    fs::write(dir.join("keep.txt"), b"note").unwrap();
    assert_eq!(prune_logs(&dir, 10), 0, "under cap removes nothing");
    assert_eq!(prune_logs(&dir, 2), 3, "removes 3 oldest .log files");
    let mut remaining: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    remaining.sort();
    assert_eq!(
        remaining,
        vec![
            "game-20260104-000000-4.log",
            "game-20260105-000000-5.log",
            "keep.txt",
            "subdir"
        ]
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A start that fails leaves its reason in the log folder, where a start from the
/// launcher window can be looked into later.
#[cfg(windows)]
#[test]
fn a_failed_start_is_logged() {
    let dir = env::temp_dir().join(format!(
        "peerparty-failed-start-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let e = log_failure(
        &dir,
        Path::new(r"C:\Games\Made Up\Made Up.exe"),
        LaunchError::Inject("SuspendThread failed".into()),
    );
    assert!(
        matches!(e, LaunchError::Inject(_)),
        "the error is handed back as it was"
    );
    let logs: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(logs.len(), 1);
    let name = logs[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("Made Up-") && name.ends_with("-peerparty.log"),
        "{name}"
    );
    let text = fs::read_to_string(&logs[0]).unwrap();
    assert!(
        text.contains("didn't start: SuspendThread failed [inject]"),
        "{text}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn launcher_logs_redact_usernames_in_paths() {
    let dir = env::temp_dir().join(format!("peerparty-redact-log-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let exe = if cfg!(windows) {
        Path::new(r"C:\Users\Robin\Games\MadeUp.exe")
    } else {
        Path::new("/home/robin/Games/MadeUp.exe")
    };
    let _ = log_failure(
        &dir,
        exe,
        LaunchError::Inject(r"missing C:\Users\Robin\AppData\Local\peerparty\hook.dll".into()),
    );
    let failure_log = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with("-peerparty.log"))
        .unwrap();
    let text = fs::read_to_string(&failure_log).unwrap();
    assert!(
        !text.contains("Robin") && !text.contains("robin"),
        "username leaked in launcher failure log: {text}"
    );
    if cfg!(windows) {
        assert!(text.contains(r"C:\Users\<user>\Games\MadeUp.exe"), "{text}");
    } else {
        assert!(text.contains("/home/<user>/Games/MadeUp.exe"), "{text}");
    }
    assert!(
        text.contains(r"C:\Users\<user>\AppData\Local\peerparty\hook.dll"),
        "{text}"
    );

    log_exit(
        &dir,
        exe,
        7777,
        r"C:\Users\Robin\starter.exe ended; game went on in /home/alex/game",
    );
    let exit_log = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with("-7777.log"))
        .unwrap();
    let exit_text = fs::read_to_string(&exit_log).unwrap();
    assert!(
        !exit_text.contains("Robin") && !exit_text.contains("alex"),
        "username leaked in exit log: {exit_text}"
    );
    assert!(
        exit_text.contains(r"C:\Users\<user>\starter.exe"),
        "{exit_text}"
    );
    assert!(exit_text.contains("/home/<user>/game"), "{exit_text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn split_screen_inputs_by_name() {
    assert_eq!(
        SplitScreen::inputs_named("kbm,PAD,auto"),
        Some(vec![
            SlotInput::KeyboardMouse,
            SlotInput::Controller,
            SlotInput::Auto
        ])
    );
    assert_eq!(SplitScreen::inputs_named("kbm,wheel"), None);
    let max_pads = vec!["pad"; SplitScreen::MAX_INSTANCES as usize].join(",");
    assert_eq!(
        SplitScreen::inputs_named(&max_pads).map(|v| v.len()),
        Some(SplitScreen::MAX_INSTANCES as usize)
    );
    let too_many = vec!["pad"; SplitScreen::MAX_INSTANCES as usize + 1].join(",");
    assert_eq!(
        SplitScreen::inputs_named(&too_many),
        None,
        "more than a session has"
    );
    let split = SplitScreen {
        inputs: vec![SlotInput::KeyboardMouse],
        ..SplitScreen::default()
    };
    assert_eq!(
        (split.input(0), split.input(1)),
        (SlotInput::KeyboardMouse, SlotInput::Auto)
    );
    assert_eq!(
        SlotInput::KeyboardMouse.assignment(0),
        InputAssignment::KeyboardMouse {
            device_id: ANY_KEYBOARD
        }
    );
    assert_eq!(
        SlotInput::Auto.assignment(2),
        InputAssignment::Controller { index: 2 }
    );
}

/// Players 3..N take their names from Settings unless `--names` gave them one;
/// players 1 and 2 never do (theirs come through the environment).
#[test]
fn players_three_and_four_get_their_saved_names() {
    let mut prefs = Prefs {
        third_name: " Robin ".into(),
        fourth_name: "Kim".into(),
        ..Prefs::default()
    };
    prefs.set_local_name(4, "Sam".into());
    prefs.set_local_name(7, "Alex".into());
    let mut split = SplitScreen {
        instances: 8,
        names: vec!["".into(), "".into(), "".into(), "Lee".into()],
        ..SplitScreen::default()
    };
    split.fill_names(&prefs);
    assert_eq!(
        (
            split.name(0),
            split.name(1),
            split.name(2),
            split.name(3),
            split.name(4),
            split.name(7)
        ),
        (
            None,
            None,
            Some("Robin".into()),
            Some("Lee".into()),
            Some("Sam".into()),
            Some("Alex".into())
        )
    );
    let mut three = SplitScreen {
        instances: 3,
        ..SplitScreen::default()
    };
    three.fill_names(&prefs);
    assert_eq!(
        three.names,
        ["", "", "Robin"],
        "no fourth player, no fourth name"
    );
    let mut two = SplitScreen::default();
    two.fill_names(&prefs);
    assert!(two.names.is_empty());
}

#[test]
fn version_label_falls_back_to_build_sha_for_nightly_and_shallow_builds() {
    assert_eq!(
        format_version_label(
            "2.0.0-beta.1",
            Some("v2.0.0-beta.1-5-gabc1234"),
            "nightly",
            "75af5e5abab6e53a"
        ),
        "2.0.0-beta.1 (v2.0.0-beta.1-5-gabc1234)"
    );
    assert_eq!(
        format_version_label("2.0.0-beta.1", None, "nightly", "75af5e5abab6e53a"),
        "2.0.0-beta.1 (nightly 75af5e5)"
    );
    assert_eq!(
        format_version_label("2.0.0-beta.1", Some("  "), "", "75af5e5abab6e53a"),
        "2.0.0-beta.1 (75af5e5)"
    );
    assert_eq!(
        format_version_label("2.0.0-beta.1", None, "nightly", ""),
        "2.0.0-beta.1 (nightly)"
    );
    assert_eq!(
        format_version_label("2.0.0-beta.1", None, "", ""),
        "2.0.0-beta.1 (no git)"
    );
    assert_eq!(
        format_version_label("2.0.0-beta.1", None, "nightly", "éééé"),
        "2.0.0-beta.1 (nightly)"
    );
    assert_eq!(
        format_version_label("2.0.0-beta.1", None, "", "éééééééé"),
        "2.0.0-beta.1 (ééééééé)"
    );
}

#[test]
fn steam_game_id_mirrors_steam_app_id_when_unset() {
    let mut e = ChildEnv::default();
    e.remove("SteamGameId");
    e.set("SteamAppId", "12345");
    apply_steam_env(&mut e, false, None);
    assert_eq!(e.get("SteamAppId"), Some("12345".into()));
    assert_eq!(e.get("SteamGameId"), Some("12345".into()));
}

#[test]
fn steam_game_id_preserved_when_already_set() {
    let mut e = ChildEnv::default();
    e.set("SteamAppId", "12345");
    e.set("SteamGameId", "67890");
    apply_steam_env(&mut e, false, None);
    assert_eq!(e.get("SteamAppId"), Some("12345".into()));
    assert_eq!(e.get("SteamGameId"), Some("67890".into()));
}

#[test]
fn steam_app_and_game_id_set_when_resolved() {
    let mut e = ChildEnv::default();
    e.remove("SteamAppId");
    e.remove("SteamGameId");
    apply_steam_env(&mut e, false, Some("54321"));
    assert_eq!(e.get("SteamAppId"), Some("54321".into()));
    assert_eq!(e.get("SteamGameId"), Some("54321".into()));
}

#[test]
fn steam_env_untouched_for_packaged_runs() {
    let mut e = ChildEnv::default();
    e.remove("SteamGameId");
    e.set("SteamAppId", "12345");
    apply_steam_env(&mut e, true, None);
    assert_eq!(e.get("SteamAppId"), Some("12345".into()));
    assert_eq!(e.get("SteamGameId"), None);
}

#[test]
fn steam_game_id_not_mirrored_when_steam_app_id_is_zero() {
    for zero in ["0", " 0 ", "00"] {
        let mut e = ChildEnv::default();
        e.remove("SteamGameId");
        e.set("SteamAppId", zero);
        apply_steam_env(&mut e, false, Some("54321"));
        assert_eq!(e.get("SteamAppId"), Some(zero.into()));
        assert_eq!(e.get("SteamGameId"), None);
    }
}

#[test]
fn steam_env_ignores_empty_or_whitespace_steam_app_id() {
    for blank in ["", "   "] {
        let mut e = ChildEnv::default();
        e.remove("SteamGameId");
        e.set("SteamAppId", blank);
        apply_steam_env(&mut e, false, None);
        assert_eq!(e.get("SteamGameId"), None);

        apply_steam_env(&mut e, false, Some("54321"));
        assert_eq!(e.get("SteamAppId"), Some("54321".into()));
        assert_eq!(e.get("SteamGameId"), Some("54321".into()));
    }
}

#[test]
fn steam_game_id_mirrors_trimmed_app_id_over_empty_or_whitespace() {
    for blank in ["", "  "] {
        let mut e = ChildEnv::default();
        e.set("SteamAppId", "  12345  ");
        e.set("SteamGameId", blank);
        apply_steam_env(&mut e, false, None);
        assert_eq!(e.get("SteamGameId"), Some("12345".into()));
    }
}

#[test]
fn solo_compositor_set_takes_on_and_off_and_refuses_the_rest() {
    let mut g = store::GameOptions::default();
    set_solo_compositor(&mut g, "on").unwrap();
    assert!(g.solo_compositor);
    assert!(set_solo_compositor(&mut g, "maybe").is_err());
    assert!(g.solo_compositor);
    set_solo_compositor(&mut g, "0").unwrap();
    assert!(!g.solo_compositor);
    assert!(set_solo_compositor(&mut g, "").is_err());
    assert!(!g.solo_compositor);
}

#[cfg(windows)]
#[test]
fn solo_compositor_makes_a_lone_start_a_session_of_one() {
    let on: store::GameOptions = serde_json::from_str(
        r#"{"solo_compositor": true, "split_no_sync": true, "split_fps": 60,
        "split_render_scale": 75, "split_no_upscale": true, "split_layout": "vertical",
        "split_inputs": ["kbm"], "split_no_kbm": true, "split_monitor": 2}"#,
    )
    .unwrap();
    let want = SplitScreen {
        instances: 1,
        stagger: StaggerMode::Fixed(0),
        no_sync: true,
        fps: FpsCap::Fixed(60),
        render_scale: 75,
        no_upscale: true,
        ..SplitScreen::default()
    };
    assert_eq!(solo_session(&on, true, false, Some(2)), Some(want));

    let off = store::GameOptions::default();
    assert_eq!(solo_session(&off, true, false, Some(0)), None, "off");
    assert_eq!(
        solo_session(&on, false, false, Some(0)),
        None,
        "split screen"
    );
    assert_eq!(solo_session(&on, true, true, Some(0)), None, "packaged");
    assert_eq!(solo_session(&on, true, false, None), None, "in use");
}

#[cfg(not(windows))]
#[test]
fn solo_compositor_is_off_outside_windows() {
    let on = store::GameOptions {
        solo_compositor: true,
        ..Default::default()
    };
    assert_eq!(solo_session(&on, true, false, Some(0)), None);
}

#[test]
fn apply_solo_name_sets_third_and_later_slots_without_overwriting_existing() {
    use peerparty_protocol::session::{InstanceId, InstanceSpec};
    let prefs = Prefs {
        third_name: "Robin".into(),
        fourth_name: "Kim".into(),
        ..Prefs::default()
    };

    // Players 1 and 2 use PEERPARTY_NAME / PEERPARTY_OTHER_NAME.
    for slot in [0, 1] {
        let mut env = ChildEnv::default();
        env.remove(penv::INSTANCE);
        apply_solo_name(&mut env, &prefs, slot);
        assert!(env.get(penv::INSTANCE).is_none());
    }

    // Player 3+ without PEERPARTY_INSTANCE gets its Settings name.
    let mut env = ChildEnv::default();
    env.remove(penv::INSTANCE);
    apply_solo_name(&mut env, &prefs, 2);
    let parsed = env
        .get(penv::INSTANCE)
        .and_then(|raw| peerparty_protocol::json::Json::parse(&raw.to_string_lossy()))
        .and_then(|json| InstanceSpec::from_json(&json));
    assert_eq!(parsed.as_ref().map(|s| s.slot), Some(2));
    assert_eq!(
        parsed.as_ref().and_then(|s| s.identity_override.as_deref()),
        Some("Robin")
    );

    // An existing name for the same slot is preserved.
    let mut explicit = InstanceSpec::solo(InstanceId(0), 2);
    explicit.identity_override = Some("Sam".into());
    env.set(penv::INSTANCE, explicit.to_json().to_string());
    apply_solo_name(&mut env, &prefs, 2);
    let kept = env
        .get(penv::INSTANCE)
        .and_then(|raw| peerparty_protocol::json::Json::parse(&raw.to_string_lossy()))
        .and_then(|json| InstanceSpec::from_json(&json));
    assert_eq!(
        kept.as_ref().and_then(|s| s.identity_override.as_deref()),
        Some("Sam")
    );

    // A mismatched PEERPARTY_INSTANCE slot does not block populating the active slot's name.
    let mut wrong = InstanceSpec::solo(InstanceId(0), 1);
    wrong.identity_override = Some("Wrong".into());
    env.set(penv::INSTANCE, wrong.to_json().to_string());
    apply_solo_name(&mut env, &prefs, 3);
    let replaced = env
        .get(penv::INSTANCE)
        .and_then(|raw| peerparty_protocol::json::Json::parse(&raw.to_string_lossy()))
        .and_then(|json| InstanceSpec::from_json(&json));
    assert_eq!(replaced.as_ref().map(|s| s.slot), Some(3));
    assert_eq!(
        replaced
            .as_ref()
            .and_then(|s| s.identity_override.as_deref()),
        Some("Kim")
    );
}

/// The copy is the player the launch chose, in the first pane.
#[cfg(windows)]
#[test]
fn solo_compositor_copy_keeps_its_player_and_name() {
    use peerparty_protocol::session::{InstanceId, InstanceSpec};
    let split = SplitScreen {
        instances: 1,
        ..SplitScreen::default()
    };
    for (slot, name) in [(0, None), (2, Some("Sam"))] {
        let mut env = ChildEnv::default();
        env.set(penv::PLAYER_SLOT, slot.to_string());
        env.remove(penv::INSTANCE);
        if let Some(name) = name {
            let mut chosen = InstanceSpec::solo(InstanceId(slot), slot);
            chosen.identity_override = Some(name.into());
            env.set(penv::INSTANCE, chosen.to_json().to_string());
        }
        let spec = crate::backend::windows::launch::copy_spec(&env, &split, 0, 1, false);
        assert_eq!((spec.id.0, spec.slot), (0, slot));
        assert_eq!(spec.identity_override.as_deref(), name);
        assert_eq!(spec.input_assignment, split.input(0).assignment(0));
    }
}

#[test]
fn companion_server_env_sets_dedicated_and_shares_game_and_room() {
    let mut parent = ChildEnv::default();
    parent.set(penv::ROOM, "PP1-ABCD-EFGH");
    parent.set(penv::INTERNET, "1");
    parent.set(penv::INET_RELAY, "relay.example:3479");
    parent.set(penv::LOG_DIR, "/tmp/logs");
    parent.set(penv::PIPE, r"\\.\pipe\pp");
    parent.set(penv::IPC, "127.0.0.1:9999");
    parent.set(penv::MULTI_INSTANCE, "1");
    parent.set(penv::PLAYER_SLOT, "1");
    parent.set(penv::VOICE, "1");
    parent.set(penv::SAVE_WATCH, "1");
    parent.set(penv::PUBLIC, "1");
    parent.set(penv::DXVK, "1");
    parent.set(penv::D3D9ON12, "1");

    let game_exe = Path::new("/games/alpha/MyClient.exe");
    let game = store::GameOptions {
        companion_server: Some("/games/alpha/DedicatedHost.exe".into()),
        ..store::GameOptions::default()
    };

    let comp = companion_server_env(game_exe, &game, &parent, false).expect("companion env");
    let os = std::ffi::OsStr::new;
    assert_eq!(comp.get(penv::DEDICATED).as_deref(), Some(os("1")));
    assert_eq!(comp.get(penv::GAME).as_deref(), Some(os("myclient")));
    assert_eq!(comp.get(penv::ROOM).as_deref(), Some(os("PP1-ABCD-EFGH")));
    assert_eq!(comp.get(penv::INTERNET).as_deref(), Some(os("1")));
    assert_eq!(
        comp.get(penv::INET_RELAY).as_deref(),
        Some(os("relay.example:3479"))
    );
    assert_eq!(comp.get(penv::LOG_DIR).as_deref(), Some(os("/tmp/logs")));
    assert_eq!(comp.get(penv::VOICE).as_deref(), Some(os("0")));
    assert_eq!(comp.get(penv::PIPE), None);
    assert_eq!(comp.get(penv::IPC), None);
    assert_eq!(comp.get(penv::MULTI_INSTANCE), None);
    assert_eq!(comp.get(penv::PLAYER_SLOT), None);
    assert_eq!(comp.get(penv::SAVE_WATCH), None);
    assert_eq!(comp.get(penv::PUBLIC), None);
    assert_eq!(comp.get(penv::DXVK), None);
    assert_eq!(comp.get(penv::D3D9ON12), None);

    // Explicit PEERPARTY_GAME on parent wins over game exe stem (case-insensitive `.exe`).
    let mut with_key = parent.clone();
    with_key.set(penv::GAME, "CustomKey.EXE");
    let comp_key = companion_server_env(game_exe, &game, &with_key, false).expect("companion env");
    assert_eq!(comp_key.get(penv::GAME).as_deref(), Some(os("customkey")));

    // Configured game_key also strips uppercase `.EXE`.
    let mut with_cfg_key = game.clone();
    with_cfg_key.game_key = "MyKey.EXE".into();
    let comp_cfg =
        companion_server_env(game_exe, &with_cfg_key, &parent, false).expect("companion env");
    assert_eq!(comp_cfg.get(penv::GAME).as_deref(), Some(os("mykey")));

    // Skipped for hosted inner launches, official servers, or already-dedicated runs.
    assert!(companion_server_env(game_exe, &game, &parent, true).is_none());
    let mut official = game.clone();
    official.official_servers = true;
    assert!(companion_server_env(game_exe, &official, &parent, false).is_none());
    let mut already_ded = parent.clone();
    already_ded.set(penv::DEDICATED, "1");
    assert!(companion_server_env(game_exe, &game, &already_ded, false).is_none());
}

/// `PEERPARTY_INVITES` already set in the environment wins over `prefs.auto_accept` so
/// `SessionHost::send_settings` does not clobber it on first IPC state, while official
/// servers still force `"ask"`.
#[test]
fn invites_env_syncs_auto_accept_for_session_host() {
    let game = store::GameOptions::default();

    let os = std::ffi::OsStr::new;
    // `PEERPARTY_INVITES=auto` overrides default `prefs.auto_accept = false`.
    let mut prefs = Prefs::default();
    assert!(!prefs.auto_accept);
    let mut env = ChildEnv::default();
    env.set(penv::INVITES, "auto");
    settings_env(&mut env, &prefs, &game).unwrap();
    sync_auto_accept_from_env(&mut prefs, &env);
    assert_eq!(env.get(penv::INVITES).as_deref(), Some(os("auto")));
    assert!(prefs.auto_accept);

    // `PEERPARTY_INVITES=ask` overrides `prefs.auto_accept = true`.
    let mut prefs_on = Prefs {
        auto_accept: true,
        ..Prefs::default()
    };
    let mut env_ask = ChildEnv::default();
    env_ask.set(penv::INVITES, "ask");
    settings_env(&mut env_ask, &prefs_on, &game).unwrap();
    sync_auto_accept_from_env(&mut prefs_on, &env_ask);
    assert_eq!(env_ask.get(penv::INVITES).as_deref(), Some(os("ask")));
    assert!(!prefs_on.auto_accept);

    // Official servers force `"ask"` even when `PEERPARTY_INVITES=auto` is set.
    let official = store::GameOptions {
        official_servers: true,
        ..store::GameOptions::default()
    };
    let mut prefs_off = Prefs {
        auto_accept: true,
        ..Prefs::default()
    };
    let mut env_off = ChildEnv::default();
    env_off.set(penv::INVITES, "auto");
    settings_env(&mut env_off, &prefs_off, &official).unwrap();
    sync_auto_accept_from_env(&mut prefs_off, &env_off);
    assert_eq!(env_off.get(penv::INVITES).as_deref(), Some(os("ask")));
    assert!(!prefs_off.auto_accept);
}

#[path = "tests_env.rs"]
mod tests_env;
