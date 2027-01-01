//! Additional unit tests for `launch` environment sync.

use super::*;

#[test]
fn sync_auto_accept_from_env_handles_unset_case_whitespace_and_values() {
    // Unset PEERPARTY_INVITES leaves prefs.auto_accept untouched in both directions.
    let empty = ChildEnv::default();
    let mut prefs_false = Prefs::default();
    sync_auto_accept_from_env(&mut prefs_false, &empty);
    assert!(!prefs_false.auto_accept);

    let mut prefs_true = Prefs {
        auto_accept: true,
        ..Prefs::default()
    };
    sync_auto_accept_from_env(&mut prefs_true, &empty);
    assert!(prefs_true.auto_accept);

    for val in ["auto", "accept", "on", "1", "lan", "  AUTO  ", "Lan"] {
        let mut env = ChildEnv::default();
        env.set(penv::INVITES, val);
        let mut prefs = Prefs::default();
        sync_auto_accept_from_env(&mut prefs, &env);
        assert!(prefs.auto_accept, "expected true for {val:?}");
    }

    for val in ["ask", "off", "0", "", "prompt"] {
        let mut env = ChildEnv::default();
        env.set(penv::INVITES, val);
        let mut prefs = Prefs {
            auto_accept: true,
            ..Prefs::default()
        };
        sync_auto_accept_from_env(&mut prefs, &env);
        assert!(!prefs.auto_accept, "expected false for {val:?}");
    }
}

#[test]
fn multi_companion_env_assigns_unique_slots_and_labels() {
    let mut parent = ChildEnv::default();
    parent.set(penv::NAME, "Alex");
    parent.set(penv::ROOM, "PP1-WXYZ-1234");
    parent.set(penv::COMPANION_SLOT, "9");

    let game_exe = Path::new("/apps/alpha/MyClient.exe");
    let game = store::GameOptions {
        companion_servers: vec![
            "/apps/alpha/BridgeHelper.exe".into(),
            "/apps/alpha/DedicatedHost.exe".into(),
        ],
        ..store::GameOptions::default()
    };
    let entries: Vec<PathBuf> = game
        .effective_companion_servers()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let os = std::ffi::OsStr::new;

    let env0 = companion_server_env_at(game_exe, &game, &parent, false, 0, &entries[0], &entries)
        .expect("companion 0 env");
    let env1 = companion_server_env_at(game_exe, &game, &parent, false, 1, &entries[1], &entries)
        .expect("companion 1 env");

    assert_eq!(env0.get(penv::COMPANION_SLOT).as_deref(), Some(os("0")));
    assert_eq!(env1.get(penv::COMPANION_SLOT).as_deref(), Some(os("1")));
    assert_eq!(env0.get(penv::GAME).as_deref(), Some(os("myclient")));
    assert_eq!(env1.get(penv::GAME).as_deref(), Some(os("myclient")));
    assert_eq!(env0.get(penv::ROOM).as_deref(), Some(os("PP1-WXYZ-1234")));
    assert_eq!(env1.get(penv::ROOM).as_deref(), Some(os("PP1-WXYZ-1234")));
    assert_eq!(
        env0.get(penv::NAME).as_deref(),
        Some(os("Alex (BridgeHelper)"))
    );
    assert_eq!(
        env1.get(penv::NAME).as_deref(),
        Some(os("Alex (DedicatedHost)"))
    );
    assert_ne!(env0.get(penv::NAME), env1.get(penv::NAME));

    // Out-of-bounds or over-cap indices are rejected.
    assert!(
        companion_server_env_at(game_exe, &game, &parent, false, 2, &entries[0], &entries)
            .is_none()
    );
    assert!(
        companion_server_env_at(
            game_exe,
            &game,
            &parent,
            false,
            store::MAX_COMPANION_SERVERS,
            &entries[0],
            &entries
        )
        .is_none()
    );

    // Duplicate stems and long base names remain unique and within 32 characters.
    let dup_exes = vec![
        PathBuf::from("/one/helper.exe"),
        PathBuf::from("/two/Helper.exe"),
    ];
    let lbl0 = companion_display_label("VeryLongPlayerDisplayNameHere", &dup_exes[0], 0, &dup_exes);
    let lbl1 = companion_display_label("VeryLongPlayerDisplayNameHere", &dup_exes[1], 1, &dup_exes);
    assert_ne!(lbl0, lbl1);
    assert!(lbl0.chars().count() <= 32, "{lbl0}");
    assert!(lbl1.chars().count() <= 32, "{lbl1}");
    assert!(lbl0.ends_with("(helper 1)"), "{lbl0}");
    assert!(lbl1.ends_with("(Helper 2)"), "{lbl1}");
    // Single companion keeps base name unchanged.
    assert_eq!(
        companion_display_label("Alex", &entries[0], 0, &entries[..1]),
        "Alex"
    );
}

#[test]
fn resolve_steam_app_id_prefers_quick_lookup_before_walk() {
    let exe = Path::new("game.exe");
    let mut quick_called = false;
    let mut slow_called = false;
    assert_eq!(
        resolve_steam_app_id(
            true,
            exe,
            None,
            |_| {
                quick_called = true;
                Some("123".to_string())
            },
            |_, _| {
                slow_called = true;
                (Some("456".to_string()), true)
            },
        ),
        (None, false)
    );
    assert!(!quick_called);
    assert!(!slow_called);

    // Quick lookup hit skips the directory walk.
    let mut slow_hit = false;
    assert_eq!(
        resolve_steam_app_id(
            false,
            exe,
            None,
            |_| Some("480".to_string()),
            |_, _| {
                slow_hit = true;
                (None, true)
            },
        ),
        (Some("480".to_string()), false)
    );
    assert!(!slow_hit);

    // Quick lookup miss falls back to the walk and preserves uses_steam.
    assert_eq!(
        resolve_steam_app_id(
            false,
            exe,
            None,
            |_| None,
            |_, _| (Some("730".to_string()), true),
        ),
        (Some("730".to_string()), true)
    );
    assert_eq!(
        resolve_steam_app_id(false, exe, None, |_| None, |_, _| (None, true)),
        (None, true)
    );
}
