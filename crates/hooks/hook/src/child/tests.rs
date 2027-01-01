use std::fs;

use super::console::{console_program, console_subsystem, hidden_console};
use super::env::{companion_block, filter_block};
use super::filter::{Follow, dir_has_sdk_dll, has_server_arg, verdict};
use super::handover::game_window_min;
use super::inject::pe_imports_dll;
use super::path::{
    is_peerparty, is_unreal_starter_dir, norm_dir, norm_path, program_of, safe_temp_dir,
};
use super::state::{STATE, sdk_seen, starter_pending, was_followed};
use super::types::{CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, CREATE_SUSPENDED, DETACHED_PROCESS};

/// A split-screen copy without a console starts console programs without a window;
/// one that asked for a console of its own, or none, and one outside split screen
/// are started as they asked.
#[test]
fn a_split_screen_copys_consoles_have_no_window() {
    assert_eq!(
        hidden_console(CREATE_SUSPENDED, true, false),
        Some(CREATE_SUSPENDED | CREATE_NO_WINDOW)
    );
    assert_eq!(hidden_console(0, false, false), None, "not split screen");
    assert_eq!(
        hidden_console(0, true, true),
        None,
        "it shares this process's console"
    );
    assert_eq!(hidden_console(CREATE_NEW_CONSOLE, true, false), None);
    assert_eq!(hidden_console(DETACHED_PROCESS, true, false), None);
    assert_eq!(
        hidden_console(CREATE_NO_WINDOW, true, false),
        None,
        "already without one"
    );
}

#[test]
fn console_programs_are_told_from_windowed_ones() {
    // The test binary is a console program.
    assert_eq!(
        console_program(&std::env::current_exe().unwrap().to_string_lossy()),
        Some(true)
    );
    let mut pe = vec![0u8; 0x200];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    pe[0x80 + 24 + 68..0x80 + 24 + 70].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(console_subsystem(&pe), Some(false), "a windowed program");
    pe[0x80 + 24 + 68] = 3;
    assert_eq!(console_subsystem(&pe), Some(true));
    assert_eq!(console_subsystem(&pe[..0x90]), None, "cut short");
    assert_eq!(console_subsystem(b"not a program"), None);
    pe[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        console_subsystem(&pe),
        None,
        "a header pointing past the file"
    );
    assert_eq!(console_program(r"C:\no such folder\game.exe"), None);
}

fn follows(image: &str, root: &str, sdk_seen: bool) -> bool {
    let dir = norm_dir(root);
    verdict(
        &norm_path(image),
        "",
        None,
        false,
        (&[], dir.as_deref(), &[]),
        (sdk_seen, false),
    )
    .is_ok()
}

/// A split-screen copy's window is its pane's size: a quarter of a small screen is
/// still the game's.
#[test]
fn a_game_window_in_a_small_pane_is_the_games() {
    assert_eq!(game_window_min(None), (640, 360));
    assert_eq!(game_window_min(Some((1920, 1080))), (640, 360));
    assert_eq!(game_window_min(Some((640, 400))), (320, 200));
    assert_eq!(game_window_min(Some((0, 0))), (1, 1));
}

