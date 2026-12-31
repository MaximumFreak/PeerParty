use super::*;

fn roots() -> Roots {
    Roots {
        local_low: Some(r"C:\Users\a\AppData\LocalLow".into()),
        local: Some(r"C:\Users\a\AppData\Local".into()),
        roaming: Some(r"C:\Users\a\AppData\Roaming".into()),
        documents: Some(r"D:\Docs".into()),
        saved_games: Some(r"C:\Users\a\Saved Games".into()),
        game_dir: Some(r"D:\Games\Some Game".into()),
        extra: vec![r"E:\MySaves".into()],
        shared: vec![
            r"C:\Users\a\Tmp".into(),
            r"C:\Users\a\AppData\Local\peerparty".into(),
        ],
    }
}

#[test]
fn game_ids_are_stable_and_safe() {
    let a = game_id(r"c:\games\some game\Some Game.exe");
    assert_eq!(
        a,
        game_id("C:/Games/Some Game/some game.EXE"),
        "case and slashes aside"
    );
    assert!(a.starts_with("some-game-"), "{a}");
    assert!(valid_game_id(&a), "{a}");
    assert_ne!(a, game_id(r"d:\other\some game.exe"));
    assert!(valid_game_id(&game_id("")));
    assert!(valid_game_id(&game_id(r"c:\x\---.exe")));
    assert!(valid_game_id(&game_id(r"c:\x\日本語.exe")));
    for bad in [
        "",
        "abc",
        "x-1234567",
        "../x-12345678",
        "A-12345678",
        "x-1234567g",
        "x-1234567A",
        "x-ABCDEF01",
    ] {
        assert!(!valid_game_id(bad), "{bad}");
    }
}

#[test]
fn game_id_edge_case_vectors() {
    for (input, want) in [
        ("", "game-811c9dc5"),
        (r"c:\x\.exe", "game-68da514e"),
        (r"c:\x\  foo   bar  .v2.EXE", "foo-bar-v2-d1c28e2b"),
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaextra.exe",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-1b70bf37",
        ),
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-extra.exe",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-ae3d70c3",
        ),
        (r"c:\x\日本語.exe", "game-3680eb86"),
    ] {
        let got = game_id(input);
        assert_eq!(got, want, "input={input:?}");
        assert!(valid_game_id(&got), "invalid game_id {got:?} for {input:?}");
    }
}

