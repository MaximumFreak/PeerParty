use std::path::PathBuf;

use peerparty_protocol::saves::Discovered;

use super::*;

/// A folder the game names with a trailing backslash has the same real root as one
/// named without: player 1's saves are copied from where they are.
#[test]
fn a_seed_root_named_with_a_trailing_backslash_is_found() {
    let roots = Roots::default();
    let (rel, seed) = ("Some Game", "Some Game");
    assert_eq!(
        real_root(
            &roots,
            Zone::Local,
            r"C:\Users\p\AppData\Local\Some Game",
            rel,
            seed
        )
        .as_deref(),
        Some(r"C:\Users\p\AppData\Local\Some Game")
    );
    assert_eq!(
        real_root(
            &roots,
            Zone::Local,
            r"C:\Users\p\AppData\Local\Some Game\",
            rel,
            seed
        )
        .as_deref(),
        Some(r"C:\Users\p\AppData\Local\Some Game")
    );
    assert_eq!(
        real_root(
            &roots,
            Zone::Local,
            r"C:\Users\p\AppData\Local\Some Game\\",
            rel,
            seed
        )
        .as_deref(),
        Some(r"C:\Users\p\AppData\Local\Some Game")
    );
    assert_eq!(
        real_root(
            &roots,
            Zone::Local,
            r"C:\Users\p\AppData\Local\Some Game\Saves\slot1.sav",
            r"Some Game\Saves\slot1.sav",
            seed
        )
        .as_deref(),
        Some(r"C:\Users\p\AppData\Local\Some Game")
    );
    assert_eq!(
        real_root(&roots, Zone::Local, "short", "a longer rel", seed),
        None
    );
}

