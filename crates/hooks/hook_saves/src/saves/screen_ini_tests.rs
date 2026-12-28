use super::*;

const SAVED: &str = "[/Script/Game.MyGameUserSettings]\r\nbUseVSync=True\r\nResolutionSizeX=2560\r\nResolutionSizeY=1440\r\nLastUserConfirmedResolutionSizeX=2560\r\nLastUserConfirmedResolutionSizeY=1440\r\nWindowPosX=-1\r\nWindowPosY=-1\r\nFullscreenMode=0\r\nLastConfirmedFullscreenMode=0\r\nPreferredFullscreenMode=0\r\nVersion=5\r\n\r\n[ScalabilityGroups]\r\nsg.ShadowQuality=3\r\n";

#[test]
fn finds_unreal_settings_files_only() {
    assert!(is_settings_ini(
        r"C:\Users\p\AppData\Local\Lantern\Saved\Config\WindowsNoEditor\GameUserSettings.ini"
    ));
    assert!(is_settings_ini(
        r"\\?\C:\x\Saved\Config\Windows\gameusersettings.INI"
    ));
    assert!(is_settings_ini(
        "C:/x/Saved/Config/Windows/GameUserSettings.ini"
    ));
    assert!(!is_settings_ini(
        r"C:\x\Saved\Config\WindowsNoEditor\Engine.ini"
    ));
    assert!(!is_settings_ini(r"C:\x\Config\GameUserSettings.ini"));
    assert!(!is_settings_ini(
        r"C:\x\Lantern\Config\DefaultGameUserSettings.ini"
    ));
    assert!(!is_settings_ini("GameUserSettings.ini"));
}

#[test]
fn pane_reads_a_fullscreen_window_of_its_size() {
    let (view, changed) = pane_view(Kind::Unreal, SAVED, 1147, 1440);
    assert!(
        view.contains("ResolutionSizeX=1147\r\n")
            && view.contains("LastUserConfirmedResolutionSizeX=1147\r\n"),
        "{view}"
    );
    assert!(view.contains("ResolutionSizeY=1440\r\n"));
    assert!(
        view.contains("\r\nFullscreenMode=1\r\n")
            && view.contains("LastConfirmedFullscreenMode=1")
            && view.contains("PreferredFullscreenMode=1")
    );
    // Everything else as it was, line endings too.
    assert!(
        view.contains("WindowPosX=-1\r\n")
            && view.contains("sg.ShadowQuality=3\r\n")
            && view.contains("Version=5\r\n\r\n[Scal")
    );
    assert_eq!(view.len(), SAVED.len());
    // Two widths and three modes; the height is the pane's already.
    assert_eq!(changed.len(), 5, "{changed:?}");
    assert!(changed.contains(&"FullscreenMode 0->1".to_owned()));
    // Already the pane's: nothing to say.
    let (again, none) = pane_view(Kind::Unreal, &view, 1147, 1440);
    assert_eq!(again, view);
    assert!(none.is_empty());
}

#[test]
fn saved_settings_keep_the_single_window_screen() {
    let (view, _) = pane_view(Kind::Unreal, SAVED, 1147, 1440);
    // The game saves what it has, a graphics setting changed and the pane's place.
    let written = view
        .replace("sg.ShadowQuality=3", "sg.ShadowQuality=1")
        .replace("WindowPosX=-1", "WindowPosX=1720");
    let merged = restore(Kind::Unreal, &written, SAVED);
    assert_eq!(
        merged,
        SAVED.replace("sg.ShadowQuality=3", "sg.ShadowQuality=1")
    );
    // A value the real file never had isn't added: the engine's default stays.
    let fresh = restore(
        Kind::Unreal,
        "[S]\nFullscreenMode=1\nResolutionSizeX=1147\nbUseVSync=False\n",
        "",
    );
    assert_eq!(fresh, "[S]\nbUseVSync=False\n");
}

const OPTIONS: &str = "displayDamage             = true\r\nresolution                = 1024 768\r\nrefreshRate               = 100 1\r\nwindowPosition            = 0 0\r\nscreenMode                = 2\r\nsyncToRefresh             = true\r\n";

#[test]
fn finds_options_txt_settings_files_only() {
    assert!(is_options_txt(
        r"C:\Users\p\Cloud\Documents\My Games\Some Game\Settings\options.txt"
    ));
    assert!(is_options_txt(r"\\?\C:\x\Some Game\settings\Options.TXT"));
    assert!(is_options_txt(
        "C:/x/Other Game - Expansion/Settings/options.txt"
    ));
    assert!(!is_options_txt(r"C:\x\Some Game\options.txt"));
    assert!(!is_options_txt(r"C:\x\Some Game\Settings\keybindings.txt"));
    assert!(!is_options_txt(r"Settings\options.txt"));
    assert_eq!(
        settings_kind(r"C:\x\Some Game\Settings\options.txt"),
        Some(Kind::Options)
    );
    assert_eq!(
        settings_kind(r"C:\x\Saved\Config\Windows\GameUserSettings.ini"),
        Some(Kind::Unreal)
    );
    assert_eq!(settings_kind(r"C:\x\Saved\Config\Windows\Engine.ini"), None);
    // Our own copies of a file aren't taken for the game's.
    assert_eq!(
        settings_kind(r"C:\Users\p\AppData\Local\peerparty\screen\123\0-read1-options.txt"),
        None
    );
}