#[test]
fn an_unquoted_command_line_is_read_as_windows_reads_it() {
    let game = r"C:\Program Files\Some Game\Game.exe";
    let exists = |c: &str| c == game;
    assert_eq!(
        program_of(r"C:\Program Files\Some Game\Game.exe -windowed", &exists).as_deref(),
        Some(game)
    );
    assert_eq!(
        program_of(r#""C:\Program Files\Some Game\Game.exe" -x"#, &|_| false).as_deref(),
        Some(game)
    );
    assert_eq!(
        program_of("  Game -x", &|_| false).as_deref(),
        Some("Game.exe"),
        "the first word, with .exe"
    );
    assert_eq!(
        program_of("Game.exe\t-x", &|_| false).as_deref(),
        Some("Game.exe")
    );
    assert_eq!(program_of("", &|_| false), None);
}

#[test]
fn a_child_left_alone_gets_no_peerparty_variables() {
    let block: Vec<u16> = "A=1\0peerparty_room=PP1-x\0PEERPARTY_PIPE=p\0B=2\0\0"
        .encode_utf16()
        .collect();
    // SAFETY: `block` is a double-NUL-terminated UTF-16 environment block.
    let out = unsafe { filter_block(block.as_ptr()) }.expect("ours were in it");
    assert_eq!(String::from_utf16(&out).unwrap(), "A=1\0B=2\0\0");
    let ansi = b"A=1\0B=2\0\0";
    // SAFETY: `ansi` is a double-NUL-terminated ANSI environment block.
    let filtered = unsafe { filter_block(ansi.as_ptr()) };
    assert!(filtered.is_none(), "nothing to take out");
    let only = b"PEERPARTY_ROOM=x\0\0";
    // SAFETY: `only` is a double-NUL-terminated ANSI environment block.
    assert_eq!(unsafe { filter_block(only.as_ptr()) }.unwrap(), b"\0\0");
}

#[test]
fn never_follows_peerparty_itself() {
    let exe = norm_path(r"C:\Tools\PeerParty\peerparty.exe");
    assert!(is_peerparty(&exe, Some(&exe)));
    assert!(is_peerparty(&norm_path(r"C:\Games\X\PeerParty.exe"), None));
    assert!(is_peerparty(
        &norm_path(r"C:\Tools\pp-renamed.exe"),
        Some(&norm_path(r"c:\tools\PP-renamed.exe"))
    ));
    assert!(!is_peerparty(
        &norm_path(r"C:\Games\X\game.exe"),
        Some(&exe)
    ));
}

#[test]
fn follows_the_games_own_programs_only() {
    let root = r"D:\Games\Some Game";
    assert!(follows(
        r"D:\Games\Some Game\Binaries\Win64\Game-Win64-Shipping.exe",
        root,
        false
    ));
    assert!(follows(r"d:/games/some game/Game.exe", root, false));
    assert!(follows(r"\\?\D:\Games\Some Game\Game.exe", root, false));
    // Outside the folder, or a folder that only starts the same.
    assert!(!follows(r"D:\Games\Some Game 2\Game.exe", root, false));
    assert!(!follows(r"C:\Windows\System32\cmd.exe", root, false));
    // Once this process is the game, non-server tools aren't followed, while
    // companion servers (by exe name or same-exe server flags) are.
    assert!(!follows(r"D:\Games\Some Game\Tool.exe", root, true));
    assert_eq!(
        verdict(
            &norm_path(r"D:\Games\Some Game\TerrariaServer.exe"),
            "",
            None,
            false,
            (&[], norm_dir(root).as_deref(), &[]),
            (true, false),
        ),
        Ok(Follow::CompanionServer)
    );
    assert_eq!(
        verdict(
            &norm_path(r"D:\Games\Some Game\Server.exe"),
            "",
            None,
            false,
            (&[], norm_dir(root).as_deref(), &[]),
            (true, false),
        ),
        Ok(Follow::CompanionServer)
    );
    let me = norm_path(r"D:\Games\Some Game\Game.exe");
    assert_eq!(
        verdict(
            &me,
            r#""D:\Games\Some Game\Game.exe" -server -port 7777"#,
            Some(&me),
            false,
            (&[], norm_dir(root).as_deref(), &[]),
            (true, false),
        ),
        Ok(Follow::CompanionServer)
    );
    assert!(
        verdict(
            &me,
            r#""D:\Games\Some Game\Game.exe" --help"#,
            Some(&me),
            false,
            (&[], norm_dir(root).as_deref(), &[]),
            (true, false),
        )
        .is_err()
    );
    // No folder: nothing.
    assert!(
        verdict(
            &norm_path(r"D:\Games\Some Game\Game.exe"),
            "",
            None,
            false,
            (&[], None, &[]),
            (false, false),
        )
        .is_err()
    );
}

#[test]
fn follows_bridge_launcher_even_after_sdk_and_outside_root() {
    let root = norm_dir(r"D:\Games\Some Game");
    for bridge in [
        r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\UbisoftGameLauncher.exe",
        r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\ubisoftgamelauncher.exe",
    ] {
        // Hybrid store games load store SDK DLLs before spawning the bridge launcher.
        assert_eq!(
            verdict(
                &norm_path(bridge),
                "",
                None,
                false,
                (&[], root.as_deref(), &[]),
                (true, false),
            ),
            Ok(Follow::HandOver),
            "{bridge}"
        );
        assert_eq!(
            verdict(
                &norm_path(bridge),
                "",
                None,
                false,
                (&[], None, &[]),
                (true, false),
            ),
            Ok(Follow::HandOver),
            "{bridge} without root"
        );
    }

    // Store clients and embedded browsers remain strictly blocked.
    for blocked in [
        r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\upc.exe",
        r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\UbisoftConnect.exe",
        r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\UplayWebCore.exe",
    ] {
        assert!(
            verdict(
                &norm_path(blocked),
                "",
                None,
                false,
                (&[], root.as_deref(), &[]),
                (true, false),
            )
            .is_err(),
            "{blocked}"
        );
    }
}

#[test]
fn follows_self_extracting_children_in_temp_before_sdk() {
    let root = norm_dir(r"D:\Games\Some Game");
    let temps = vec![norm_dir(r"C:\Users\player\AppData\Local\Temp").unwrap()];
    // Self-extracting wrapper (e.g. IExpress, 7-Zip SFX, single-file bundle)
    // unpacking the real game into %TEMP% before any SDK loads.
    assert_eq!(
        verdict(
            &norm_path(r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\game.exe"),
            "",
            None,
            false,
            (&[], root.as_deref(), &temps),
            (false, false),
        ),
        Ok(Follow::HandOver)
    );
    assert_eq!(
        verdict(
            &norm_path(r"C:\Users\player\AppData\Local\Temp\unpacked.exe"),
            "",
            None,
            false,
            (&[], root.as_deref(), &temps),
            (false, false),
        ),
        Ok(Follow::HandOver)
    );
    // Once this process is already the game (SDK loaded), temp children are left alone.
    assert!(
        verdict(
            &norm_path(r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\game.exe"),
            "",
            None,
            false,
            (&[], root.as_deref(), &temps),
            (true, false),
        )
        .is_err()
    );
    // Installers, crash reporters, helpers, and anti-cheat in %TEMP% are still never followed.
    for blocked in [
        r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\setup.exe",
        r"C:\Users\player\AppData\Local\Temp\vcredist_x64.exe",
        r"C:\Users\player\AppData\Local\Temp\CrashHandler.exe",
        r"C:\Users\player\AppData\Local\Temp\start_protected_game.exe",
    ] {
        assert!(
            verdict(
                &norm_path(blocked),
                "",
                None,
                false,
                (&[], root.as_deref(), &temps),
                (false, false),
            )
            .is_err(),
            "{blocked}"
        );
    }
    // Prefix boundary: a sibling folder starting with the temp path is not temp.
    assert!(
        verdict(
            &norm_path(r"C:\Users\player\AppData\Local\Temp2\game.exe"),
            "",
            None,
            false,
            (&[], root.as_deref(), &temps),
            (false, false),
        )
        .is_err()
    );
    // Packaged games follow temp-unpacked children too, while no-root/no-package doesn't.
    let packages = vec![norm_dir(r"C:\XboxGames\Some Game\Content").unwrap()];
    assert_eq!(
        verdict(
            &norm_path(r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\game.exe"),
            "",
            None,
            false,
            (&packages, None, &temps),
            (false, false),
        ),
        Ok(Follow::HandOver)
    );
    assert!(
        verdict(
            &norm_path(r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\game.exe"),
            "",
            None,
            false,
            (&[], None, &temps),
            (false, false),
        )
        .is_err()
    );

    // Overly broad temp candidates (roots, relative paths, %WINDIR%, %USERPROFILE%) are rejected.
    let win = Some(r"C:\Windows");
    let prof = Some(r"C:\Users\player");
    assert_eq!(
        safe_temp_dir(r"C:\Users\player\AppData\Local\Temp", win, prof).as_deref(),
        Some(r"c:\users\player\appdata\local\temp\")
    );
    assert_eq!(
        safe_temp_dir(r"\\server\share\temp", win, prof).as_deref(),
        Some(r"\\server\share\temp\")
    );
    for bad in [
        r"C:\",
        r"\\server\share",
        "tmp",
        ".",
        r"\temp",
        r"C:\Windows",
        r"C:\Users\player",
    ] {
        assert!(safe_temp_dir(bad, win, prof).is_none(), "{bad}");
    }
}

#[test]
fn never_follows_anti_cheat_installers_or_crash_reporters() {
    let root = r"D:\Games\Some Game";
    for image in [
        r"D:\Games\Some Game\start_protected_game.exe",
        r"D:\Games\Some Game\EasyAntiCheat\EasyAntiCheat_EOS_Setup.exe",
        r"D:\Games\Some Game\Game_BE.exe",
        r"D:\Games\Some Game\BattlEye\BEService_x64.exe",
        r"D:\Games\Some Game\_CommonRedist\vcredist\2019\VC_redist.x64.exe",
        r"D:\Games\Some Game\Redist\something.exe",
        r"D:\Games\Some Game\Engine\Extras\Redist\en-us\UE4PrereqSetup_x64.exe",
        r"D:\Games\Some Game\DXSETUP.exe",
        r"D:\Games\Some Game\unins000.exe",
        r"D:\Games\Some Game\Engine\Binaries\Win64\CrashReportClient.exe",
        r"D:\Games\Some Game\UnityCrashHandler64.exe",
        r"D:\Games\Some Game\BsSndRpt64.exe",
        r"D:\Games\Some Game\CrashSender1403.exe",
        r"D:\Games\Some Game\CefSharp.BrowserSubprocess.exe",
        r"D:\Games\Some Game\QtWebEngineProcess.exe",
        r"D:\Games\Some Game\GameGuard\GameMon.des",
        r"D:\Games\Some Game\xigncode\x3.xem",
    ] {
        assert!(!follows(image, root, false), "{image}");
    }
    assert!(
        follows(r"D:\Games\Some Game\Sentry Tower.exe", root, false),
        "a game's own name"
    );
    assert!(
        follows(r"D:\Games\Some Game\Upcoming.exe", root, false),
        "a game's own name"
    );
    // Even when following everything.
    assert!(
        verdict(
            &norm_path(r"C:\x\start_protected_game.exe"),
            "",
            None,
            true,
            (&[], None, &[]),
            (false, false),
        )
        .is_err()
    );
    assert!(
        verdict(
            &norm_path(r"C:\x\Game.exe"),
            "",
            None,
            true,
            (&[], None, &[]),
            (false, false),
        )
        .is_ok()
    );
}

#[test]
fn packaged_games_follow_their_package() {
    let packages = vec![norm_dir(r"C:\XboxGames\Some Game\Content").unwrap()];
    assert_eq!(
        verdict(
            &norm_path(r"C:\XboxGames\Some Game\Content\Game.exe"),
            "",
            None,
            false,
            (&packages, None, &[]),
            (false, false),
        ),
        Ok(Follow::HandOver)
    );
    assert_eq!(
        verdict(
            &norm_path(r"C:\XboxGames\Some Game\Content\GameServer.exe"),
            "",
            None,
            false,
            (&packages, None, &[]),
            (true, false),
        ),
        Ok(Follow::CompanionServer)
    );
    assert!(
        verdict(
            &norm_path(r"C:\Windows\GamingServicesUI.exe"),
            "",
            None,
            false,
            (&packages, None, &[]),
            (false, false),
        )
        .is_err()
    );
}

#[test]
fn companion_env_strips_ui_and_injects_server_vars() {
    let raw = "Z_LAST=1\0PATH=C:\\Win\0PEERPARTY_ACTIVE=1\0peerparty_pipe=\\\\.\\pipe\\x\0PEERPARTY_INSTANCE={}\0PEERPARTY_INPUT_SHM=shm\0PEERPARTY_DMABUF_SOCK=/tmp/s\0PEERPARTY_VK_LAYER=1\0PEERPARTY_SAVE_WATCH=1\0PEERPARTY_COPY_SAVES=1\0PEERPARTY_PUBLIC=1\0PEERPARTY_PLAYER_SLOT=1\0PEERPARTY_GAME=old\0\0";
    let wide: Vec<u16> = raw.encode_utf16().collect();
    let extras = [
        ("PEERPARTY_DEDICATED", "1".to_string()),
        ("PEERPARTY_GAME", "terraria".to_string()),
        ("PEERPARTY_COMPANION_OF", "a1b2c3".to_string()),
    ];
    // SAFETY: `wide` is a double-NUL-terminated UTF-16 environment block.
    let out = unsafe { companion_block(wide.as_ptr(), &extras, |s, o| o.extend(s.encode_utf16())) };
    let text = String::from_utf16_lossy(&out);
    let entries: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
    assert!(entries.contains(&"PATH=C:\\Win"));
    assert!(entries.contains(&"PEERPARTY_ACTIVE=1"));
    assert!(entries.contains(&"PEERPARTY_PLAYER_SLOT=1"));
    assert!(entries.contains(&"PEERPARTY_DEDICATED=1"));
    assert!(entries.contains(&"PEERPARTY_GAME=terraria"));
    assert!(entries.contains(&"PEERPARTY_COMPANION_OF=a1b2c3"));
    assert!(
        !entries
            .iter()
            .any(|e| e.to_ascii_uppercase().starts_with("PEERPARTY_PIPE="))
    );
    assert!(!entries.iter().any(|e| e.starts_with("PEERPARTY_INSTANCE=")));
    assert!(
        !entries
            .iter()
            .any(|e| e.starts_with("PEERPARTY_INPUT_SHM="))
    );
    assert!(
        !entries
            .iter()
            .any(|e| e.starts_with("PEERPARTY_DMABUF_SOCK="))
    );
    assert!(!entries.iter().any(|e| e.starts_with("PEERPARTY_VK_LAYER=")));
    assert!(
        !entries
            .iter()
            .any(|e| e.starts_with("PEERPARTY_SAVE_WATCH="))
    );
    assert!(
        !entries
            .iter()
            .any(|e| e.starts_with("PEERPARTY_COPY_SAVES="))
    );
    assert!(!entries.iter().any(|e| e.starts_with("PEERPARTY_PUBLIC=")));
    assert!(!entries.contains(&"PEERPARTY_GAME=old"));
    // Sorted case-insensitively by key (PATH < PEERPARTY_* < Z_LAST).
    let pos = |k: &str| entries.iter().position(|e| e.starts_with(k)).unwrap();
    assert!(pos("PATH=") < pos("PEERPARTY_ACTIVE="));
    assert!(pos("PEERPARTY_COMPANION_OF=") < pos("PEERPARTY_DEDICATED="));
    assert!(pos("PEERPARTY_PLAYER_SLOT=") < pos("Z_LAST="));

    // ANSI block + empty-result double-NUL termination.
    let ansi = b"PEERPARTY_PIPE=x\0KEEP=1\0\0";
    let out_ansi =
        // SAFETY: `ansi` is a double-NUL-terminated ANSI environment block.
        unsafe { companion_block(ansi.as_ptr(), &[], |s, o| o.extend_from_slice(s.as_bytes())) };
    assert_eq!(out_ansi, b"KEEP=1\0\0");
    let all_stripped = b"PEERPARTY_PIPE=x\0\0";
    // SAFETY: `all_stripped` is a double-NUL-terminated ANSI environment block.
    let out_empty = unsafe {
        companion_block(all_stripped.as_ptr(), &[], |s, o| {
            o.extend_from_slice(s.as_bytes());
        })
    };
    assert_eq!(out_empty, b"\0\0");

    // Server CLI flag edge cases.
    assert!(has_server_arg(r#""Game.exe" -dedicated"#));
    assert!(has_server_arg(r#""Game.exe" -SERVER"#));
    assert!(has_server_arg(r#""Game.exe" "-headless""#));
    assert!(!has_server_arg(r#""Game.exe" -windowed"#));
    assert!(!has_server_arg(r#""Game.exe" -servername foo"#));
    assert!(!has_server_arg(r#""Game.exe" -server=1"#));

    // Additional verdict edge cases: PEERPARTY_FOLLOW=1 + sdk_seen, and pre-SDK server exe.
    let root = norm_dir(r"D:\Games\Some Game");
    assert_eq!(
        verdict(
            &norm_path(r"D:\Games\Some Game\TerrariaServer.exe"),
            "",
            None,
            false,
            (&[], root.as_deref(), &[]),
            (false, false),
        ),
        Ok(Follow::HandOver)
    );
    assert_eq!(
        verdict(
            &norm_path(r"C:\Other\TerrariaServer.exe"),
            "",
            None,
            true,
            (&[], None, &[]),
            (true, false),
        ),
        Ok(Follow::CompanionServer)
    );
    assert_eq!(
        verdict(
            &norm_path(r"C:\Other\Tool.exe"),
            "",
            None,
            true,
            (&[], None, &[]),
            (true, false),
        ),
        Ok(Follow::HandOver)
    );
    assert!(
        verdict(
            &norm_path(r"C:\Other\TerrariaServer.exe"),
            "",
            None,
            false,
            (&[], root.as_deref(), &[]),
            (true, false),
        )
        .is_err()
    );
}

#[test]
fn finds_unreal_starter_folders() {
    let base = std::env::temp_dir().join(format!("peerparty-unreal-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let game = base.join("Game");
    fs::create_dir_all(game.join("Engine").join("Binaries")).unwrap();
    let bin = game.join("Proj").join("Binaries").join("Win64");
    fs::create_dir_all(&bin).unwrap();
    // No Shipping exe yet: not a starter's folder.
    assert!(!is_unreal_starter_dir(&game));
    fs::write(bin.join("Proj-Win64-Shipping.exe"), b"").unwrap();
    assert!(is_unreal_starter_dir(&game));
    // The game's own folder, and a folder without Engine, aren't.
    assert!(!is_unreal_starter_dir(&bin));
    fs::remove_dir_all(game.join("Engine")).unwrap();
    assert!(!is_unreal_starter_dir(&game));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn pe_imports_dll_detects_static_xlive_import() {
    let dir = std::env::temp_dir().join(format!("peerparty-pe-imp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // Build a minimal PE32 with one section (.rdata at RVA 0x1000, file offset 0x200)
    // holding an IMAGE_IMPORT_DESCRIPTOR array and DLL name string.
    let make_pe32 = |dll_name: &[u8]| -> Vec<u8> {
        let mut buf = vec![0u8; 0x400];
        buf[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes()); // MZ
        let lfanew: usize = 0x80;
        buf[0x3C..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
        buf[lfanew..lfanew + 4].copy_from_slice(b"PE\0\0");
        buf[lfanew + 6..lfanew + 8].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections = 1
        let opt_size: u16 = 224;
        buf[lfanew + 20..lfanew + 22].copy_from_slice(&opt_size.to_le_bytes());
        let opt = lfanew + 24;
        buf[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes()); // PE32 magic
        buf[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
        buf[opt + 104..opt + 108].copy_from_slice(&0x1000u32.to_le_bytes()); // Import RVA
        buf[opt + 108..opt + 112].copy_from_slice(&40u32.to_le_bytes()); // Import Size
        let sec = opt + opt_size as usize;
        buf[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes()); // VirtualSize
        buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
        buf[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfRawData
        buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData
        // Import descriptor 0 at file offset 0x200: Name RVA = 0x1040 (file offset 0x240)
        buf[0x200 + 12..0x200 + 16].copy_from_slice(&0x1040u32.to_le_bytes());
        buf[0x240..0x240 + dll_name.len()].copy_from_slice(dll_name);
        buf
    };

    let with_xlive = dir.join("with.exe");
    fs::write(&with_xlive, make_pe32(b"XLIVE.DLL\0")).unwrap();
    assert!(pe_imports_dll(&with_xlive, "xlive.dll"));

    let without_xlive = dir.join("without.exe");
    fs::write(&without_xlive, make_pe32(b"kernel32.dll\0")).unwrap();
    assert!(!pe_imports_dll(&without_xlive, "xlive.dll"));

    let empty = dir.join("empty.exe");
    fs::write(&empty, b"not a pe").unwrap();
    assert!(!pe_imports_dll(&empty, "xlive.dll"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn state_lifecycle_and_reset() {
    STATE.reset();
    assert!(!was_followed());
    assert!(!sdk_seen());
    assert!(!starter_pending());

    STATE.push_grant(42, 0x1234, false);
    assert!(starter_pending());
    STATE.retain_grants_without(99);
    assert!(starter_pending());
    assert_eq!(STATE.remove_grant(42), Some(0x1234));
    assert_eq!(STATE.remove_grant(42), None);
    assert!(!starter_pending());

    STATE.push_grant(7, 0x5678, false);
    assert!(starter_pending());
    assert!(!STATE.mark_sdk_seen());
    assert!(sdk_seen());
    assert!(!starter_pending());
    assert!(STATE.mark_sdk_seen());

    STATE.mark_followed();
    assert!(was_followed());
    assert!(!STATE.claim_grant());
    assert!(STATE.claim_grant());

    STATE.reset();
    assert!(!was_followed());
    assert!(!sdk_seen());
    assert!(!starter_pending());
    assert!(!STATE.claim_grant());
    STATE.reset();
}

#[test]
fn follows_java_runtime_outside_root_before_sdk_loads() {
    let root = Some(r"c:\games\launcher\");
    let javaw = r"c:\program files\java\bin\javaw.exe";
    let java = r"c:\users\me\appdata\roaming\runtime\bin\java.exe";

    assert_eq!(
        verdict(javaw, "", None, false, (&[], root, &[]), (false, false)),
        Ok(Follow::HandOver)
    );
    assert_eq!(
        verdict(java, "", None, false, (&[], None, &[]), (false, false)),
        Ok(Follow::HandOver)
    );
    // Once a game SDK has loaded, external Java runtimes are no longer followed.
    assert!(verdict(javaw, "", None, false, (&[], root, &[]), (true, false)).is_err());
    // Unrelated programs outside the game's folder are still not followed.
    assert!(
        verdict(
            r"c:\program files\other\tool.exe",
            "",
            None,
            false,
            (&[], root, &[]),
            (false, false),
        )
        .is_err()
    );
}

#[test]
fn follows_colocated_sdk_helpers_after_sdk_loads() {
    let root = norm_dir(r"D:\Games\Some Game");
    let helper = norm_path(r"D:\Games\Some Game\resources\social\win32-x64\social-helper.exe");

    // After the parent loads an SDK, a co-located SDK helper inside the game tree
    // is followed as SdkHelper (no hand-over, no dedicated-server flag).
    assert_eq!(
        verdict(
            &helper,
            "",
            None,
            false,
            (&[], root.as_deref(), &[]),
            (true, true),
        ),
        Ok(Follow::SdkHelper)
    );
    // Without a co-located SDK DLL, unrelated tools remain unfollowed after sdk_seen.
    assert!(
        verdict(
            &helper,
            "",
            None,
            false,
            (&[], root.as_deref(), &[]),
            (true, false),
        )
        .is_err()
    );
    // Before sdk_seen, a child inside the game tree follows as normal HandOver.
    assert_eq!(
        verdict(
            &helper,
            "",
            None,
            false,
            (&[], root.as_deref(), &[]),
            (false, true),
        ),
        Ok(Follow::HandOver)
    );
    // Packaged games also follow co-located SDK helpers after sdk_seen.
    let packages = vec![norm_dir(r"C:\XboxGames\Some Game\Content").unwrap()];
    assert_eq!(
        verdict(
            &norm_path(r"C:\XboxGames\Some Game\Content\social\helper.exe"),
            "",
            None,
            false,
            (&packages, None, &[]),
            (true, true),
        ),
        Ok(Follow::SdkHelper)
    );
    // Denylisted executables are never followed even if co-located with an SDK DLL.
    for blocked in [
        r"D:\Games\Some Game\resources\social\crashpad_handler.exe",
        r"D:\Games\Some Game\resources\social\UnityCrashHandler64.exe",
        r"D:\Games\Some Game\resources\social\CefSharp.BrowserSubprocess.exe",
        r"D:\Games\Some Game\resources\social\start_protected_game.exe",
    ] {
        assert!(
            verdict(
                &norm_path(blocked),
                "",
                None,
                false,
                (&[], root.as_deref(), &[]),
                (true, true),
            )
            .is_err(),
            "{blocked}"
        );
    }
    // Co-located SDK helpers outside the game root are still rejected.
    assert!(
        verdict(
            &norm_path(r"C:\Other\social-helper.exe"),
            "",
            None,
            false,
            (&[], root.as_deref(), &[]),
            (true, true),
        )
        .is_err()
    );
    // Companion server classification takes precedence over SdkHelper.
    assert_eq!(
        verdict(
            &norm_path(r"D:\Games\Some Game\GameServer.exe"),
            "",
            None,
            false,
            (&[], root.as_deref(), &[]),
            (true, true),
        ),
        Ok(Follow::CompanionServer)
    );
}

#[test]
fn dir_has_sdk_dll_detects_known_sdks() {
    let base = std::env::temp_dir().join(format!("peerparty-sdk-dir-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let exe = base.join("helper.exe");
    fs::write(&exe, b"").unwrap();
    assert!(!dir_has_sdk_dll(&exe.to_string_lossy()));
    fs::write(base.join("custom_audio.dll"), b"").unwrap();
    assert!(!dir_has_sdk_dll(&exe.to_string_lossy()));
    for dll in [
        "discord_partner_sdk.dll",
        "discord_game_sdk.dll",
        "EOSSDK-Win64-Shipping.dll",
        "steam_api64.dll",
        "PlayFabParty.dll",
    ] {
        let p = base.join(dll);
        fs::write(&p, b"").unwrap();
        assert!(dir_has_sdk_dll(&exe.to_string_lossy()), "{dll}");
        let _ = fs::remove_file(&p);
    }
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn external_launcher_hands_over_to_in_tree_game_even_after_sdk() {
    let root = norm_dir(r"D:\Games\Some Game");
    let r = root.as_deref();
    let game = norm_path(r"D:\Games\Some Game\bin\game.exe");
    let ext = norm_path(r"C:\Program Files (x86)\StoreBridge\launcher.exe");
    let in_tree = norm_path(r"D:\Games\Some Game\game.exe");
    let helper = norm_path(r"D:\Games\Some Game\resources\social\social-helper.exe");
    let server = norm_path(r"D:\Games\Some Game\GameServer.exe");
    let pkgs = vec![norm_dir(r"C:\XboxGames\Some Game\Content").unwrap()];
    let pkg_game = norm_path(r"C:\XboxGames\Some Game\Content\game.exe");
    let v =
        |p, me, pk: &[String], rt, col| verdict(p, "", Some(me), false, (pk, rt, &[]), (true, col));
    assert_eq!(v(&game, &ext, &[], r, true), Ok(Follow::HandOver));
    assert_eq!(v(&game, &ext, &[], r, false), Ok(Follow::HandOver));
    assert_eq!(v(&pkg_game, &ext, &pkgs, None, true), Ok(Follow::HandOver));
    assert_eq!(v(&server, &ext, &[], r, true), Ok(Follow::CompanionServer));
    assert_eq!(v(&helper, &in_tree, &[], r, true), Ok(Follow::SdkHelper));
    let temps = vec![norm_dir(r"C:\TempRoot").unwrap()];
    let jre = norm_path(r"C:\Program Files\Java\jre\bin\javaw.exe");
    let sfx = norm_path(r"C:\TempRoot\sfx123\game.exe");
    let vt = |p, me, col| verdict(p, "", Some(me), false, (&[], r, &temps), (true, col));
    assert_eq!(vt(&helper, &jre, true), Ok(Follow::SdkHelper));
    assert!(vt(&game, &jre, false).is_err());
    assert_eq!(vt(&helper, &sfx, true), Ok(Follow::SdkHelper));
    assert!(vt(&game, &sfx, false).is_err());
    assert!(super::types::is_helper_exe_name("GameLaunchHelper.exe"));
    assert!(super::types::is_helper_exe_name("UbisoftGameLauncher.exe"));
    assert!(!super::types::is_helper_exe_name("game.exe"));
}

#[test]
fn wrapper_launcher_shares_overlay_with_external_library_game() {
    use super::env::override_block;
    use super::filter::{game_library_root, is_wrapper_launcher};

    let root = norm_dir(r"Z:\bridge");
    let r = root.as_deref();
    let wrapper = norm_path(r"Z:\bridge\app-launcher.exe");
    let bridge_exe = norm_path(r"Z:\bridge\app_bridge.exe");
    let non_wrapper = norm_path(r"Z:\bridge\app.exe");
    let ext_game = norm_path(r"G:\SteamLibrary\steamapps\common\SampleDir\Game.exe");
    let ext_nested = norm_path(r"G:\SteamLibrary\steamapps\common\SampleDir\bin\Game.x64.exe");
    let ext_lib = norm_dir(r"G:\SteamLibrary\steamapps\common\SampleDir");
    let v = |p, me, rt, sdk| verdict(p, "", Some(me), false, (&[], rt, &[]), (sdk, false));

    assert!(is_wrapper_launcher(&wrapper) && is_wrapper_launcher(&bridge_exe));
    assert!(!is_wrapper_launcher(&non_wrapper));
    assert_eq!(game_library_root(&ext_game).as_deref(), ext_lib.as_deref());
    assert_eq!(
        game_library_root(&ext_nested).as_deref(),
        ext_lib.as_deref()
    );
    let top = norm_path(r"G:\SteamLibrary\steamapps\common\top.exe");
    let other = norm_path(r"G:\Games\Other\Game.exe");
    assert_eq!(game_library_root(&top), None);
    assert_eq!(game_library_root(&other), None);

    // Wrapper launcher spawning external library game returns Share (before & after SDK).
    for sdk in [false, true] {
        assert_eq!(v(&ext_game, &wrapper, r, sdk), Ok(Follow::Share));
        assert_eq!(v(&ext_nested, &bridge_exe, r, sdk), Ok(Follow::Share));
    }
    // Same child spawning a grandchild inside its updated library root uses HandOver.
    let in_lib_parent = norm_path(r"G:\SteamLibrary\steamapps\common\SampleDir\Game.exe");
    assert_eq!(
        v(&ext_nested, &in_lib_parent, ext_lib.as_deref(), false),
        Ok(Follow::HandOver)
    );
    // Non-wrapper exes outside game_root and wrappers inside the same library stay rejected.
    let lib_wrapper = norm_path(r"G:\SteamLibrary\steamapps\common\SampleDir\sub-launcher.exe");
    assert!(v(&ext_game, &non_wrapper, r, false).is_err());
    assert!(v(&ext_game, &lib_wrapper, r, false).is_err());
    // `never_followed` remains strictly blocked inside steamapps\common\<Dir>\.
    for blocked in [
        r"G:\SteamLibrary\steamapps\common\SampleDir\start_protected_game.exe",
        r"G:\SteamLibrary\steamapps\common\SampleDir\CrashReportClient.exe",
        r"G:\SteamLibrary\steamapps\common\SampleDir\CefSharp.BrowserSubprocess.exe",
        r"G:\SteamLibrary\steamapps\common\SampleDir\msedgewebview2.exe",
        r"G:\SteamLibrary\steamapps\common\SampleDir\DXSETUP.exe",
        r"G:\SteamLibrary\steamapps\common\SampleDir\_CommonRedist\vcredist_x64.exe",
    ] {
        let b = norm_path(blocked);
        assert!(
            verdict(&b, "", Some(&wrapper), false, (&[], r, &[]), (false, false)).is_err(),
            "{blocked}"
        );
    }
    // `share_overrides` always sets SHARE_OVERLAY=1 and adds GAME_ROOT for library paths.
    let lib_ov = super::env::share_overrides(&ext_game);
    let share_kv = (peerparty_protocol::env::SHARE_OVERLAY, "1".to_string());
    let root_kv = (
        peerparty_protocol::env::GAME_ROOT,
        r"g:\steamlibrary\steamapps\common\sampledir".to_string(),
    );
    assert!(lib_ov.contains(&share_kv) && lib_ov.contains(&root_kv));
    assert_eq!(
        super::env::share_overrides(r"G:\Games\Other\Game.exe"),
        vec![share_kv]
    );
    let raw = "A=1\0PEERPARTY_PIPE=p\0peerparty_game_root=Z:\\bridge\0PEERPARTY_IPC=tcp\0Z=9\0\0";
    let wide: Vec<u16> = raw.encode_utf16().collect();
    // SAFETY: double-NUL-terminated UTF-16 env block.
    let out = unsafe { override_block(wide.as_ptr(), &lib_ov, |s, o| o.extend(s.encode_utf16())) };
    let text = String::from_utf16_lossy(&out);
    let entries: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
    assert!(entries.contains(&"PEERPARTY_PIPE=p") && entries.contains(&"PEERPARTY_IPC=tcp"));
    assert!(entries.contains(&"PEERPARTY_SHARE_OVERLAY=1"));
    assert!(
        entries.contains(&"PEERPARTY_GAME_ROOT=g:\\steamlibrary\\steamapps\\common\\sampledir")
    );
    assert!(
        !entries
            .iter()
            .any(|e| e.starts_with("peerparty_game_root="))
    );
    let cw: Vec<u16> = "PEERPARTY_ACTIVE=1\0PEERPARTY_SHARE_OVERLAY=1\0\0"
        .encode_utf16()
        .collect();
    // SAFETY: double-NUL-terminated UTF-16 env block.
    let ct = unsafe { companion_block(cw.as_ptr(), &[], |s, o| o.extend(s.encode_utf16())) };
    let ct = String::from_utf16_lossy(&ct);
    assert!(ct.contains("PEERPARTY_ACTIVE=1") && !ct.contains("PEERPARTY_SHARE_OVERLAY="));
}