#[test]
fn real_root_resolves_zone_other_extra_paths() {
    let mut extra = vec![r"D:\CustomSaves\".to_string()];
    for i in 1..=10 {
        extra.push(format!(r"E:\Extra{i}"));
    }
    let roots = Roots {
        extra,
        ..Roots::default()
    };
    assert_eq!(
        real_root(
            &roots,
            Zone::Other,
            r"D:\CustomSaves\Profile1\save.dat",
            r"0\Profile1\save.dat",
            r"0\Profile1",
        )
        .as_deref(),
        Some(r"D:\CustomSaves\Profile1")
    );
    assert_eq!(
        real_root(
            &roots,
            Zone::Other,
            r"E:\Extra10\SlotA\world.bin",
            r"10\SlotA\world.bin",
            r"10\SlotA",
        )
        .as_deref(),
        Some(r"E:\Extra10\SlotA")
    );
}

/// A later player's state over folders of a test's own.
pub fn test_state(base: &Path, slot: u32, seed: bool) -> State {
    let r = |n: &str| Some(base.join("real").join(n).to_string_lossy().into_owned());
    let data = base.join("data");
    let roots = Roots {
        local_low: r("LocalLow"),
        local: r("Local"),
        roaming: r("Roaming"),
        documents: r("Documents"),
        saved_games: r("Saved Games"),
        game_dir: r(r"Games\Test Game"),
        extra: Vec::new(),
        shared: vec![data.to_string_lossy().into_owned()],
    };
    let compiled = CompiledRoots::new(&roots);
    State {
        slot,
        roots,
        compiled,
        game: "test-game-00000000".into(),
        player: layout::player_dir(&data, "test-game-00000000", slot),
        fs: layout::fs_dir(&data, "test-game-00000000", slot),
        first: layout::player_dir(&data, "test-game-00000000", 0),
        seed,
    }
}

/// Serializes tests that set the process's save state.
pub static TEST_LOCK: peerparty_core::sync::Mutex<()> = peerparty_core::sync::Mutex::new(());

pub fn install(st: State) {
    crate::saves::lock_sdk(&VFS.seeded, "saves.vfs.seeded").clear();
    VFS.own.write().clear();
    VFS.own_any.store(false, Ordering::Release);
    VFS.whiteouts.write().clear();
    VFS.whiteouts_any.store(false, Ordering::Release);
    crate::saves::lock_sdk(&VFS.noted, "saves.vfs.noted").clear();
    VFS.noted_game_dir.write().clear();
    VFS.noted_game_dir_any.store(false, Ordering::Release);
    crate::saves::lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry").clear();
    let mut state_guard = VFS.state.write();
    *state_guard = Some(Arc::new(st));
    VFS.vfs_active.store(true, Ordering::Release);
}

pub fn uninstall() {
    let mut state_guard = VFS.state.write();
    VFS.vfs_active.store(false, Ordering::Release);
    *state_guard = None;
}

fn base(name: &str) -> PathBuf {
    let b = std::env::temp_dir().join(format!("peerparty-vfs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&b);
    b
}

fn to(r: Route) -> PathBuf {
    match r {
        Route::To(p) => PathBuf::from(p.strip_prefix(r"\\?\").unwrap_or(&p)),
        other => panic!("{other:?}"),
    }
}

/// Windows' data folders: the player's own only, made when it first writes there;
/// player 1's are never read or written.
#[test]
fn data_folders_are_the_players_own() {
    let _g = crate::sys::lock(&TEST_LOCK);
    // The test's own file calls see the disk as it is (the hooks may be in).
    let _quiet = Busy::enter();
    let b = base("zones");
    let real = b.join(r"real\LocalLow\Co\Game");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("data_full_-99.data"), "player 1").unwrap();
    install(test_state(&b, 1, false));
    let p = real
        .join("data_full_-99.data")
        .to_string_lossy()
        .into_owned();
    let read = to(route(&p, Intent::Read));
    assert_eq!(
        read,
        b.join(r"data\saves\test-game-00000000\player-2\fs\LocalLow\Co\Game\data_full_-99.data")
    );
    assert!(!read.exists(), "nothing of player 1's read through");
    assert!(!read.parent().unwrap().exists(), "a read makes no folder");
    let write = to(route(&p, Intent::Create));
    assert!(write.parent().unwrap().is_dir(), "a write's folder is made");
    std::fs::write(&write, "player 2").unwrap();
    assert_eq!(
        std::fs::read_to_string(real.join("data_full_-99.data")).unwrap(),
        "player 1"
    );
    // Shared folders and the zone's root pass through.
    assert_eq!(
        route(&b.join(r"real\LocalLow").to_string_lossy(), Intent::Read),
        Route::Same
    );
    assert_eq!(
        route(
            &b.join(r"real\Local\NVIDIA\x").to_string_lossy(),
            Intent::Create
        ),
        Route::Same
    );
    assert_eq!(
        route(&b.join(r"data\saves\x").to_string_lossy(), Intent::Create),
        Route::Same,
        "its own folder isn't redirected again"
    );
    uninstall();
    let _ = std::fs::remove_dir_all(&b);
}

/// Seeding: a game folder the player has none of starts as a copy of player 1's,
/// once; one it has stays; an older PeerParty's twin is taken over.
#[test]
fn a_new_players_folder_starts_from_player_1s_when_asked() {
    let _g = crate::sys::lock(&TEST_LOCK);
    // The test's own file calls see the disk as it is (the hooks may be in).
    let _quiet = Busy::enter();
    let b = base("seed");
    let real = b.join(r"real\LocalLow\Co\Game");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("save.dat"), "player 1").unwrap();
    install(test_state(&b, 1, true));
    let got = to(route(
        &real.join("save.dat").to_string_lossy(),
        Intent::Read,
    ));
    assert_eq!(std::fs::read_to_string(&got).unwrap(), "player 1");
    std::fs::write(&got, "player 2").unwrap();
    install(test_state(&b, 1, true));
    let again = to(route(
        &real.join("save.dat").to_string_lossy(),
        Intent::Read,
    ));
    assert_eq!(
        std::fs::read_to_string(again).unwrap(),
        "player 2",
        "its own stays"
    );
    // An older build's twin beside player 1's save.
    let docs = b.join(r"real\Documents\My Games\Foo");
    std::fs::create_dir_all(&docs).unwrap();
    let twin = b.join(r"real\Documents\My Games\Foo.peerparty-3");
    std::fs::create_dir_all(&twin).unwrap();
    std::fs::write(twin.join("slot0.sav"), "old player 3").unwrap();
    install(test_state(&b, 2, false));
    let got = to(route(
        &docs.join("slot0.sav").to_string_lossy(),
        Intent::Read,
    ));
    assert_eq!(std::fs::read_to_string(got).unwrap(), "old player 3");
    uninstall();
    let _ = std::fs::remove_dir_all(&b);
}

/// The game's folder: read through until written; a write copies the file in first,
/// a delete hides it; folders of saves aren't read through. The game's files stay.
#[test]
fn the_games_folder_is_copy_on_write() {
    let _g = crate::sys::lock(&TEST_LOCK);
    // The test's own file calls see the disk as it is (the hooks may be in).
    let _quiet = Busy::enter();
    let b = base("gamedir");
    let game = b.join(r"real\Games\Test Game");
    std::fs::create_dir_all(game.join("SteamData")).unwrap();
    std::fs::create_dir_all(game.join("Saves")).unwrap();
    std::fs::write(game.join("data.pak"), "asset").unwrap();
    std::fs::write(game.join("config.ini"), "p1 config").unwrap();
    std::fs::write(game.join(r"SteamData\user_stats.ini"), "p1 stats").unwrap();
    std::fs::write(game.join(r"Saves\slot1.dat"), "p1 save").unwrap();
    install(test_state(&b, 1, false));
    let s = |p: &Path| p.to_string_lossy().into_owned();
    assert_eq!(
        route(&s(&game.join("data.pak")), Intent::Read),
        Route::Same,
        "assets read through"
    );
    let cfg = to(route(&s(&game.join("config.ini")), Intent::Write));
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "p1 config",
        "copied in first"
    );
    std::fs::write(&cfg, "p2 config").unwrap();
    assert_eq!(
        to(route(&s(&game.join("config.ini")), Intent::Read)),
        cfg,
        "read from its own now"
    );
    assert_eq!(
        std::fs::read_to_string(game.join("config.ini")).unwrap(),
        "p1 config"
    );
    // Saves folders: its own or nothing.
    let slot = to(route(&s(&game.join(r"Saves\slot1.dat")), Intent::Read));
    assert!(!slot.exists());
    let stats = to(route(
        &s(&game.join(r"SteamData\user_stats.ini")),
        Intent::Write,
    ));
    assert!(!stats.exists(), "not copied from player 1's");
    // Delete: gone for player 2, kept for player 1, and remembered.
    assert_eq!(
        route(&s(&game.join("data.pak")), Intent::Delete),
        Route::Done
    );
    assert!(game.join("data.pak").exists());
    assert!(!to(route(&s(&game.join("data.pak")), Intent::Read)).exists());
    // Modifying an already-deleted file without creating (e.g. SetFileAttributes or
    // OPEN_EXISTING with write access) must not clear the whiteout or record ownership.
    assert!(!to(route(&s(&game.join("data.pak")), Intent::WriteExisting)).exists());
    assert!(
        std::fs::read_to_string(b.join(r"data\saves\test-game-00000000\player-2\whiteouts.txt"))
            .unwrap()
            .contains("data.pak")
    );
    install(test_state(&b, 1, false));
    load_game_dir_files(&state().unwrap());
    assert!(
        !to(route(&s(&game.join("data.pak")), Intent::Read)).exists(),
        "still gone next run"
    );
    assert_eq!(
        to(route(&s(&game.join("config.ini")), Intent::Read)),
        cfg,
        "its own still found next run"
    );
    // Made anew: the whiteout goes.
    let again = to(route(&s(&game.join("data.pak")), Intent::Create));
    std::fs::write(&again, "p2 pak").unwrap();
    assert_eq!(to(route(&s(&game.join("data.pak")), Intent::Read)), again);
    assert_eq!(
        std::fs::read_to_string(game.join("data.pak")).unwrap(),
        "asset"
    );
    uninstall();
    let _ = std::fs::remove_dir_all(&b);
}

/// Player 1 is never redirected; with watching on, where it writes is noted.
#[test]
fn player_1_is_watched_not_moved() {
    let _g = crate::sys::lock(&TEST_LOCK);
    // The test's own file calls see the disk as it is (the hooks may be in).
    let _quiet = Busy::enter();
    let b = base("watch");
    let real = b.join(r"real\LocalLow\Co\Game");
    std::fs::create_dir_all(&real).unwrap();
    install(test_state(&b, 0, false));
    let p = real.join("save.dat").to_string_lossy().into_owned();
    assert_eq!(route(&p, Intent::Read), Route::Same);
    assert_eq!(route(&p, Intent::Create), Route::Same);
    // Trailing backslash on a directory create must not shift the cut past the zone root.
    let dir_slash = format!("{}\\", real.display());
    assert_eq!(route(&dir_slash, Intent::Create), Route::Same);
    assert_eq!(
        route(
            &b.join(r"real\Games\Test Game\Saves\a.sav")
                .to_string_lossy(),
            Intent::Create
        ),
        Route::Same
    );
    let text =
        std::fs::read_to_string(b.join(r"data\saves\test-game-00000000\player-1\discovered.txt"))
            .unwrap();
    let seen = Discovered::parse_all(&text);
    assert!(
        seen.contains(&Discovered::Files {
            zone: Zone::LocalLow,
            rel: r"Co\Game".into(),
            real: real.to_string_lossy().into_owned()
        }),
        "{text}"
    );
    assert_eq!(
        seen.iter()
            .filter(|d| matches!(
                d,
                Discovered::Files {
                    zone: Zone::LocalLow,
                    ..
                }
            ))
            .count(),
        1,
        "{text}"
    );
    assert!(seen.iter().any(|d| matches!(d, Discovered::Files { zone: Zone::GameDir, rel, .. } if rel == r"Saves\a.sav")), "{text}");
    // A later player doesn't read through to player 1's noted game-folder saves.
    install(test_state(&b, 1, false));
    load_noted();
    let game = b.join(r"real\Games\Test Game");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("progress.bin"), "p1").unwrap();
    assert_eq!(
        route(&game.join("progress.bin").to_string_lossy(), Intent::Read),
        Route::Same
    );
    uninstall();
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn game_dir_tracked_handles_ascii_stack_long_and_unicode_paths() {
    let _g = crate::sys::lock(&TEST_LOCK);
    let _quiet = Busy::enter();
    let b = base("tracked");
    install(test_state(&b, 1, false));
    let long_rel = format!(r"{}\save.dat", "Dir\\".repeat(140));
    let unicode_rel = r"Données\Été.sav";
    {
        let mut own = VFS.own.write();
        own.insert(r"config\settings.ini".into());
        own.insert(long_rel.to_lowercase());
        own.insert(unicode_rel.to_lowercase());
        VFS.own_any.store(true, Ordering::Release);
    }
    assert!(game_dir_tracked(r"CONFIG\Settings.INI", false, true, false));
    assert!(!game_dir_tracked(r"assets\tex.dds", false, true, false));
    assert!(game_dir_tracked(&long_rel, false, true, false));
    assert!(game_dir_tracked(unicode_rel, false, true, false));
    assert!(!game_dir_tracked(
        r"CONFIG\Settings.INI",
        false,
        false,
        false
    ));

    // Verify wide fast path (`route_w`) matches `route` for mixed slashes, `\\?\`, and case.
    let game = b.join(r"real\Games\Test Game");
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let cfg = game
        .join(r"CONFIG\Settings.INI")
        .to_string_lossy()
        .into_owned();
    let cfg_slash = cfg.replace('\\', "/");
    let cfg_ext = format!(r"\\?\{cfg}");
    for variant in [&cfg, &cfg_slash, &cfg_ext] {
        let w = wide(variant);
        assert_eq!(
            // SAFETY: `w` is a live NUL-terminated UTF-16 buffer for the duration of this call.
            unsafe { route_w(w.as_ptr(), Intent::Read) },
            route(variant, Intent::Read),
            "{variant}"
        );
    }
    let miss = game.join(r"assets\tex.dds").to_string_lossy().into_owned();
    let w_miss = wide(&miss);
    assert_eq!(
        // SAFETY: `w_miss` is a live NUL-terminated UTF-16 buffer for the duration of this call.
        unsafe { route_w(w_miss.as_ptr(), Intent::Read) },
        Route::Same
    );
    uninstall();
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn game_dir_copy_up_is_atomic_and_ignores_staging_leftovers() {
    let _g = crate::sys::lock(&TEST_LOCK);
    let _quiet = Busy::enter();
    let b = base("copy-up-atomic");
    let game = b.join(r"real\Games\Test Game");
    std::fs::create_dir_all(&game).unwrap();
    let real_cfg = game.join("settings.ini");
    std::fs::write(&real_cfg, "from-p1").unwrap();

    let st = test_state(&b, 1, false);
    let gd_sandbox = st.fs.join(Zone::GameDir.dir_name());
    std::fs::create_dir_all(&gd_sandbox).unwrap();
    // A leftover staging file from a crash mid-copy-up must not be recorded as owned.
    std::fs::write(gd_sandbox.join("settings.ini.peerparty-copy"), "partial").unwrap();

    install(st);
    assert_eq!(
        route(&real_cfg.to_string_lossy(), Intent::Read),
        Route::Same,
        "leftover staging file must not shadow the real file"
    );
    let Route::To(sandbox_str) = route(&real_cfg.to_string_lossy(), Intent::Write) else {
        panic!("expected copy-up to sandbox");
    };
    assert_eq!(std::fs::read_to_string(&sandbox_str).unwrap(), "from-p1");
    assert!(
        !gd_sandbox.join("settings.ini.peerparty-copy").exists(),
        "staging file should be renamed away after atomic copy-up"
    );

    // If a file already exists in sandbox before `VFS.own` records it, copy-up must
    // preserve the existing sandbox contents rather than clobbering them with `real`.
    let preserved = gd_sandbox.join("already.ini");
    let real_already = game.join("already.ini");
    std::fs::write(&real_already, "stale-p1").unwrap();
    std::fs::write(&preserved, "p2-data").unwrap();
    let Route::To(preserved_str) = route(&real_already.to_string_lossy(), Intent::Write) else {
        panic!("expected redirect to sandbox");
    };
    assert_eq!(std::fs::read_to_string(&preserved_str).unwrap(), "p2-data");

    // A failed copy-up on `WriteExisting` (e.g. source file locked exclusively) must not
    // poison `VFS.own` and hide Player 1's file from subsequent reads.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let locked = game.join("locked.ini");
        std::fs::write(&locked, "locked-p1").unwrap();
        let _exclusive = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .unwrap();
        let Route::To(locked_sandbox) = route(&locked.to_string_lossy(), Intent::WriteExisting)
        else {
            panic!("expected redirect to sandbox");
        };
        assert!(!Path::new(&locked_sandbox).exists());
        assert_eq!(
            route(&locked.to_string_lossy(), Intent::Read),
            Route::Same,
            "failed WriteExisting copy-up must not claim phantom ownership"
        );
    }

    // A leftover read-only staging file must still be replaced cleanly on copy-up.
    let ro_real = game.join("readonly.ini");
    std::fs::write(&ro_real, "ro-p1").unwrap();
    let ro_stage = gd_sandbox.join("readonly.ini.peerparty-copy");
    std::fs::write(&ro_stage, "stale-ro").unwrap();
    let mut perms = std::fs::metadata(&ro_stage).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&ro_stage, perms).unwrap();
    let Route::To(ro_sandbox) = route(&ro_real.to_string_lossy(), Intent::Write) else {
        panic!("expected copy-up over read-only staging leftover");
    };
    assert_eq!(std::fs::read_to_string(&ro_sandbox).unwrap(), "ro-p1");

    uninstall();
    let _ = std::fs::remove_dir_all(&b);
}