/// Windows' data folders: a game's folder below them is a later player's own; the
/// folders every program shares, and the roots themselves, are nobody's.
#[test]
fn paths_fall_in_their_zones() {
    let r = roots();
    let c = |p: &str| classify(&r, p);
    assert_eq!(
        c(r"C:\Users\a\AppData\LocalLow\Co\Game\data_full_-99.data"),
        Some((Zone::LocalLow, r"Co\Game\data_full_-99.data".into()))
    );
    assert_eq!(
        c(r"\\?\C:\USERS\A\APPDATA\LOCALLOW\Co\Game"),
        Some((Zone::LocalLow, r"Co\Game".into())),
        "long paths and any case"
    );
    assert_eq!(
        c("C:/Users/a/AppData/Local/Foo/Saved/SaveGames/slot1.sav"),
        Some((Zone::Local, r"Foo\Saved\SaveGames\slot1.sav".into()))
    );
    assert_eq!(
        c(r"C:\Users\a\AppData\Roaming\Godot\app_userdata\G\save.tres"),
        Some((Zone::Roaming, r"Godot\app_userdata\G\save.tres".into()))
    );
    assert_eq!(
        c(r"D:\Docs\My Games\Foo\slot0.sav"),
        Some((Zone::Documents, r"My Games\Foo\slot0.sav".into()))
    );
    assert_eq!(
        c(r"C:\Users\a\Saved Games\Foo\profile.bin"),
        Some((Zone::SavedGames, r"Foo\profile.bin".into()))
    );
    assert_eq!(
        c(r"C:\Users\a\AppData\LocalLow\Co\Game\"),
        Some((Zone::LocalLow, r"Co\Game".into())),
        "a trailing slash"
    );
    for shared in [
        r"C:\Users\a\AppData\LocalLow",
        r"C:\Users\a\AppData\Local\NVIDIA\DXCache\x.bin",
        r"C:\Users\a\AppData\Local\D3DSCache\x",
        r"C:\Users\a\Tmp\x.tmp",
        r"C:\Users\a\AppData\Local\peerparty\saves\x",
        r"C:\Users\a\AppData\Roaming\Microsoft\Crypto\x",
        r"C:\Users\a\AppData\LocalLow\Microsoft\CryptnetUrlCache\x",
        r"C:\Users\a\AppData\Local\UnrealEngine\Common\DerivedDataCache\x",
        r"C:\Users\a\AppData\Local\Steam\htmlcache\x",
        r"D:\Docs\My Games",
        r"D:\Docs\My Games\*",
        r"C:\Users\a\AppData\LocalLow\*",
        r"D:\Docs\My Pictures\x.png",
        r"C:\Users\a\NTUSER.DAT",
        r"C:\Windows\System32\kernel32.dll",
        r"\\.\pipe\x",
        r"\\server\share\Saves\x",
    ] {
        assert_eq!(c(shared), None, "{shared}");
    }
    assert_eq!(
        c(r"C:\Users\a\AppData\Local\Microsoftish\x"),
        Some((Zone::Local, r"Microsoftish\x".into())),
        "a whole component only"
    );
}

#[test]
fn the_games_folder_steams_userdata_and_named_folders() {
    let r = roots();
    let c = |p: &str| classify(&r, p);
    assert_eq!(
        c(r"D:\Games\Some Game\SteamData\user_stats.ini"),
        Some((Zone::GameDir, r"SteamData\user_stats.ini".into()))
    );
    assert_eq!(c(r"D:\Games\Some Game"), None, "the folder itself");
    assert_eq!(c(r"D:\Games\Some Gamer\x"), None);
    assert_eq!(
        c(r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\save.dat"),
        Some((Zone::SteamUserdata, r"4660\123450\remote\save.dat".into()))
    );
    assert_eq!(
        c(r"C:\Program Files (x86)\Steam\userdata\4660\config\localconfig.vdf"),
        None,
        "the account's own files"
    );
    assert_eq!(c(r"C:\Program Files (x86)\Steam\userdata\4660"), None);
    assert_eq!(
        c(r"E:\MySaves\slot1.dat"),
        Some((Zone::Other, r"0\slot1.dat".into()))
    );
    assert_eq!(
        real_path(&r, Zone::Other, r"0\slot1.dat").as_deref(),
        Some(r"E:\MySaves\slot1.dat")
    );
    assert_eq!(
        real_path(&r, Zone::LocalLow, r"Co\Game").as_deref(),
        Some(r"C:\Users\a\AppData\LocalLow\Co\Game")
    );
    // POSIX roots (e.g., Wine/Proton prefixes on Linux) must keep leading `/` and `/`
    // separators rather than degrading into relative backslash paths.
    let posix = Roots {
        local_low: Some(
            "/home/deck/.local/share/Steam/steamapps/compatdata/48000/pfx/drive_c/users/steamuser/AppData/LocalLow/"
                .into(),
        ),
        game_dir: Some("/home/deck/games/a/../MyGame".into()),
        extra: vec!["/mnt/saves/custom/".into()],
        ..Roots::default()
    };
    assert_eq!(
        real_path(&posix, Zone::LocalLow, r"Co\Game").as_deref(),
        Some(
            "/home/deck/.local/share/Steam/steamapps/compatdata/48000/pfx/drive_c/users/steamuser/AppData/LocalLow/Co/Game"
        )
    );
    assert_eq!(
        real_path(&posix, Zone::LocalLow, "").as_deref(),
        Some(
            "/home/deck/.local/share/Steam/steamapps/compatdata/48000/pfx/drive_c/users/steamuser/AppData/LocalLow"
        )
    );
    assert_eq!(
        real_path(&posix, Zone::GameDir, r"Saves\slot1.sav").as_deref(),
        Some("/home/deck/games/MyGame/Saves/slot1.sav")
    );
    assert_eq!(
        real_path(&posix, Zone::Other, r"0\slot1.dat").as_deref(),
        Some("/mnt/saves/custom/slot1.dat")
    );
    assert_eq!(
        real_path(&posix, Zone::Other, "0/slot1.dat").as_deref(),
        Some("/mnt/saves/custom/slot1.dat")
    );
    assert_eq!(real_path(&posix, Zone::LocalLow, r"..\escape"), None);
    // Windows UNC and `\\?\` roots must stay Windows-formatted, never classified as POSIX.
    let unc = Roots {
        local_low: Some(r"\\server\share\AppData\LocalLow".into()),
        roaming: Some("//server/share/AppData/Roaming".into()),
        documents: Some(r"/\server\share\Documents".into()),
        saved_games: Some(r"\\?\C:\Users\a\Saved Games".into()),
        game_dir: Some(r"\\?\UNC\server\share\Game".into()),
        ..Roots::default()
    };
    assert_eq!(
        real_path(&unc, Zone::LocalLow, "Co/Game").as_deref(),
        Some(r"\\server\share\AppData\LocalLow\Co\Game")
    );
    assert_eq!(
        real_path(&unc, Zone::Roaming, "Co/Game").as_deref(),
        Some(r"\\server\share\AppData\Roaming\Co\Game")
    );
    assert_eq!(
        real_path(&unc, Zone::Documents, "My Games/Game").as_deref(),
        Some(r"\\server\share\Documents\My Games\Game")
    );
    assert_eq!(
        real_path(&unc, Zone::SavedGames, "Game/slot1.sav").as_deref(),
        Some(r"C:\Users\a\Saved Games\Game\slot1.sav")
    );
    assert_eq!(
        real_path(&unc, Zone::GameDir, "Saves/slot1.sav").as_deref(),
        Some(r"\\?\UNC\server\share\Game\Saves\slot1.sav")
    );
    // A game kept in AppData is its folder, read through, not a save zone.
    let mut inside = r.clone();
    inside.game_dir = Some(r"C:\Users\a\AppData\Local\Programs\Game".into());
    assert_eq!(
        classify(&inside, r"C:\Users\a\AppData\Local\Programs\Game\data.pak"),
        Some((Zone::GameDir, "data.pak".into()))
    );
    // A "game folder" that is the profile or a drive is none.
    for bad in [r"C:\Users\a", r"D:\", "D:"] {
        let mut g = r.clone();
        g.game_dir = Some(bad.into());
        assert_eq!(
            classify(&g, r"C:\Users\a\AppData\LocalLow\Co\Game\x"),
            Some((Zone::LocalLow, r"Co\Game\x".into())),
            "{bad}"
        );
        assert_eq!(classify(&g, r"D:\x\y"), None, "{bad}");
    }
}

#[cfg(windows)]
#[test]
fn sandbox_paths_and_seed_roots() {
    let fs = Path::new(r"C:\pp\saves\g-00000000\player-2\fs");
    assert_eq!(
        sandbox_path(fs, Zone::LocalLow, r"Co\Game\x.data"),
        Path::new(r"C:\pp\saves\g-00000000\player-2\fs\LocalLow\Co\Game\x.data")
    );
    assert_eq!(
        sandbox_path(fs, Zone::Local, r"..\..\x"),
        Path::new(r"C:\pp\saves\g-00000000\player-2\fs\Local\x"),
        "never out of it"
    );
    assert_eq!(
        seed_root(Zone::LocalLow, r"Co\Game\x.data").as_deref(),
        Some(r"Co\Game")
    );
    assert_eq!(seed_root(Zone::LocalLow, "Co"), None);
    assert_eq!(
        seed_root(Zone::Roaming, r"Godot\app_userdata\G").as_deref(),
        Some("Godot")
    );
    assert_eq!(
        seed_root(Zone::Documents, r"My Games\Foo\slot0.sav").as_deref(),
        Some(r"My Games\Foo")
    );
    assert_eq!(
        seed_root(Zone::Documents, r"Foo\slot0.sav").as_deref(),
        Some("Foo")
    );
    assert_eq!(
        seed_root(Zone::SteamUserdata, r"4660\123450\remote\a").as_deref(),
        Some(r"4660\123450")
    );
    assert!(strict_in_game_dir(r"Saves\slot1.dat"));
    assert!(strict_in_game_dir(r"data\Profile\p.bin"));
    assert!(!strict_in_game_dir(r"SteamData"), "the folder alone");
    assert!(!strict_in_game_dir(r"BepInEx\LogOutput.log"));
    for noise in [
        r"Loader\LogOutput.log",
        r"Loader\cache\types.dat",
        r"Logs\today.txt",
        r"crash.DMP",
        r"x.tmp",
    ] {
        assert!(noise_in_game_dir(noise), "{noise}");
    }
    for save in [
        r"Saves\slot1.dat",
        r"Loader\config\Loader.cfg",
        r"SteamData\user_stats.ini",
        "settings.ini",
        "logo",
    ] {
        assert!(!noise_in_game_dir(save), "{save}");
    }
    assert_eq!(
        registry_key("g-00000000", 1),
        r"Software\PeerParty\Saves\g-00000000\p2"
    );
}

#[test]
fn discovered_lines_round_trip_and_read_forgivingly() {
    let all = [
        Discovered::Files {
            zone: Zone::LocalLow,
            rel: r"Co\Game".into(),
            real: r"C:\Users\a\AppData\LocalLow\Co\Game".into(),
        },
        Discovered::Registry(r"Software\Co\Game".into()),
        Discovered::SteamId(76561197960270388),
        Discovered::SteamRemote,
    ];
    let text: String = all.iter().map(|d| d.to_line() + "\r\n").collect();
    assert_eq!(
        Discovered::parse_all(&format!(
            "{text}{text}junk\nfiles\tNowhere\tx\ty\nfiles\tLocal\t..\\x\ty\nregistry\tSYSTEM\\x\nsteamid\t0\n"
        )),
        all
    );
    let many: String = (0..MAX_DISCOVERED + 10)
        .map(|i| format!("registry\tSoftware\\V{i}\n"))
        .collect();
    assert_eq!(Discovered::parse_all(&many).len(), MAX_DISCOVERED);
}

#[test]
fn a_games_registry_keys_and_everyone_elses() {
    assert_eq!(game_registry_key(r"Software\Co\Game"), Some(r"Co\Game"));
    assert_eq!(game_registry_key(r"SOFTWARE\Co"), Some("Co"));
    for shared in [
        r"Software\Microsoft\Windows\CurrentVersion",
        r"Software\Valve\Steam",
        r"Software\Classes\x",
        r"Software\PeerParty\Saves\x",
        r"Software",
        r"Software\",
        "Software\\\0x",
        "Software\\Microsoft\0x",
        r"System\x",
        "Co\\Game",
    ] {
        assert_eq!(game_registry_key(shared), None, "{shared}");
    }
}

#[test]
fn ids_are_remapped_as_whole_tokens() {
    let a = [0x11u8; 16];
    let b = [0x22u8; 16];
    let (sa, sb) = (lan_steam_id(&a), lan_steam_id(&b));
    let (xa, xb) = (lan_gfwl_xuid(&a), lan_gfwl_xuid(&b));
    let (from, to) = (id_tokens(&a, sa), id_tokens(&b, sb));
    assert_eq!(from.len(), to.len());
    assert_eq!(
        remap_name(&format!("{sa}"), &from, &to),
        Some(sb.to_string())
    );
    assert_eq!(
        remap_name(&format!("profile_{}.sav", sa as u32), &from, &to),
        Some(format!("profile_{}.sav", sb as u32))
    );
    assert_eq!(
        remap_name(&format!("{xa:016x}"), &from, &to),
        Some(format!("{xb:016x}"))
    );
    assert_eq!(
        remap_name(&format!("{xa:X}"), &from, &to),
        Some(format!("{xb:x}"))
    );
    assert_eq!(
        remap_name(&"11".repeat(16).to_uppercase(), &from, &to),
        Some("22".repeat(16)),
        "any case"
    );
    assert_eq!(
        remap_name(&format!("1{sa}"), &from, &to),
        None,
        "inside a longer number"
    );
    assert_eq!(remap_name("savegame.dat", &from, &to), None);
}

#[test]
fn saves_paths_reject_traversal_drive_prefixes_and_dot_bypasses() {
    let fs = Path::new(r"C:\pp\saves\g-00000000\player-2\fs");
    assert_eq!(
        sandbox_path(fs, Zone::Local, "../../etc/passwd"),
        fs.join("Local").join("etc").join("passwd")
    );
    assert_eq!(
        sandbox_path(fs, Zone::Local, "/etc/passwd"),
        fs.join("Local").join("etc").join("passwd")
    );
    assert_eq!(
        sandbox_path(fs, Zone::Local, r"D:\Windows\evil"),
        fs.join("Local").join("Windows").join("evil")
    );
    assert_eq!(sandbox_path(fs, Zone::Local, "C:evil"), fs.join("Local"));

    let r = roots();
    for bad in [
        r"..\Windows",
        "../Windows",
        "/etc/passwd",
        r"C:\Windows",
        "C:evil",
    ] {
        assert_eq!(real_path(&r, Zone::Local, bad), None, "{bad}");
        assert_eq!(
            Discovered::from_line(&format!("files\tLocal\t{bad}\tC:\\x")),
            None,
            "{bad}"
        );
    }
    assert_eq!(real_path(&r, Zone::Other, r"0\..\Windows"), None);
    assert_eq!(Discovered::from_line("registry\tSoftware\\"), None);
    assert_eq!(
        Discovered::from_line("registry\tSoftware\\Microsoft\\Windows"),
        None
    );

    assert_eq!(
        classify(&r, r"C:\Users\a\AppData\Local\Foo\..\NVIDIA\DXCache\x.bin"),
        None
    );
    assert_eq!(
        classify(&r, r"C:\Users\a\AppData\Local\.\NVIDIA\DXCache\x.bin"),
        None
    );
    assert_eq!(
        classify(&r, r"C:\Users\a\AppData\Local\Foo\..\peerparty\saves\x"),
        None
    );
    assert_eq!(
        classify(
            &r,
            r"C:\Users\a\AppData\Local\Foo\..\..\..\..\Windows\System32\cmd.exe"
        ),
        None
    );
    assert_eq!(
        classify(&r, r"C:\Users\a\AppData\Local\Foo\.\Bar\save.dat"),
        Some((Zone::Local, r"Foo\Bar\save.dat".into()))
    );
}

#[test]
fn normalize_cow_borrows_clean_paths_and_matches_slow_path() {
    for clean in [
        r"C:\Users\a\AppData\LocalLow\Co\Game\save.dat",
        r"C:\Users\a\.dotnet\config",
        r"C:\Users\a\foo..bar\baz.txt",
        r"C:\",
        "C:",
        "",
        r"foo\bar",
        r"\\.\pipe\x",
        r"\\server\share\Saves\x",
        r"\\?\UNC\server\share\x",
    ] {
        let got = normalize_cow(clean);
        assert!(
            matches!(got, Cow::Borrowed(_)),
            "expected Cow::Borrowed for {clean:?}"
        );
        assert_eq!(got.as_ref(), normalize_slow(clean), "{clean:?}");
    }
    // `\\?\C:\...` on an otherwise clean path also borrows without allocating.
    let ext = normalize_cow(r"\\?\C:\Users\a\AppData\Local\Co\save.dat");
    assert!(matches!(ext, Cow::Borrowed(_)));
    assert_eq!(ext.as_ref(), r"C:\Users\a\AppData\Local\Co\save.dat");

    for dirty in [
        "C:/Users/a/AppData/Local/Co/save.dat",
        r"C:\Users\a\AppData\Local\Co\save.dat\",
        r"C:\Users\a\AppData\\Local\Co\save.dat",
        r"C:\Users\a\AppData\Local\.\Co\save.dat",
        r"C:\Users\a\AppData\Local\Foo\..\Co\save.dat",
        r"C:\Users\a\.",
        r"C:\Users\a\..",
        r"\\?\C:\Users\a\..\b\save.dat",
        r"\\?\C:/Users/a/save.dat",
        "C:foo\\bar",
        r"\foo\bar",
    ] {
        let got = normalize_cow(dirty);
        assert!(
            matches!(got, Cow::Owned(_)),
            "expected Cow::Owned for {dirty:?}"
        );
        assert_eq!(got.as_ref(), normalize_slow(dirty), "{dirty:?}");
    }
    assert_eq!(normalize("/a/b/../c"), r"\a\c");
    assert_eq!(normalize("/a/.."), r"\");
    assert_eq!(normalize(r"\foo\bar"), r"\foo\bar");
}

#[test]
fn compiled_roots_matches_classify_and_borrows_clean_paths() {
    let mut r = roots();
    // Mix unnormalized slashes, `\\?\`, and trailing separators in Roots itself.
    r.local = Some("C:/Users/a/AppData/Local/".into());
    r.documents = Some(r"\\?\D:\Docs\".into());
    r.game_dir = Some("D:/Games/Some Game/".into());
    r.shared.push("C:/Users/a/Tmp/".into());
    let compiled = CompiledRoots::new(&r);

    for path in [
        r"C:\Users\a\AppData\LocalLow\Co\Game\save.dat",
        r"\\?\C:\USERS\A\APPDATA\LOCALLOW\Co\Game",
        "C:/Users/a/AppData/Local/Foo/Saved/slot1.sav",
        r"C:\Users\a\AppData\Local\Foo\..\NVIDIA\DXCache\x.bin",
        r"C:\Users\a\AppData\Local\Foo\.\Bar\save.dat",
        r"C:\Users\a\AppData\Roaming\Godot\app_userdata\G\save.tres",
        r"D:\Docs\My Games\Foo\slot0.sav",
        r"D:\Docs\My Games",
        r"D:\Docs\My Games\*",
        r"D:\Docs\My Pictures\x.png",
        r"C:\Users\a\Saved Games\Foo\profile.bin",
        r"D:\Games\Some Game\assets\tex.dds",
        r"D:\Games\Some Game\Saves\slot1.dat",
        r"D:\Games\Some Game",
        r"E:\MySaves\slot1.dat",
        r"E:\MySaves",
        r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\save.dat",
        r"C:\Program Files (x86)\Steam\USERDATA\4660\123450\remote\save.dat",
        r"C:\Program Files (x86)\Steam\userdata\4660\config\localconfig.vdf",
        r"userdata\4660\123450\save.dat",
        r"C:\Users\a\Tmp\x.tmp",
        r"C:\Windows\System32\kernel32.dll",
        r"\\.\pipe\x",
    ] {
        assert_eq!(compiled.classify(path), classify(&r, path), "{path}");
    }

    // Clean paths borrow their relative tail directly without allocating.
    for clean in [
        r"D:\Games\Some Game\assets\tex.dds",
        r"C:\Users\a\AppData\LocalLow\Co\Game\save.dat",
        r"\\?\C:\Users\a\AppData\LocalLow\Co\Game\save.dat",
        r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\save.dat",
    ] {
        let (_, rel) = compiled
            .classify_cow(clean)
            .unwrap_or_else(|| panic!("expected match for {clean}"));
        assert!(
            matches!(rel, Cow::Borrowed(_)),
            "expected Cow::Borrowed rel for {clean}"
        );
    }

    // Longest-root precedence: Documents nested under Local picks Documents.
    let mut nested = roots();
    nested.documents = Some(r"C:\Users\a\AppData\Local\NestedDocs".into());
    let nested_compiled = CompiledRoots::new(&nested);
    assert_eq!(
        nested_compiled.classify(r"C:\Users\a\AppData\Local\NestedDocs\Game\save.dat"),
        Some((Zone::Documents, r"Game\save.dat".into()))
    );
}

#[test]
fn strict_in_game_dir_handles_edge_cases() {
    assert!(strict_in_game_dir(r"Saves\slot1.dat"));
    assert!(strict_in_game_dir(r"data\PROFILE\p.bin"));
    assert!(strict_in_game_dir(r"a\Save Games\b\c.sav"));
    assert!(!strict_in_game_dir(""));
    assert!(!strict_in_game_dir("Saves"));
    assert!(!strict_in_game_dir(r"assets\saves"));
    assert!(!strict_in_game_dir(r"assets\textures\hero.dds"));
}

#[test]
fn lan_steam_id_stays_positive_i32_and_legacy_keeps_high_bit() {
    for raw in [[0u8; 16], [0x7f; 16], [0x80; 16], [0xff; 16]] {
        let id = lan_steam_id(&raw);
        let acc = id as u32;
        assert!((LAN_ACCOUNT_BASE..=i32::MAX as u32).contains(&acc));
        assert!((acc as i32) > 0);
        let legacy = legacy_lan_steam_id(&raw);
        assert!((legacy as u32) >= 0x8000_0000);
        assert_eq!(id >> 32, legacy >> 32);
    }
}

#[test]
fn steam_userdata_ref_handles_nested_userdata_subdirectory() {
    let r = roots();
    assert_eq!(
        classify(
            &r,
            r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\userdata\slot1.sav",
        ),
        Some((
            Zone::SteamUserdata,
            r"4660\123450\remote\userdata\slot1.sav".into(),
        ))
    );
    assert_eq!(
        classify(
            &r,
            r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\userdata",
        ),
        Some((Zone::SteamUserdata, r"4660\123450\remote\userdata".into()))
    );
}

#[test]
fn id_tokens_keeps_positional_alignment_across_edge_steam_ids() {
    let a = [0x11u8; 16];
    let b = [0x22u8; 16];
    let from_zero = id_tokens(&a, 0);
    let from_high = id_tokens(&a, 0x1000_0000_0000_0001);
    let to = id_tokens(&b, lan_steam_id(&b));

    assert_eq!(from_zero.len(), to.len());
    assert_eq!(from_high.len(), to.len());

    let xuid_a = lan_gfwl_xuid(&a);
    let xuid_b = lan_gfwl_xuid(&b);
    assert_eq!(
        remap_name(&format!("save_{xuid_a}.bin"), &from_zero, &to),
        Some(format!("save_{xuid_b}.bin"))
    );
    assert_eq!(
        remap_name(&format!("save_{xuid_a:016x}.bin"), &from_high, &to),
        Some(format!("save_{xuid_b:016x}.bin"))
    );
}

#[test]
fn parse_all_preserves_first_seen_order_and_max_discovered_cap() {
    // Exercise both the inline Vec path (< 16) and the HashSet path (>= 16) with
    // interleaved duplicates and entries past MAX_DISCOVERED.
    let mut lines = String::new();
    let mut expected = Vec::new();
    for i in 0..MAX_DISCOVERED + 25 {
        let entry = Discovered::Registry(format!("Software\\Vendor{i}"));
        lines.push_str(&entry.to_line());
        lines.push('\n');
        if expected.len() < MAX_DISCOVERED {
            expected.push(entry);
        }
        // Re-emit an earlier entry at multiple points to confirm first-seen order.
        if i % 3 == 0 {
            let earlier = Discovered::Registry(format!("Software\\Vendor{}", i / 3));
            lines.push_str(&earlier.to_line());
            lines.push('\n');
        }
    }
    assert_eq!(Discovered::parse_all(&lines), expected);
    assert_eq!(expected.len(), MAX_DISCOVERED);

    // Small input (< 16) with duplicates preserves exact first-seen order.
    let small_entries = [
        Discovered::Registry("Software\\First".into()),
        Discovered::SteamId(42),
        Discovered::SteamRemote,
        Discovered::Registry("Software\\Second".into()),
    ];
    let small_text = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n",
        small_entries[0].to_line(),
        small_entries[1].to_line(),
        small_entries[0].to_line(),
        small_entries[2].to_line(),
        small_entries[1].to_line(),
        small_entries[3].to_line(),
    );
    assert_eq!(Discovered::parse_all(&small_text), small_entries);
}

#[test]
fn id_tokens_hex_matches_format_for_all_byte_values() {
    for chunk in 0u8..16 {
        let mut peer = [0u8; 16];
        for (idx, slot) in peer.iter_mut().enumerate() {
            *slot = chunk * 16 + idx as u8;
        }
        let tokens = id_tokens(&peer, 0);
        let expected_lower: String = peer.iter().map(|b| format!("{b:02x}")).collect();
        let expected_upper: String = peer[..8].iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(tokens[0], expected_lower);
        assert_eq!(tokens[1], expected_upper);
    }
}

#[test]
fn noise_in_game_dir_streams_mixed_case_and_nested_paths() {
    assert!(!noise_in_game_dir(""));
    assert!(!noise_in_game_dir("\\\\\\"));
    assert!(!noise_in_game_dir("saves\\slot1.dat"));
    assert!(!noise_in_game_dir("logs"));
    assert!(!noise_in_game_dir("Cache"));
    assert!(noise_in_game_dir("LOGS\\session.txt"));
    assert!(noise_in_game_dir("sub\\\\ShaderCache\\a\\b.bin"));
    assert!(noise_in_game_dir("debug.LOG"));
    assert!(noise_in_game_dir("a\\b\\crash.DmP"));
    assert!(noise_in_game_dir("save.tmp"));
    assert!(!noise_in_game_dir("café\\save.dat"));
    assert!(noise_in_game_dir("café\\Logs\\save.dat"));
}

#[test]
fn layout_helpers_accept_forward_and_mixed_slashes() {
    assert_eq!(
        seed_root(Zone::LocalLow, "Co/Game/x.data").as_deref(),
        Some(r"Co\Game")
    );
    assert_eq!(
        seed_root(Zone::LocalLow, "Co/Game\\x.data").as_deref(),
        Some(r"Co\Game")
    );
    assert_eq!(seed_root(Zone::LocalLow, "Co/"), None);
    assert_eq!(
        seed_root(Zone::Roaming, "Vendor/app_userdata/G").as_deref(),
        Some("Vendor")
    );
    assert_eq!(
        seed_root(Zone::Documents, "Foo/slot0.sav").as_deref(),
        Some("Foo")
    );
    assert_eq!(
        seed_root(Zone::Documents, "My Games/Foo/slot0.sav").as_deref(),
        Some(r"My Games\Foo")
    );
    assert_eq!(
        seed_root(Zone::Documents, "my games/Foo\\slot0.sav").as_deref(),
        Some(r"my games\Foo")
    );
    assert_eq!(seed_root(Zone::Documents, "My Games/"), None);
    assert_eq!(
        seed_root(Zone::SteamUserdata, "4660/123450/remote/a").as_deref(),
        Some(r"4660\123450")
    );

    assert!(strict_in_game_dir("Saves/slot1.dat"));
    assert!(strict_in_game_dir("data/Profile\\p.bin"));
    assert!(!strict_in_game_dir("Saves"));
    assert!(!strict_in_game_dir("Saves/"));
    assert!(!strict_in_game_dir("Loader/LogOutput.log"));

    assert!(noise_in_game_dir("Logs/today.txt"));
    assert!(noise_in_game_dir("Loader/cache/types.dat"));
    assert!(noise_in_game_dir("sub//ShaderCache\\a/b.bin"));
    assert!(noise_in_game_dir("a/b/crash.DmP"));
    assert!(!noise_in_game_dir("saves/slot1.dat"));
    assert!(!noise_in_game_dir("logs/"));
    assert!(!noise_in_game_dir("///"));
}
