use std::cell::Cell;

use super::adopt::{id_of_key_file, should_guess_earlier, steam_names};
use super::copy::{copy_fresh, copy_newer, remove_any, replace, size_of_tree, worth_copying};
use super::guess::{earlier_candidates, gfwl_candidates, pick_newest};
use super::*;

/// A whole write replaces the file and leaves nothing beside it; one that can't
/// finish leaves the old file as it was.
#[test]
fn a_whole_write_replaces_the_file_in_one_step() {
    let dir = std::env::temp_dir().join(format!("peerparty-write-whole-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("store.json");
    write_whole(&file, b"one").unwrap();
    write_whole(&file, b"two").unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"two");
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, ["store.json"], "nothing left beside it");
    // A file open without delete sharing can't be replaced: the old one stays.
    let held = std::fs::File::open(&file).unwrap();
    let blocked = write_whole(&file, b"three");
    drop(held);
    if blocked.is_err() {
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn pair(ours: &str, from: &str, once: bool) -> Pair {
    Pair {
        ours: ours.into(),
        ours_lower: ours.to_ascii_lowercase(),
        from: from.into(),
        once,
        fallback: false,
    }
}

#[test]
fn finds_the_id_component_and_its_main_twin() {
    let pairs = vec![
        pair("76561202255233024", "76561198000000001", false),
        pair(
            "abcdef0123456789abcdef0123456789",
            "00112233445566778899aabbccddeeff",
            false,
        ),
    ];
    let got = sources_of(
        r"C:\Users\x\AppData\LocalLow\Co\Game\76561202255233024\slot1\save.dat",
        &pairs,
    );
    assert_eq!(
        got,
        vec![(
            r"C:\Users\x\AppData\LocalLow\Co\Game\76561202255233024".into(),
            r"C:\Users\x\AppData\LocalLow\Co\Game\76561198000000001".into(),
            false,
            false
        )]
    );
    let got = sources_of(r"D:\Saves\profile_76561202255233024.sav", &pairs);
    assert_eq!(got[0].1, r"D:\Saves\profile_76561198000000001.sav");
    // Hex ids match whatever their case; ids inside longer numbers don't.
    assert!(!sources_of(r"C:\s\ABCDEF0123456789ABCDEF0123456789\a", &pairs).is_empty());
    assert!(sources_of(r"C:\s\176561202255233024\a", &pairs).is_empty());
    assert!(sources_of(r"C:\s\nothing\here", &pairs).is_empty());
}

#[test]
fn under_steams_account_folder_only_the_games_folder_is_copied() {
    let pairs = vec![pair("2147483714", "4660", true)];
    let got = sources_of(
        r"C:\Steam\userdata\2147483714\123450\remote\save.dat",
        &pairs,
    );
    assert_eq!(got[0].0, r"C:\Steam\userdata\2147483714\123450");
    assert_eq!(got[0].1, r"C:\Steam\userdata\4660\123450");
    // The account folder itself is no save (`worth_copying` turns it down).
    let got = sources_of(r"C:\Steam\userdata\2147483714", &pairs);
    assert!(!worth_copying(&got[0].0, None));
}

#[test]
fn several_sources_for_one_id_in_order() {
    let pairs = vec![pair("222", "111", false), pair("222", "000", false)];
    let got = sources_of(r"C:\s\222\a.sav", &pairs);
    assert_eq!(
        got.iter().map(|g| g.1.as_str()).collect::<Vec<_>>(),
        [r"C:\s\111", r"C:\s\000"]
    );
}

#[test]
fn a_steamid_shows_up_four_ways() {
    let own = 0x0110_0001_8000_0042u64;
    let game = 0x0110_0001_0000_1234u64;
    let names = steam_names(own, game);
    assert!(names.contains(&(own.to_string(), game.to_string())));
    assert!(names.contains(&("2147483714".into(), "4660".into())));
    assert!(names.contains(&("0110000180000042".into(), "0110000100001234".into())));
    assert!(names.contains(&("110000180000042".into(), "110000100001234".into())));
}

#[test]
fn copies_folders_keeping_newer_files() {
    let base = std::env::temp_dir().join(format!("peerparty-saves-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (main, lan) = (base.join("111"), base.join("222"));
    std::fs::create_dir_all(main.join("sub")).unwrap();
    std::fs::write(main.join("a.sav"), "main").unwrap();
    std::fs::write(main.join("sub").join("b.sav"), "main").unwrap();
    assert_eq!(copy_newer(&main, &lan).unwrap(), 2);
    assert_eq!(
        std::fs::read_to_string(lan.join("sub").join("b.sav")).unwrap(),
        "main"
    );
    // A file the LAN copy wrote since is newer and stays.
    let main_mtime = std::fs::metadata(main.join("a.sav"))
        .unwrap()
        .modified()
        .unwrap();
    std::fs::write(lan.join("a.sav"), "lan").unwrap();
    std::fs::File::options()
        .write(true)
        .open(lan.join("a.sav"))
        .unwrap()
        .set_modified(main_mtime + std::time::Duration::from_secs(2))
        .unwrap();
    assert_eq!(copy_newer(&main, &lan).unwrap(), 0);
    assert_eq!(std::fs::read_to_string(lan.join("a.sav")).unwrap(), "lan");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_junction_inside_a_save_is_not_followed() {
    use std::os::windows::process::CommandExt;
    let base = std::env::temp_dir().join(format!("peerparty-junction-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (main, lan) = (base.join("111"), base.join("222"));
    std::fs::create_dir_all(&main).unwrap();
    std::fs::write(main.join("a.sav"), "main").unwrap();
    // A junction back up to the save itself: followed, the copy would never end.
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(main.join("loop"))
        .arg(&main)
        .creation_flags(0x0800_0000)
        .output()
        .unwrap();
    assert!(made.status.success(), "mklink /J: {made:?}");
    assert!(size_of_tree(&main, MAX_COPY) < 100);
    assert_eq!(copy_newer(&main, &lan).unwrap(), 1);
    assert!(!lan.join("loop").exists());
    remove_any(&main.join("loop")).unwrap();
    assert!(
        main.join("a.sav").exists(),
        "removing the junction leaves what it pointed to"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_fresh_copy_leaves_nothing_half_done_and_the_original_alone() {
    let base = std::env::temp_dir().join(format!("peerparty-fresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (old, new) = (base.join("4660"), base.join("2147483714"));
    std::fs::create_dir_all(old.join("sub")).unwrap();
    std::fs::write(old.join("a.sav"), "old").unwrap();
    std::fs::write(old.join("sub").join("b.sav"), "old").unwrap();
    // Left over from a copy cut short.
    std::fs::create_dir_all(base.join("2147483714.peerparty-copy")).unwrap();
    assert_eq!(copy_fresh(&old, &new).unwrap(), 2);
    assert!(!base.join("2147483714.peerparty-copy").exists());
    assert_eq!(
        std::fs::read_to_string(new.join("sub").join("b.sav")).unwrap(),
        "old"
    );
    std::fs::write(new.join("a.sav"), "new").unwrap();
    assert_eq!(std::fs::read_to_string(old.join("a.sav")).unwrap(), "old");
    // A file save, too.
    std::fs::write(base.join("4660_save.dat"), "old").unwrap();
    assert_eq!(
        copy_fresh(
            &base.join("4660_save.dat"),
            &base.join("2147483714_save.dat")
        )
        .unwrap(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(base.join("2147483714_save.dat")).unwrap(),
        "old"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// `--copy-saves` makes the second copy's save a copy of all of the first's: what it
/// had is moved aside whole, never merged file by file (a fresh save written since
/// would otherwise win over the real progress, file by file). Three backups are kept.
#[test]
fn copy_saves_replaces_the_save_whole_and_keeps_backups() {
    let base = std::env::temp_dir().join(format!("peerparty-replace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (main, lan) = (base.join("111"), base.join("222"));
    std::fs::create_dir_all(main.join("sub")).unwrap();
    std::fs::write(main.join("a.sav"), "main").unwrap();
    std::fs::write(main.join("sub").join("b.sav"), "main").unwrap();
    // Nothing there yet: a plain copy, no backup.
    assert_eq!(replace(&main, &lan).unwrap(), (2, None));
    // The second copy's own save, written after the first's: still replaced.
    let main_mtime = std::fs::metadata(main.join("a.sav"))
        .unwrap()
        .modified()
        .unwrap();
    std::fs::write(lan.join("a.sav"), "lan").unwrap();
    std::fs::File::options()
        .write(true)
        .open(lan.join("a.sav"))
        .unwrap()
        .set_modified(main_mtime + std::time::Duration::from_secs(2))
        .unwrap();
    std::fs::write(lan.join("c.sav"), "lan only").unwrap();
    let (n, backup) = replace(&main, &lan).unwrap();
    assert_eq!(
        (n, backup.as_deref()),
        (2, Some(base.join("222.peerparty-before").as_path()))
    );
    assert_eq!(std::fs::read_to_string(lan.join("a.sav")).unwrap(), "main");
    assert!(
        !lan.join("c.sav").exists(),
        "nothing of the old save is mixed in"
    );
    assert_eq!(
        std::fs::read_to_string(base.join("222.peerparty-before").join("c.sav")).unwrap(),
        "lan only"
    );
    assert_eq!(
        std::fs::read_to_string(base.join("222.peerparty-before").join("a.sav")).unwrap(),
        "lan"
    );
    // Each run moves the backups along: -2, -3, and the oldest goes.
    for run in 0..3 {
        std::fs::write(lan.join("run.txt"), format!("{run}")).unwrap();
        replace(&main, &lan).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(base.join("222.peerparty-before").join("run.txt")).unwrap(),
        "2"
    );
    assert_eq!(
        std::fs::read_to_string(base.join("222.peerparty-before-2").join("run.txt")).unwrap(),
        "1"
    );
    assert_eq!(
        std::fs::read_to_string(base.join("222.peerparty-before-3").join("run.txt")).unwrap(),
        "0"
    );
    assert!(!base.join("222.peerparty-before-4").exists());
    assert_eq!(
        std::fs::read_to_string(main.join("a.sav")).unwrap(),
        "main",
        "the first copy's save is only read"
    );
    // A save that is one file, too.
    std::fs::write(base.join("111_save.dat"), "main").unwrap();
    std::fs::write(base.join("222_save.dat"), "lan").unwrap();
    replace(&base.join("111_save.dat"), &base.join("222_save.dat")).unwrap();
    assert_eq!(
        std::fs::read_to_string(base.join("222_save.dat")).unwrap(),
        "main"
    );
    assert_eq!(
        std::fs::read_to_string(base.join("222_save.dat.peerparty-before")).unwrap(),
        "lan"
    );
    // A source that can't be copied leaves the save where it was.
    std::fs::write(lan.join("keep.txt"), "kept").unwrap();
    assert!(replace(&base.join("missing"), &lan).is_err());
    assert_eq!(
        std::fs::read_to_string(lan.join("keep.txt")).unwrap(),
        "kept"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// A SteamID of its own starts from the save under an earlier one of its own when
/// there is one, else steam_api's; and never over a save already there.
#[test]
fn an_earlier_own_steamid_comes_before_steam_apis() {
    let own = crate::steam::ids::lan_steam_id(peerparty_core::PeerId([0xa1; 16]));
    let old = crate::steam::ids::lan_steam_id(peerparty_core::PeerId([0x10; 16]));
    let game = 76561197960270388u64;
    let mut pairs = Vec::new();
    for (ours, from) in steam_names(own, old) {
        pairs.push(pair(&ours, &from, true));
    }
    for (ours, from) in steam_names(own, game) {
        pairs.push(Pair {
            fallback: true,
            ..pair(&ours, &from, true)
        });
    }
    let base = std::env::temp_dir().join(format!("peerparty-earlier-{}", std::process::id()));
    let path = base.join((own as u32).to_string()).join("save.bin");
    let got = sources_of(&path.to_string_lossy(), &pairs);
    let sources: Vec<_> = got.iter().map(|g| g.1.clone()).collect();
    assert_eq!(
        sources,
        [
            base.join((old as u32).to_string())
                .to_string_lossy()
                .into_owned(),
            base.join((game as u32).to_string())
                .to_string_lossy()
                .into_owned()
        ],
        "the earlier own id's first"
    );
    assert!(
        got.iter().all(|g| g.2),
        "once only: an existing save for the new id is never touched"
    );
    assert_eq!(
        got.iter().map(|g| g.3).collect::<Vec<_>>(),
        [false, true],
        "steam_api's is the fallback"
    );
}

/// With no earlier SteamID listed, the save beside the new one under another
/// PeerParty SteamID is taken: the one with the newest file when there are several.
/// steam_api's, this PC's slots' now, real accounts' and empty ones never are.
#[test]
fn an_unlisted_earlier_steamid_is_the_newest_neighbour() {
    use std::time::{Duration, SystemTime};
    let base = std::env::temp_dir().join(format!("peerparty-guess-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let own = crate::steam::ids::lan_steam_id(peerparty_core::PeerId([0xa1; 16]));
    let slot1 = crate::steam::ids::lan_steam_id(peerparty_core::PeerId([0x2b; 16]));
    let game = 76561197960270388u64;
    let at = |days: u64| SystemTime::now() - Duration::from_secs(days * 86_400);
    let save = |name: &str, when: Option<SystemTime>| {
        let d = base.join(name);
        std::fs::create_dir_all(&d).unwrap();
        if let Some(when) = when {
            let f = std::fs::File::create(d.join("save.bin")).unwrap();
            f.set_modified(when).unwrap();
        }
    };
    let older = crate::steam::ids::lan_steam_id(peerparty_core::PeerId([0x10; 16]));
    let newer = crate::steam::ids::lan_steam_id(peerparty_core::PeerId([0x20; 16]));
    let legacy = crate::steam::ids::legacy_lan_steam_id(peerparty_core::PeerId([0x25; 16]));
    let empty = crate::steam::ids::lan_steam_id(peerparty_core::PeerId([0x30; 16]));
    save(&(older as u32).to_string(), Some(at(20)));
    save(&(newer as u32).to_string(), Some(at(5)));
    save(&(legacy as u32).to_string(), Some(at(10)));
    save(&(empty as u32).to_string(), None);
    // Newer still, and never taken: steam_api's, a slot's now, a real account's.
    save(&(game as u32).to_string(), Some(at(1)));
    save(&(slot1 as u32).to_string(), Some(at(1)));
    save("12345", Some(at(1)));
    save("notanid", Some(at(1)));
    let root = base.join((own as u32).to_string());
    let found = earlier_candidates(&root, own, &[game, slot1]);
    let names: Vec<String> = found
        .iter()
        .map(|c| c.0.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let mut want = vec![
        (older as u32).to_string(),
        (newer as u32).to_string(),
        (legacy as u32).to_string(),
        (empty as u32).to_string(),
    ];
    want.sort();
    assert_eq!(names, want);
    assert_eq!(
        pick_newest(&found),
        Some(base.join((newer as u32).to_string())),
        "the newest files win"
    );
    // The SteamID64 form too, and a lone candidate wins as it is.
    let wide = base.join("wide");
    std::fs::create_dir_all(wide.join(format!("{older}"))).unwrap();
    std::fs::write(wide.join(format!("{older}")).join("a"), "x").unwrap();
    let found = earlier_candidates(&wide.join(own.to_string()), own, &[game]);
    assert_eq!(pick_newest(&found), Some(wide.join(older.to_string())));
    // Only empty ones: none.
    assert_eq!(pick_newest(&[(base.join("x"), None)]), None);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn current_legacy_id_does_not_disable_unlisted_earlier_guessing() {
    let cur_legacy = crate::steam::ids::legacy_lan_steam_id(peerparty_core::PeerId([0xa1; 16]));
    let prev = crate::steam::ids::lan_steam_id(peerparty_core::PeerId([0x10; 16]));
    assert!(should_guess_earlier(&[], Some(cur_legacy)));
    assert!(should_guess_earlier(&[cur_legacy], Some(cur_legacy)));
    assert!(!should_guess_earlier(&[cur_legacy, prev], Some(cur_legacy)));
    assert!(!should_guess_earlier(&[prev], None));
}

#[test]
fn devices_steams_account_folders_and_temp_files_are_not_saves() {
    let temp = Some(r"C:\Users\x\Tmp");
    for ok in [
        r"C:\Users\x\AppData\LocalLow\Co\Game\76561202255233024",
        r"C:\Users\x\AppData\Local\Co\Game\Saved\SaveGames\4660",
        r"D:\Games\Game\Saves\profile_4660.sav",
        r"\\?\C:\Users\x\Saved Games\Co\4660",
        r"\\nas\share\saves\4660",
    ] {
        assert!(worth_copying(ok, temp), "{ok}");
    }
    for not in [
        r"\\.\pipe\peerparty-4660",
        r"\\.\PhysicalDrive0",
        r"\\?\GLOBALROOT\Device\4660",
        r"\\?\pipe\x_4660",
        r"C:\Program Files (x86)\Steam\userdata\4660",
        r"C:\Program Files (x86)\Steam\UserData\4660\",
        r"C:\Users\x\Tmp\4660",
        r"c:/users/x/tmp/game/4660",
    ] {
        assert!(!worth_copying(not, temp), "{not}");
    }
    assert!(
        worth_copying(r"C:\Users\x\Tmp2\4660", temp),
        "only under the temp folder itself"
    );
    assert!(worth_copying(r"C:\Users\x\Tmp\4660", None));
}

/// A second copy's `.peer` file holds its hex peer id: never one of player 1's
/// copied over it (seen in a real two-copy start).
#[test]
fn peerpartys_own_peer_board_and_identity_are_not_saves() {
    for not in [
        r"C:\Users\x\AppData\Local\peerparty\peers\2b905cc8ae6b74b26cba924d66b5139e.peer",
        r"C:\Users\x\AppData\Local\PeerParty\Identity\2b905cc8ae6b74b26cba924d66b5139e",
    ] {
        assert!(!worth_copying(not, None), "{not}");
    }
    // PeerParty's stand-in cloud saves are a player's save like any other.
    assert!(worth_copying(
        r"C:\Users\x\AppData\Local\peerparty\galaxy\game\2b905cc8ae6b74b26cba924d66b5139e",
        None
    ));
    assert!(worth_copying(
        r"C:\Users\x\AppData\Local\Co\peers\2b905cc8ae6b74b26cba924d66b5139e",
        None
    ));
}

/// The first slot's id is read from its key file, as the core makes it from the key.
#[test]
fn the_first_slot_is_its_keys_id() {
    use peerparty_core::inet::public::IdentityKey;
    use peerparty_core::{Identity, PeerId};
    let dir = std::env::temp_dir().join(format!("peerparty-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let me = Identity::claim(&dir);
    assert_eq!(me.slot, 0);
    let text = std::fs::read_to_string(dir.join("slot-0.ed25519")).unwrap();
    assert_eq!(id_of_key_file(&text), Some(me.id));
    let seed = [7u8; 32];
    let hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        id_of_key_file(&format!("{hex}\r\n")),
        Some(PeerId::of_key(&IdentityKey::from_seed(seed).public()))
    );
    for bad in ["", "abc", &hex[..63], &format!("{}zz", &hex[..62])] {
        assert_eq!(id_of_key_file(bad), None, "{bad:?}");
    }
    drop(me);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_tree_is_sized_up_to_the_cap() {
    let base = std::env::temp_dir().join(format!("peerparty-size-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("d")).unwrap();
    std::fs::write(base.join("a"), [0u8; 100]).unwrap();
    std::fs::write(base.join("d").join("b"), [0u8; 50]).unwrap();
    assert_eq!(size_of_tree(&base, 1000), 150);
    assert!(size_of_tree(&base, 10) > 10);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn gfwl_xuid_adoption_picks_newest_sibling_and_excludes_other_slots() {
    use std::time::{Duration, SystemTime};
    let base = std::env::temp_dir().join(format!("peerparty-gfwl-adopt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let own = 0x0009_0000_dc6d_45a1u64;
    let slot1 = 0x0009_0000_2b90_5cc8u64;
    let existing_old = 0xe000_0000_1111_2222u64;
    let existing_new = 0x1000_1000_1000_1000u64;
    let at = |days: u64| SystemTime::now() - Duration::from_secs(days * 86_400);
    let make_dir = |name: &str, when: Option<SystemTime>| {
        let d = base.join(name);
        std::fs::create_dir_all(&d).unwrap();
        if let Some(w) = when {
            let f = std::fs::File::create(d.join("slot.sav")).unwrap();
            f.set_modified(w).unwrap();
        }
    };
    make_dir(&format!("{existing_old:016x}"), Some(at(10)));
    make_dir(&format!("{existing_new:016x}"), Some(at(2)));
    make_dir(&format!("{slot1:016x}"), Some(at(1))); // other slot: must be excluded
    make_dir("Controls", Some(at(0))); // non-hex sibling: must be ignored
    // A newer sibling file with a hex XUID name must not match when a directory is expected.
    std::fs::write(base.join("2000200020002000"), b"file").unwrap();
    std::fs::write(base.join("VideoOptions.xml"), b"<v/>").unwrap();
    std::fs::write(base.join(format!("{existing_new:016x}.achieve")), b"ach").unwrap();
    // A newer sibling directory with `.achieve` suffix must not match when a file is expected.
    make_dir("3000300030003000.achieve", Some(at(0)));

    let root_dir = base.join(format!("{own:016x}"));
    let cands = gfwl_candidates(&root_dir, own, &[slot1, own], Some(true));
    assert_eq!(cands.len(), 2);
    assert_eq!(
        pick_newest(&cands),
        Some(base.join(format!("{existing_new:016x}")))
    );

    let root_ach = base.join(format!("{own:016x}.achieve"));
    let ach_cands = gfwl_candidates(&root_ach, own, &[slot1, own], None);
    assert_eq!(ach_cands.len(), 1);
    assert_eq!(
        pick_newest(&ach_cands),
        Some(base.join(format!("{existing_new:016x}.achieve")))
    );

    // Empty-`from` fallback sentinel must produce empty source string, never the parent dir.
    let pairs = [Pair {
        ours: format!("{own:016x}"),
        ours_lower: format!("{own:016x}"),
        from: String::new(),
        once: true,
        fallback: true,
    }];
    let hits = sources_of(&root_dir.join("slot.sav").to_string_lossy(), &pairs);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].1, "");
    assert!(hits[0].2 && hits[0].3);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn busy_guard_restores_flag_after_unwind() {
    assert!(!BUSY.with(Cell::get));
    let res = std::panic::catch_unwind(|| {
        let _g = Busy::enter();
        assert!(BUSY.with(Cell::get));
        panic!("simulated failure");
    });
    assert!(res.is_err());
    assert!(!BUSY.with(Cell::get));
}

#[test]
fn ansi_rejects_null_low_and_unmapped_pointers() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
    };

    struct GuardedPage(*mut std::ffi::c_void);
    impl Drop for GuardedPage {
        fn drop(&mut self) {
            // SAFETY: `self.0` was returned by `VirtualAlloc` and is released once on drop.
            unsafe {
                VirtualFree(self.0, 0, MEM_RELEASE);
            }
        }
    }

    assert_eq!(ansi(std::ptr::null()), None);
    assert_eq!(ansi(0x1234 as *const u8), None);
    // Probe deterministically unreadable pages instead of hardcoded 0x0001_0000,
    // which is the lowest valid user-mode address and can be mapped on 32-bit Windows.
    // SAFETY: Reserving 4096 bytes with `PAGE_NOACCESS` at a system-chosen address is safe.
    let reserved = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE, PAGE_NOACCESS) };
    assert!(!reserved.is_null(), "VirtualAlloc(MEM_RESERVE) failed");
    let _reserved = GuardedPage(reserved);
    assert_eq!(ansi(reserved.cast()), None);

    // SAFETY: Committing 4096 bytes with `PAGE_NOACCESS` at a system-chosen address is safe.
    let no_access = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_NOACCESS,
        )
    };
    assert!(!no_access.is_null(), "VirtualAlloc(PAGE_NOACCESS) failed");
    let _no_access = GuardedPage(no_access);
    assert_eq!(ansi(no_access.cast()), None);

    assert_eq!(ansi(c"save.dat".as_ptr().cast()), Some("save.dat".into()));
}