#[test]
fn options_txt_reads_the_pane_resolution_and_keeps_the_mode() {
    let (view, changed) = pane_view(Kind::Options, OPTIONS, 1720, 1440);
    assert!(
        view.contains("resolution                = 1720 1440\r\n"),
        "{view}"
    );
    // The window mode (borderless here), refresh rate and window place stay.
    assert!(
        view.contains("screenMode                = 2\r\n")
            && view.contains("refreshRate               = 100 1\r\n")
    );
    assert!(view.contains("windowPosition            = 0 0\r\n"));
    assert_eq!(changed, vec!["resolution 1024 768->1720 1440".to_owned()]);
    let (again, none) = pane_view(Kind::Options, &view, 1720, 1440);
    assert_eq!(again, view);
    assert!(none.is_empty());
    // A resolution that isn't two numbers isn't touched.
    let odd = "resolution = auto\n";
    assert_eq!(pane_view(Kind::Options, odd, 1720, 1440).0, odd);
    // Unreal's keys mean nothing in an options.txt, and the other way round.
    let unreal_like = "ResolutionSizeX=2560\nFullscreenMode=0\n";
    assert_eq!(
        pane_view(Kind::Options, unreal_like, 1720, 1440).0,
        unreal_like
    );
    assert_eq!(pane_view(Kind::Unreal, OPTIONS, 1720, 1440).0, OPTIONS);
}

#[test]
fn options_txt_saves_keep_the_single_window_resolution() {
    let (view, _) = pane_view(Kind::Options, OPTIONS, 1720, 1440);
    // The game saves a new window mode, the pane's place and a gameplay setting.
    let written = view
        .replace(
            "screenMode                = 2",
            "screenMode                = 0",
        )
        .replace(
            "windowPosition            = 0 0",
            "windowPosition            = 1720 0",
        )
        .replace(
            "displayDamage             = true",
            "displayDamage             = false",
        );
    let merged = restore(Kind::Options, &written, OPTIONS);
    assert_eq!(
        merged,
        OPTIONS
            .replace(
                "screenMode                = 2",
                "screenMode                = 0"
            )
            .replace(
                "displayDamage             = true",
                "displayDamage             = false"
            )
    );
    // No real file yet (a later player's first run): what it wrote is kept.
    let fresh = restore(
        Kind::Options,
        "resolution = 1720 1440\nscreenMode = 0\n",
        "",
    );
    assert_eq!(fresh, "resolution = 1720 1440\nscreenMode = 0\n");
}

#[test]
fn encodings_come_back_as_they_were() {
    for enc in [Enc::Utf16, Enc::Utf8Bom, Enc::Plain] {
        let b = encode(enc, "[S]\r\nName=Zoë\r\n");
        assert_eq!(decode(&b), Some((enc, "[S]\r\nName=Zoë\r\n".to_owned())));
    }
    assert_eq!(decode(&[0xFF, 0xFE, 0x41]), None);
    assert_eq!(decode(&[0x80, 0x81]), None);
}

#[test]
fn active_skips_when_no_target_rules_and_learning_inactive() {
    let none = ActiveFlags {
        unreal: false,
        options_txt: false,
        learned: false,
        has_learned_files: false,
        learning: false,
        guess: false,
        guess_active: false,
    };
    assert!(!active_with(Intent::Read, none));
    assert!(!active_with(Intent::Write, none));
    assert!(!active_with(Intent::Create, none));
    assert!(!active_with(Intent::Delete, none));

    // Learning only makes Read active, not Write/Create.
    let learn_only = ActiveFlags {
        learned: true,
        learning: true,
        ..none
    };
    assert!(active_with(Intent::Read, learn_only));
    assert!(!active_with(Intent::Write, learn_only));
    assert!(!active_with(Intent::Create, learn_only));

    // Learned file rules make Read/Write/Create active even when learning window ended.
    let learned_rules = ActiveFlags {
        learned: true,
        has_learned_files: true,
        ..none
    };
    assert!(active_with(Intent::Read, learned_rules));
    assert!(active_with(Intent::Write, learned_rules));
    assert!(active_with(Intent::Create, learned_rules));
    assert!(!active_with(Intent::Delete, learned_rules));

    // Exhausted guess with no hits is inactive; active guess is active.
    assert!(!active_with(
        Intent::Read,
        ActiveFlags {
            guess: true,
            guess_active: false,
            ..none
        }
    ));
    assert!(active_with(
        Intent::Read,
        ActiveFlags {
            guess: true,
            guess_active: true,
            ..none
        }
    ));

    // Built-in Unreal / options.txt targets activate Read/Write/Create.
    assert!(active_with(
        Intent::Read,
        ActiveFlags {
            unreal: true,
            ..none
        }
    ));
    assert!(active_with(
        Intent::Write,
        ActiveFlags {
            options_txt: true,
            ..none
        }
    ));
    assert!(active_with(
        Intent::WriteExisting,
        ActiveFlags {
            unreal: true,
            ..none
        }
    ));
}

#[test]
fn restore_keeps_first_seen_case_insensitive_value() {
    let before = "[/Script/Engine.GameUserSettings]\nResolutionSizeX=1920\nresolutionsizex=1280\nResolutionSizeY=1080\n";
    let written = "[/Script/Engine.GameUserSettings]\nRESOLUTIONSIZEX=800\nResolutionSizeY=600\nFullscreenMode=1\n";
    let restored = restore(Kind::Unreal, written, before);
    assert!(restored.contains("RESOLUTIONSIZEX=1920"), "got: {restored}");
    assert!(restored.contains("ResolutionSizeY=1080"), "got: {restored}");
    assert!(!restored.contains("FullscreenMode="), "got: {restored}");
}

#[test]
fn encode_utf8_bom_prepends_bom_bytes() {
    let encoded = encode(Enc::Utf8Bom, "abc");
    assert_eq!(encoded, vec![0xEF, 0xBB, 0xBF, b'a', b'b', b'c']);
    assert_eq!(encode(Enc::Utf8Bom, ""), vec![0xEF, 0xBB, 0xBF]);
}
