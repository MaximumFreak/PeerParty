use super::fs_ops::*;
use super::*;

fn game(base: &Path) -> GameSaves {
    let r = |n: &str| Some(base.join("real").join(n).to_string_lossy().into_owned());
    GameSaves {
        id: format!("test-game-{:08x}", std::process::id()),
        data: base.join("data"),
        roots: Roots {
            local_low: r("LocalLow"),
            local: r("Local"),
            roaming: r("Roaming"),
            documents: r("Documents"),
            saved_games: r("Saved Games"),
            game_dir: r(r"Games\Test Game"),
            extra: Vec::new(),
            shared: vec![base.join("data").to_string_lossy().into_owned()],
        },
        identity: base.join("identity"),
        exe: Some(base.join(r"real\Games\Test Game\testgame.exe")),
    }
}

fn base(name: &str) -> PathBuf {
    let b = std::env::temp_dir().join(format!("peerparty-savemgr-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&b);
    b
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Player 1 to 2, 2 to 1, 2 to 3, and a swap: each destination's own is backed up,
/// player 1's real folder gets player 2's, and saves keyed by an id are renamed.
#[cfg(windows)]
#[test]
fn any_player_to_any_player() {
    let b = base("any");
    let g = game(&b);
    let real = b.join(r"real\LocalLow\Co\Game");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("save.dat"), "p1").unwrap();
    let p1 = peerparty_core::Identity::ensure_slot(&g.identity, 0).unwrap();
    let p2 = peerparty_core::Identity::ensure_slot(&g.identity, 1).unwrap();
    assert_ne!(p1.0, p2.0);
    // A save keyed by player 1's SteamID (the game's account).
    let steam = 76561197960270388u64;
    std::fs::create_dir_all(real.join(steam.to_string())).unwrap();
    std::fs::write(real.join(steam.to_string()).join("slot.sav"), "p1 keyed").unwrap();
    g.add_discovered_folder(&real).unwrap();
    let dir = g.player_dir(0);
    std::fs::write(
        dir.join(layout::DISCOVERED),
        format!(
            "{}\r\nsteamid\t{steam}\r\n",
            read(&dir.join(layout::DISCOVERED)).trim_end()
        ),
    )
    .unwrap();
    // 1 -> 2.
    let r = g.copy(0, 1).unwrap();
    assert_eq!(r.files, 2);
    let mine = layout::sandbox_path(&g.player_dir(1).join("fs"), Zone::LocalLow, r"Co\Game");
    assert_eq!(read(&mine.join("save.dat")), "p1");
    let p2_steam = layout::lan_steam_id(&p2.0);
    assert_eq!(
        read(&mine.join(p2_steam.to_string()).join("slot.sav")),
        "p1 keyed",
        "renamed to player 2's id"
    );
    assert!(!mine.join(steam.to_string()).exists());
    // Player 2 plays; 2 -> 1 puts it in player 1's real folder, keyed back.
    std::fs::write(mine.join("save.dat"), "p2").unwrap();
    let r = g.copy(1, 0).unwrap();
    assert!(r.backup.as_deref().unwrap().contains("before-copy-from-p2"));
    assert_eq!(read(&real.join("save.dat")), "p2");
    assert_eq!(
        read(&real.join(steam.to_string()).join("slot.sav")),
        "p1 keyed",
        "back under the game's account"
    );
    assert!(!real.join(p2_steam.to_string()).exists());
    let backup = &g.backups(0)[0];
    assert_eq!(
        read(&backup.path.join(r"fs\LocalLow\Co\Game\save.dat")),
        "p1",
        "player 1's own was kept"
    );
    // 2 -> 3, then a swap of 2 and 3, then a restore.
    g.copy(1, 2).unwrap();
    let p3 = layout::sandbox_path(&g.player_dir(2).join("fs"), Zone::LocalLow, r"Co\Game");
    assert_eq!(read(&p3.join("save.dat")), "p2");
    std::fs::write(p3.join("save.dat"), "p3").unwrap();
    g.swap(1, 2).unwrap();
    assert_eq!(read(&mine.join("save.dat")), "p3");
    assert_eq!(read(&p3.join("save.dat")), "p2");
    let id = g.backups(1)[0].id.clone();
    assert!(id.contains("before-swap-with-p3"), "{id}");
    g.restore(1, &id).unwrap();
    assert_eq!(read(&mine.join("save.dat")), "p2", "restored");
    // Reset: fresh, and undoable.
    g.reset(1).unwrap();
    assert!(!g.player_dir(1).join("fs").exists());
    let id = g.backups(1)[0].id.clone();
    g.restore(1, &id).unwrap();
    assert_eq!(read(&mine.join("save.dat")), "p2");
    let _ = p1;
    let _ = std::fs::remove_dir_all(&b);
}

/// Backups keep the newest five; a running game refuses; a copy that can't finish
/// leaves the destination as it was.
#[test]
fn backups_rotate_and_a_running_game_or_a_failed_copy_changes_nothing() {
    let b = base("guards");
    let g = game(&b);
    let real = b.join(r"real\Roaming\Foo");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("a.sav"), "p1").unwrap();
    g.add_discovered_folder(&real).unwrap();
    for _ in 0..7 {
        g.copy(0, 1).unwrap();
    }
    assert_eq!(g.backups(1).len(), KEEP_BACKUPS);
    // Running as player 3: everything waits.
    let lock = g.lock_player(2).unwrap();
    assert!(g.lock_player(2).is_err(), "player 3 is taken");
    assert_eq!(g.running(), [2]);
    assert_eq!(g.copy(0, 1), Err(SaveError::Running(3)));
    drop(lock);
    assert!(g.running().is_empty());
    // A source over the cap: nothing copied, player 2's stays.
    let mine = layout::sandbox_path(&g.player_dir(1).join("fs"), Zone::Roaming, "Foo");
    std::fs::write(mine.join("a.sav"), "p2").unwrap();
    let mut budget = 1;
    assert!(matches!(
        copy_tree(&real, &b.join("x"), &mut budget, "x"),
        Err(SaveError::TooBig { .. })
    ));
    assert_eq!(g.copy(1, 1), Err(SaveError::Same));
    assert_eq!(
        g.copy(0, layout::MAX_PLAYERS),
        Err(SaveError::BadPlayer(layout::MAX_PLAYERS + 1))
    );
    assert_eq!(read(&mine.join("a.sav")), "p2");
    assert!(g.restore(1, r"..\x").is_err());
    let _ = std::fs::remove_dir_all(&b);
}

/// Player 1's folder before the game ran (a Unity game's, from `app.info`), a
/// mod loader's log and cache never counted as saves, and "Open folder" going to the
/// game's folder in LocalLow over a file it wrote in its own folder.
#[cfg(windows)]
#[test]
fn player_ones_folder_is_found_and_shown_first() {
    let b = base("place");
    let g = game(&b);
    let exe = g.exe.clone().unwrap();
    let low = b.join(r"real\LocalLow\Made Up Co\Made Up Game");
    std::fs::create_dir_all(&low).unwrap();
    std::fs::write(low.join("slot0.data"), "x").unwrap();
    assert!(g.discovered().is_empty(), "no app.info: not a Unity game");
    let info = exe.parent().unwrap().join(r"testgame_Data\app.info");
    std::fs::create_dir_all(info.parent().unwrap()).unwrap();
    std::fs::write(&info, "Made Up Co\nMade Up Game").unwrap();
    let found = g.discovered();
    assert!(
        found.contains(&Discovered::Files {
            zone: Zone::LocalLow,
            rel: r"Made Up Co\Made Up Game".into(),
            real: low.to_string_lossy().into_owned()
        }),
        "{found:?}"
    );
    let p1 = &g.inspect()[0];
    assert!(p1.has_saves());
    assert_eq!(p1.folder.as_deref(), Some(low.as_path()));

    // The hook's notes: a loader's config, log and cache first, then the game's folder.
    let dir = g.player_dir(0);
    std::fs::create_dir_all(&dir).unwrap();
    let game_dir = exe.parent().unwrap();
    let mut notes = String::new();
    for rel in [
        r"Loader\config\Loader.cfg",
        r"Loader\LogOutput.log",
        r"Loader\cache\types.dat",
    ] {
        let f = game_dir.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, "x").unwrap();
        notes += &(Discovered::Files {
            zone: Zone::GameDir,
            rel: rel.into(),
            real: f.to_string_lossy().into_owned(),
        }
        .to_line()
            + "\r\n");
    }
    notes += &(Discovered::Files {
        zone: Zone::LocalLow,
        rel: r"Made Up Co\Made Up Game".into(),
        real: low.to_string_lossy().into_owned(),
    }
    .to_line()
        + "\r\n");
    std::fs::write(dir.join(layout::DISCOVERED), notes).unwrap();
    let found = g.discovered();
    assert_eq!(
        found.len(),
        2,
        "the log and cache left out, the guess not doubled: {found:?}"
    );
    assert_eq!(
        g.inspect()[0].folder.as_deref(),
        Some(low.as_path()),
        "LocalLow before the game's folder"
    );

    // Player 2's own copy of that folder is what its "Open folder" shows.
    let mine = layout::sandbox_path(
        &g.player_dir(1).join("fs"),
        Zone::LocalLow,
        r"Made Up Co\Made Up Game",
    );
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("slot0.data"), "y").unwrap();
    assert_eq!(g.inspect()[1].folder.as_deref(), Some(mine.as_path()));
    let _ = std::fs::remove_dir_all(&b);
}

