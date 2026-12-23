use super::*;

fn tree(files: &[(&str, usize)], dirs: &[&str]) -> PathBuf {
    tree_in("peerparty-mainexe", files, dirs)
}

/// The tree in a folder of this name (in a folder of its own, for this test run).
fn tree_in(name: &str, files: &[(&str, usize)], dirs: &[&str]) -> PathBuf {
    let root = std::env::temp_dir()
        .join(format!("peerparty-mainexe-{}", std::process::id()))
        .join(name);
    let _ = fs::remove_dir_all(&root);
    for d in dirs {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    for (f, size) in files {
        let p = root.join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![0u8; *size]).unwrap();
    }
    root
}

#[test]
fn picks_like_the_game_bar_importer() {
    // Unity: the program beside its _Data folder beats the bigger crash handler.
    let root = tree(
        &[
            ("Game.exe", 10),
            ("UnityCrashHandler64.exe", 500),
            ("Tool.exe", 400),
        ],
        &["Game_Data"],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Game.exe");

    // Largest, skipping redistributables and tools; old renderer loses.
    let root = tree(
        &[
            ("bin/game.exe", 100),
            ("bin/game_dx11.exe", 900),
            ("_CommonRedist/vcredist_x64.exe", 9000),
            ("unins000.exe", 9000),
            ("Launcher/GameLauncher.exe", 50),
        ],
        &[],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "game.exe");
    assert!(find(&root).unwrap().parent().unwrap().ends_with("bin"));

    let _ = fs::remove_dir_all(&root);
}

/// A store client's installer and browser shipped with a game, each bigger than it, are
/// never picked nor offered.
#[test]
fn a_store_clients_programs_are_not_the_game() {
    let root = tree_in(
        "Copper Harbor",
        &[
            ("game.exe", 100),
            ("UPlayBrowser.exe", 4000),
            ("Client/UbisoftConnectInstaller.exe", 9000),
        ],
        &[],
    );
    assert_eq!(programs(&root), [root.join("game.exe")]);
    let _ = fs::remove_dir_all(&root);
}

/// A game shipping its tools beside it, each bigger than it and loading the same
/// SDKs: the program named after the folder wins, the tools rank last.
#[test]
fn tools_beside_the_game_lose() {
    let root = tree_in(
        "Mallet Keep II",
        &[
            ("EDITOR.exe", 1250),
            ("MK2.exe", 700),
            ("MK2Toolkit.exe", 650),
            ("PACKAGER.exe", 640),
        ],
        &[],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "MK2.exe");
    let names: Vec<String> = programs(&root)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        names,
        ["MK2.exe", "EDITOR.exe", "MK2Toolkit.exe", "PACKAGER.exe"]
    );

    // Without the folder's name to go by, the tools still lose.
    let root = tree_in(
        "Elsewhere",
        &[
            ("LevelEditor.exe", 900),
            ("Run.exe", 500),
            ("DedicatedServer.exe", 800),
        ],
        &[],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Run.exe");
    // Only tools: the biggest.
    let root = tree_in(
        "Tools only",
        &[("Editor.exe", 900), ("Packer.exe", 500)],
        &[],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Editor.exe");

    // A stub named after the folder doesn't beat the real program; a shipping build
    // is named after it too.
    let root = tree_in(
        "Copper Tide",
        &[
            ("CopperTide.exe", 10),
            ("Binaries/Win64/CopperTide-Win64-Shipping.exe", 900),
            ("Benchmark.exe", 950),
        ],
        &[],
    );
    assert_eq!(
        find(&root).unwrap().file_name().unwrap(),
        "CopperTide-Win64-Shipping.exe"
    );
    let root = tree_in(
        "Copper Tide 2",
        &[("CopperTide.exe", 10), ("Other.exe", 900)],
        &[],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Other.exe");
    let _ = fs::remove_dir_all(root.parent().unwrap());
}

/// A 64-bit PE file of `len` bytes linked at `stamp`, its certificate table (offset,
/// size) as given.
fn pe(stamp: u32, certificate: (u32, u32), len: usize) -> Vec<u8> {
    let mut b = vec![0u8; len];
    b[0..2].copy_from_slice(b"MZ");
    b[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    b[0x40..0x44].copy_from_slice(b"PE\0\0");
    b[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
    b[0x48..0x4c].copy_from_slice(&stamp.to_le_bytes());
    b[0x54..0x56].copy_from_slice(&240u16.to_le_bytes());
    let opt = 0x58;
    b[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
    b[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
    b[opt + 144..opt + 148].copy_from_slice(&certificate.0.to_le_bytes());
    b[opt + 148..opt + 152].copy_from_slice(&certificate.1.to_le_bytes());
    b
}

/// Writes `files` (name, bytes, seconds after a fixed time) into a folder `name`, in
/// a folder of its own (the other tests here remove theirs while it runs).
fn programs_in(name: &str, files: &[(&str, Vec<u8>, u64)]) -> PathBuf {
    let root = std::env::temp_dir()
        .join(format!("peerparty-mainexe-copies-{}", std::process::id()))
        .join(name);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let base = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    for (f, bytes, at) in files {
        fs::write(root.join(f), bytes).unwrap();
        let file = fs::File::options().write(true).open(root.join(f)).unwrap();
        file.set_modified(base + std::time::Duration::from_secs(*at))
            .unwrap();
    }
    root
}

/// Two copies of one build, one changed after it shipped: the changed copy wins
/// over the bigger one as shipped, even one written later.
#[test]
fn a_changed_copy_of_the_build_wins() {
    let shipped = pe(1_509_000_000, (9000, 1000), 10_000);
    let mut cut = pe(1_509_000_000, (9000, 1000), 9_400);
    cut[0x200] = 1;
    let root = programs_in(
        "Iron Vale",
        &[
            ("iv_sp64_ship.exe", shipped.clone(), 100),
            ("Play.exe", cut, 50),
        ],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Play.exe");
    let names: Vec<String> = programs(&root)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, ["Play.exe", "iv_sp64_ship.exe"]);

    // The certificate table gone, not cut off.
    let root = programs_in(
        "Iron Vale 2",
        &[
            ("Ship.exe", shipped.clone(), 100),
            ("Play.exe", pe(1_509_000_000, (0, 0), 9_000), 50),
        ],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Play.exe");

    // No certificates: the copy written later.
    let root = programs_in(
        "Iron Vale 3",
        &[
            ("Run.exe", pe(1_509_000_000, (0, 0), 10_000), 50),
            ("Start.exe", pe(1_509_000_000, (0, 0), 9_800), 100),
        ],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Start.exe");

    // Another link, or too far apart in size to be a copy: the biggest, as before.
    let root = programs_in(
        "Iron Vale 4",
        &[
            ("Ship.exe", shipped.clone(), 100),
            ("Play.exe", pe(1_509_000_001, (0, 0), 9_400), 50),
        ],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Ship.exe");
    let root = programs_in(
        "Iron Vale 5",
        &[
            ("Ship.exe", shipped, 100),
            ("Play.exe", pe(1_509_000_000, (0, 0), 5_000), 50),
        ],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Ship.exe");
    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn names_its_folder() {
    assert!(names_folder("MK2", "Mallet Keep II"));
    assert!(names_folder("MalletKeep2", "Mallet Keep II"));
    assert!(names_folder("mallet_keep", "Mallet Keep (v1.2) [GOG]"));
    assert!(names_folder("MalletKeepClient", "Mallet Keep"));
    assert!(names_folder("MalletKeep-Win64-Shipping", "Mallet Keep"));
    assert!(!names_folder("MK2Toolkit", "Mallet Keep II"));
    assert!(!names_folder("EDITOR", "Mallet Keep II"));
    assert!(
        !names_folder("K2", "Mallet Keep II"),
        "an abbreviation starts where the name does"
    );
    assert!(
        !names_folder("M", "Mallet Keep II"),
        "one letter says nothing"
    );
    assert!(TOOL.is_match("MK2Toolkit"));
    assert!(TOOL.is_match("Map Maker x64"));
    assert!(!TOOL.is_match("MK2"));
}

/// The rules as built, against the regex crate's reading of the same patterns.
#[test]
fn rules_match_like_regex() {
    let all: Vec<&str> = [UTILITY_NAMES, MAIN_NOT_EXTRA]
        .iter()
        .flat_map(|n| n.iter().copied())
        .collect();
    let main_not = regex::Regex::new(&format!(r"(?i)^({})\.exe$", all.join("|"))).unwrap();
    let dirs = regex::Regex::new(&format!("(?i)^({})$", REDIST_DIRS.join("|"))).unwrap();
    let tool = regex::Regex::new(&format!("(?i)^({})$", TOOL_NAMES.join("|"))).unwrap();
    let renderer = regex::Regex::new(&format!(
        r"(?i)[ _.-]?({})(?P<sep>$|[ _.-])",
        RENDERER_TAGS.join("|")
    ))
    .unwrap();
    let names = [
        "unins000.exe",
        "UnityCrashHandler64.exe",
        "game.exe",
        "Game_dx11.exe",
        "setup.exe",
        "my setup tool.exe",
        "dxwnd.exe",
        "cdb.exe",
        "cdbx.exe",
        "Overlay64.exe",
        "GameLauncher.exe",
        "Battle.net-Setup.exe",
        "redist",
        "_CommonRedist",
        "Support",
        "supporting",
        "__MACOSX",
        "game_dx11_vk",
        "Game-D3D12",
        "game.vulkan.x",
        "dx9",
        "game dx10 ",
        "game_dx13",
        "game__dx11",
        "über_dx11",
        "日本_dx9",
        "pbsvc_r.exe",
        "Touchup.exe",
        "",
        "EDITOR",
        "MK2Toolkit",
        "Map Maker x64",
        "LevelBuilder_64",
        "DedicatedServer",
        "Settings",
        "tool",
        "mk2",
    ];
    for n in names {
        assert_eq!(MAIN_NOT.is_match(n), main_not.is_match(n), "main-not {n:?}");
        assert_eq!(NOT_GAME_DIR.is_match(n), dirs.is_match(n), "dir {n:?}");
        assert_eq!(TOOL.is_match(n), tool.is_match(n), "tool {n:?}");
        assert_eq!(
            without_tags(&RENDERER_TAG, n),
            renderer.replace_all(n, "${sep}"),
            "tags {n:?}"
        );
    }
}

/// A 32-bit PE file of `len` bytes linked at `stamp`.
fn pe32(stamp: u32, len: usize) -> Vec<u8> {
    let mut b = vec![0u8; len];
    b[0..2].copy_from_slice(b"MZ");
    b[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    b[0x40..0x44].copy_from_slice(b"PE\0\0");
    b[0x44..0x46].copy_from_slice(&0x014cu16.to_le_bytes());
    b[0x48..0x4c].copy_from_slice(&stamp.to_le_bytes());
    b[0x54..0x56].copy_from_slice(&224u16.to_le_bytes());
    let opt = 0x58;
    b[opt..opt + 2].copy_from_slice(&0x10bu16.to_le_bytes());
    b[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
    b
}

fn write_bytes_tree(tag: &str, name: &str, files: &[(&str, Vec<u8>)]) -> PathBuf {
    let root = std::env::temp_dir()
        .join(format!("peerparty-mainexe-{tag}-{}", std::process::id()))
        .join(name);
    let _ = fs::remove_dir_all(&root);
    for (f, bytes) in files {
        let p = root.join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }
    root
}

#[test]
fn prefers_x64_safely_and_demotes_compat_dirs() {
    // Non-stub x64 beats larger x86 (even when PE timestamp is 0).
    let root = write_bytes_tree(
        "x64",
        "Bramble Hollow",
        &[
            ("Game32.exe", pe32(0, 10_000)),
            ("Game64.exe", pe(0, (0, 0), 8_000)),
        ],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Game64.exe");

    // A tiny x64 stub (< 1/4 of biggest) never beats a large x86 main game.
    let root = write_bytes_tree(
        "x64",
        "Bramble Hollow 2",
        &[
            ("Game32.exe", pe32(1, 20_000)),
            ("Helper64.exe", pe(1, (0, 0), 500)),
        ],
    );
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Game32.exe");

    // Named x86 root exe (3.6 MB) vs named x64 subdir exe (4.5 MB): x64 wins.
    let root = write_bytes_tree(
        "x64",
        "Bramble Hollow",
        &[
            ("BrambleHollow.exe", pe32(1, 3_600)),
            ("x64/BrambleHollow_x64.exe", pe(1, (0, 0), 4_500)),
        ],
    );
    assert_eq!(
        find(&root).unwrap().file_name().unwrap(),
        "BrambleHollow_x64.exe"
    );

    // Named x86 root exe vs unnamed x64 subdir exe: `named` stays ahead of x64.
    let root = write_bytes_tree(
        "x64",
        "Bramble Hollow",
        &[
            ("BrambleHollow.exe", pe32(1, 3_600)),
            ("x64/Engine.exe", pe(1, (0, 0), 4_500)),
        ],
    );
    assert_eq!(
        find(&root).unwrap().file_name().unwrap(),
        "BrambleHollow.exe"
    );

    // `compat/` and `legacy/` lose to sibling `x64/` even when identical in size
    // (and alphabetically earlier).
    let root = write_bytes_tree(
        "x64",
        "Cinder Keep",
        &[
            ("compat/CinderKeep.exe", pe(1, (0, 0), 8_000)),
            ("x64/CinderKeep.exe", pe(2, (0, 0), 8_000)),
        ],
    );
    assert!(find(&root).unwrap().parent().unwrap().ends_with("x64"));

    let root = write_bytes_tree(
        "x64",
        "Cinder Keep 2",
        &[
            ("Legacy/CinderKeep.exe", pe(1, (0, 0), 9_000)),
            ("bin/CinderKeep.exe", pe(2, (0, 0), 8_000)),
        ],
    );
    assert!(find(&root).unwrap().parent().unwrap().ends_with("bin"));

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn prefers_shortcut_target_while_filtering_excluded() {
    let root = write_bytes_tree(
        "shortcut",
        "Cobalt Ridge",
        &[
            ("RUN_GAME.exe", vec![0u8; 34]),
            ("System/Game.exe", vec![0u8; 188]),
            ("unins000.exe", vec![0u8; 500]),
        ],
    );
    // Without shortcuts, the larger System/Game.exe wins.
    assert_eq!(find(&root).unwrap().file_name().unwrap(), "Game.exe");

    // With a shortcut pointing to RUN_GAME.exe (and another to unins000.exe),
    // RUN_GAME.exe wins while unins000.exe remains excluded.
    let shortcuts: HashSet<String> = [
        norm_path(&root.join("RUN_GAME.exe")),
        norm_path(&root.join("unins000.exe")),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        find_with_shortcuts(&root, Some(&shortcuts))
            .unwrap()
            .file_name()
            .unwrap(),
        "RUN_GAME.exe"
    );

    // If a shortcut points only to an excluded uninstaller, normal ranking applies.
    let bad_only: HashSet<String> = [norm_path(&root.join("unins000.exe"))]
        .into_iter()
        .collect();
    assert_eq!(
        find_with_shortcuts(&root, Some(&bad_only))
            .unwrap()
            .file_name()
            .unwrap(),
        "Game.exe"
    );

    // Multiple valid shortcut targets fall back to normal rank order among them.
    let both: HashSet<String> = [
        norm_path(&root.join("RUN_GAME.exe")),
        norm_path(&root.join("System/Game.exe")),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        find_with_shortcuts(&root, Some(&both))
            .unwrap()
            .file_name()
            .unwrap(),
        "Game.exe"
    );

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn shortcut_to_tool_does_not_beat_main_game() {
    let root = write_bytes_tree(
        "shortcut-tool",
        "Amber Spire",
        &[
            ("Config.exe", vec![0u8; 400]),
            ("System/Game.exe", vec![0u8; 200]),
        ],
    );
    let shortcuts: HashSet<String> = [norm_path(&root.join("Config.exe"))].into_iter().collect();
    assert_eq!(
        find_with_shortcuts(&root, Some(&shortcuts))
            .unwrap()
            .file_name()
            .unwrap(),
        "Game.exe"
    );
    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn root_programs_lists_only_non_tool_depth_one_exes() {
    let root = write_bytes_tree(
        "root-progs",
        "Dune Lantern",
        &[
            ("Play.exe", vec![0u8; 50]),
            ("Config.exe", vec![0u8; 100]),
            ("unins000.exe", vec![0u8; 200]),
            ("Bin/Game.exe", vec![0u8; 900]),
        ],
    );
    let names: Vec<String> = root_programs(&root)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, ["Play.exe"]);
    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn short_optional_header_does_not_spoof_certificate() {
    let mut short_rva_only = pe(1_509_000_000, (9000, 1000), 10_000);
    short_rva_only[0x54..0x56].copy_from_slice(&112u16.to_le_bytes());

    let mut one_byte_short = pe(1_509_000_000, (9000, 1000), 10_000);
    one_byte_short[0x54..0x56].copy_from_slice(&151u16.to_le_bytes());

    let mut exact_fit = pe(1_509_000_000, (9000, 1000), 10_000);
    exact_fit[0x54..0x56].copy_from_slice(&152u16.to_le_bytes());

    let root = write_bytes_tree(
        "opt-size",
        "Bounds",
        &[
            ("short_rva.exe", short_rva_only),
            ("one_short.exe", one_byte_short),
            ("exact_fit.exe", exact_fit),
        ],
    );

    let check = |name: &str| build(&root.join(name), 10_000).unwrap().certificate;
    assert!(!check("short_rva.exe"));
    assert!(!check("one_short.exe"));
    assert!(check("exact_fit.exe"));

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[test]
fn adversarial_pe_headers_do_not_panic_or_spoof() {
    let mut bad_magic = vec![0u8; 512];
    bad_magic[0..2].copy_from_slice(b"NO");

    let mut huge_lfanew = vec![0u8; 512];
    huge_lfanew[0..2].copy_from_slice(b"MZ");
    huge_lfanew[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());

    let mut wrap_lfanew = vec![0u8; 512];
    wrap_lfanew[0..2].copy_from_slice(b"MZ");
    wrap_lfanew[0x3c..0x40].copy_from_slice(&(u32::MAX - 8).to_le_bytes());

    let mut overflow_opt = pe(1_509_000_000, (9000, 1000), 1024);
    overflow_opt[0x54..0x56].copy_from_slice(&u16::MAX.to_le_bytes());

    let mut bad_pe_sig = pe(1_509_000_000, (9000, 1000), 1024);
    bad_pe_sig[0x40..0x44].copy_from_slice(b"XX\0\0");

    let mut zero_cert_size = pe(1_509_000_000, (9000, 0), 1024);
    zero_cert_size[0x54..0x56].copy_from_slice(&152u16.to_le_bytes());

    let root = write_bytes_tree(
        "adversarial-pe",
        "BadPe",
        &[
            ("empty.exe", Vec::new()),
            ("tiny.exe", b"MZ".to_vec()),
            ("bad_magic.exe", bad_magic),
            ("huge_lfanew.exe", huge_lfanew),
            ("wrap_lfanew.exe", wrap_lfanew),
            ("overflow_opt.exe", overflow_opt),
            ("bad_pe_sig.exe", bad_pe_sig),
            ("zero_cert_size.exe", zero_cert_size),
        ],
    );
    for (name, expected_len) in [
        ("empty.exe", 0u64),
        ("tiny.exe", 2),
        ("bad_magic.exe", 512),
        ("huge_lfanew.exe", 512),
        ("wrap_lfanew.exe", 512),
        ("overflow_opt.exe", 1024),
        ("bad_pe_sig.exe", 1024),
        ("zero_cert_size.exe", 1024),
    ] {
        if let Some(info) = build(&root.join(name), expected_len) {
            assert!(!info.certificate, "{name} should not claim a certificate");
        }
    }
    let _ = fs::remove_dir_all(root.parent().unwrap());
}