#[cfg(windows)]
#[test]
fn snapshots_list_their_game_folders() {
    let b = base("seeds");
    let fs = b.join("fs");
    for p in [
        r"LocalLow\Co\Game\a.dat",
        r"Roaming\Foo\b.dat",
        r"Documents\My Games\Bar\c.sav",
        r"GameDir\Saves\d.sav",
        r"GameDir\config.ini",
    ] {
        let f = fs.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, "x").unwrap();
    }
    let mut got = seed_entries(&fs);
    got.sort();
    assert_eq!(
        got,
        [
            (Zone::LocalLow, r"Co\Game".to_string()),
            (Zone::Roaming, "Foo".to_string()),
            (Zone::Documents, r"My Games\Bar".to_string()),
            (Zone::GameDir, r"Saves\d.sav".to_string()),
            (Zone::GameDir, "config.ini".to_string()),
        ]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn staging_copy_leftovers_are_ignored() {
    let b = base("staging-leftovers");
    let fs = b.join("fs");
    let real_save = fs.join("GameDir").join("Saves").join("slot1.sav");
    let staged_file = fs
        .join("GameDir")
        .join("Saves")
        .join("slot2.sav.peerparty-copy");
    let staged_dir_file = fs
        .join("LocalLow")
        .join("Co")
        .join("Game.peerparty-copy")
        .join("save.dat");
    for (p, body) in [
        (&real_save, "real"),
        (&staged_file, "partial"),
        (&staged_dir_file, "partial-dir"),
    ] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    assert_eq!(
        seed_entries(&fs),
        vec![(Zone::GameDir, r"Saves\slot1.sav".to_string())]
    );
    let (files, bytes, _) = tree_stats(&fs);
    assert_eq!((files, bytes), (1, 4));
    let copied = b.join("copied");
    assert_eq!(copy_tree(&fs, &copied, &mut { MAX_COPY }, "fs").unwrap(), 1);
    assert!(
        copied
            .join("GameDir")
            .join("Saves")
            .join("slot1.sav")
            .exists()
    );
    assert!(
        !copied
            .join("GameDir")
            .join("Saves")
            .join("slot2.sav.peerparty-copy")
            .exists()
    );
    assert!(
        !copied
            .join("LocalLow")
            .join("Co")
            .join("Game.peerparty-copy")
            .exists()
    );
    let _ = std::fs::remove_dir_all(&b);
}

/// A junction inside a save isn't followed (one back up to the save would never end).
#[test]
#[cfg(windows)]
fn links_inside_saves_are_left_out() {
    use std::os::windows::process::CommandExt;
    let b = base("links");
    let save = b.join("save");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::write(save.join("a.sav"), "x").unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(save.join("loop"))
        .arg(&save)
        .creation_flags(0x0800_0000)
        .output()
        .unwrap();
    assert!(made.status.success());
    let (files, bytes, _) = tree_stats(&save);
    assert_eq!((files, bytes), (1, 1));
    assert_eq!(
        copy_tree(&save, &b.join("copy"), &mut { MAX_COPY }, "x").unwrap(),
        1
    );
    assert!(!b.join(r"copy\loop").exists());
    remove_any(&save.join("loop")).unwrap();
    assert!(save.join("a.sav").exists());
    let _ = std::fs::remove_dir_all(&b);
}

/// Registry keys go into a snapshot and back.
#[cfg(windows)]
#[test]
fn registry_keys_round_trip() {
    let b = base("reg");
    std::fs::create_dir_all(&b).unwrap();
    let key = format!(r"Software\PeerPartyTest{}\Game", std::process::id());
    reg::delete(&key);
    if let Some(k) = peerparty_sys::win_reg::RegKey::create_hkcu(&format!(r"{key}\Sub")) {
        k.set_value(
            "Progress",
            peerparty_sys::win_reg::REG_DWORD,
            &7u32.to_le_bytes(),
        );
    }
    let file = b.join("registry.json");
    assert_eq!(
        reg::export(std::slice::from_ref(&key), "Software\\", &file).unwrap(),
        2
    );
    reg::delete(&key);
    assert!(!reg::exists(&key));
    assert_eq!(reg::import(&file, "Software\\", true).unwrap(), 2);
    assert!(reg::exists(&format!(r"{key}\Sub")));
    reg::delete(key.rsplit_once('\\').unwrap().0);
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn wine_prefix_roots_resolves_proton_steamuser_folders() {
    let b = base("wine-saves");
    let _ = std::fs::remove_dir_all(&b);
    let cd = b.join("compatdata/48000");
    let user = cd.join("pfx/drive_c/users/steamuser");
    std::fs::create_dir_all(user.join("AppData/LocalLow")).unwrap();
    std::fs::create_dir_all(user.join("AppData/Local")).unwrap();
    std::fs::create_dir_all(user.join("AppData/Roaming")).unwrap();
    std::fs::create_dir_all(user.join("Documents")).unwrap();
    std::fs::create_dir_all(user.join("Saved Games")).unwrap();
    // Empty WINEPREFIX must fall back to STEAM_COMPAT_DATA_PATH/pfx rather than CWD.
    let r_empty_pfx = wine_prefix_roots(Some(&cd), Some(Path::new("")), Some("deck"));
    assert!(
        r_empty_pfx
            .local
            .as_deref()
            .is_some_and(|p| p.ends_with("Local"))
    );
    assert_eq!(
        wine_prefix_roots(Some(Path::new("")), Some(Path::new("")), Some("deck")).local,
        None
    );
    let r = wine_prefix_roots(Some(&cd), None, Some("deck"));
    assert!(
        r.local_low
            .as_deref()
            .is_some_and(|p| p.ends_with("LocalLow"))
    );
    assert!(r.local.as_deref().is_some_and(|p| p.ends_with("Local")));
    assert!(r.roaming.as_deref().is_some_and(|p| p.ends_with("Roaming")));
    assert!(
        r.documents
            .as_deref()
            .is_some_and(|p| p.ends_with("Documents"))
    );
    assert!(
        r.saved_games
            .as_deref()
            .is_some_and(|p| p.ends_with("Saved Games"))
    );
    let _ = std::fs::remove_dir_all(&b);
}

/// A restore whose install fails part-way puts the player's previous saves back.
#[test]
fn failed_restore_rolls_back_previous_saves() {
    let b = base("restore-rollback");
    let g = game(&b);
    let mine = layout::sandbox_path(&g.player_dir(1).join("fs"), Zone::Roaming, "Foo");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("live.sav"), "current").unwrap();
    // A backup whose files install fine but whose registry.json is corrupt, failing install() mid-way.
    let bad = g
        .player_dir(1)
        .join(layout::BACKUPS)
        .join("20260101-000000-corrupt");
    let bad_fs = layout::sandbox_path(&bad.join("fs"), Zone::Roaming, "Foo");
    std::fs::create_dir_all(&bad_fs).unwrap();
    std::fs::write(bad_fs.join("live.sav"), "stale").unwrap();
    std::fs::write(bad.join("snapshot.txt"), "player\t2\r\n").unwrap();
    std::fs::write(bad.join("registry.json"), "{not json").unwrap();

    let err = g.restore(1, "20260101-000000-corrupt");
    assert!(
        matches!(err, Err(SaveError::Io(_))),
        "expected Io error from corrupt registry.json, got {err:?}"
    );
    assert_eq!(
        read(&mine.join("live.sav")),
        "current",
        "failed restore must roll back to pre-restore saves"
    );
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn sandbox_registry_dump_unwraps_game_keys_for_player_one() {
    let b = base("reg-unwrap");
    std::fs::create_dir_all(&b).unwrap();
    let file = b.join("registry.json");
    let dump = serde_json::json!({
        "": {
            "values": [],
            "keys": {
                "Co": {
                    "values": [],
                    "keys": {
                        "Game": {
                            "values": [{"name": "Level", "type": 4, "data": "01000000"}],
                            "keys": {}
                        }
                    }
                },
                "SoloGame": {
                    "values": [{"name": "Volume", "type": 4, "data": "05000000"}],
                    "keys": {}
                },
                "Microsoft": {
                    "values": [],
                    "keys": {
                        "Windows": {"values": [], "keys": {}}
                    }
                }
            }
        },
        "\u{0}x": {"values": [], "keys": {}},
        "Microsoft\u{0}x": {"values": [], "keys": {}}
    });
    std::fs::write(&file, serde_json::to_string_pretty(&dump).unwrap()).unwrap();
    let mut keys = reg::imported_keys(&file, "Software\\");
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "Software\\Co\\Game".to_string(),
            "Software\\SoloGame".to_string()
        ]
    );
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn store_entries_skips_nested_children_of_matched_dir() {
    let b = base("store-dedup");
    let mut g = game(&b);
    g.exe = Some(
        b.join("real")
            .join("Games")
            .join("Test Game")
            .join("testgame.exe"),
    );
    let p2 = peerparty_core::Identity::ensure_slot(&g.identity, 1).unwrap();
    let tok = layout::lan_steam_id(&p2.0).to_string();
    let store = g.data.join("eos-storage").join("testgame");
    let matched_dir = store.join(&tok);
    let scope_dir = store.join("scope");
    std::fs::create_dir_all(&matched_dir).unwrap();
    std::fs::create_dir_all(&scope_dir).unwrap();
    std::fs::write(matched_dir.join(format!("{tok}.json")), "{}").unwrap();
    let scoped_file = scope_dir.join(format!("{tok}.json"));
    std::fs::write(&scoped_file, "{}").unwrap();

    let mut paths: Vec<PathBuf> = g.store_entries(1).into_iter().map(|(p, _)| p).collect();
    paths.sort();
    let mut expected = vec![matched_dir, scoped_file];
    expected.sort();
    assert_eq!(paths, expected);
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn staging_returns_unique_paths_per_call() {
    let b = base("staging-unique");
    let g = game(&b);
    let a = g.staging("copy");
    let c = g.staging("copy");
    assert_ne!(a, c);
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn atomic_write_replaces_content_without_leftover_temps() {
    let b = base("atomic-write");
    std::fs::create_dir_all(&b).unwrap();
    let path = b.join("manifest.json");
    atomic_write(&path, b"{\"v\":1}").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"v\":1}");
    atomic_write(&path, b"{\"v\":2}").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"v\":2}");
    let leftovers: Vec<_> = std::fs::read_dir(&b)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "atomic_write left temp files behind");
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn inspect_with_known_reports_discovered_state_and_matches_inspect() {
    let b = base("inspect-with-known");
    let g = game(&b);
    let (empty_players, empty_known) = g.inspect_with_known();
    assert!(!empty_known);
    assert_eq!(empty_players.len(), g.inspect().len());

    let p0 = g.player_dir(0);
    let _ = std::fs::create_dir_all(&p0);
    let _ = std::fs::write(p0.join(layout::DISCOVERED), "steam\t76561198000000001\r\n");
    let (players, known) = g.inspect_with_known();
    assert!(known);
    assert_eq!(players.len(), g.inspect().len());
    let _ = std::fs::remove_dir_all(&b);
}
