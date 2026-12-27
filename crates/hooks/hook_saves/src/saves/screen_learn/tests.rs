use super::*;

fn rules(t: &str, w: u32, h: u32) -> Vec<Rule> {
    find_rules(t.as_bytes(), w, h)
}

fn pair(a: &str, b: &str) -> Rule {
    Rule::Pair(a.into(), b.into())
}

#[test]
fn saved_resolutions_are_recognised_on_sight() {
    let g = |t: &str| guess_rules(t.as_bytes());
    assert_eq!(
        g("[Display]\nWidth=1024\nHeight=768\n"),
        vec![pair("width", "height")]
    );
    assert_eq!(
        g("ResolutionWidth=1920\nResolutionHeight=1080\n"),
        vec![pair("resolutionwidth", "resolutionheight")]
    );
    assert_eq!(
        g("{\n \"video\": {\n  \"width\": 1280,\n  \"height\": 720\n }\n}"),
        vec![pair("width", "height")]
    );
    assert_eq!(
        g("<Graphics>\n<ScreenWidth>2560</ScreenWidth>\n<ScreenHeight>1440</ScreenHeight>\n"),
        vec![pair("screenwidth", "screenheight")]
    );
    assert_eq!(
        g("resolution = 1920x1080\n"),
        vec![Rule::Joined("resolution".into())]
    );
    assert_eq!(g("resx 1600\nresy 900\n"), vec![pair("resx", "resy")]);
    // Not a display mode, not about the screen, or not near enough.
    assert!(g("[Window]\nWidth=300\nHeight=200\n").is_empty());
    assert!(g("[Inventory]\nWidth=1024\nHeight=768\n").is_empty());
    assert!(g("Width=1024\nHeight=768\n").is_empty());
    assert!(g("IconWidth=1024\nIconHeight=768\n").is_empty());
    assert!(g("MaxScreenWidth=1920\nMaxScreenHeight=1080\n").is_empty());
    assert!(g("[Video]\nShadowWidth=2048\nShadowHeight=1024\n").is_empty());
    assert!(g("ScreenWidth=1920\n\n\n\n\nScreenHeight=1080\n").is_empty());
    assert!(
        g("screen = 1080x1920\n").is_empty(),
        "portrait: not a display mode as this reads it"
    );
    // Too many places: not telling.
    assert!(g("[Video]\nAWidth=1920\nAHeight=1080\nBWidth=1280\nBHeight=720\nCWidth=1600\nCHeight=900\n").is_empty());
    // A place that also holds something else isn't a resolution.
    assert!(g("[Display]\nWidth=1024\nHeight=768\n[Display]\nWidth=64\nHeight=64\n").is_empty());
}

#[test]
fn registry_values_are_recognised_on_sight() {
    assert_eq!(guess_reg_side("screenwidth"), Some(true));
    assert_eq!(guess_reg_side("resolutionheight"), Some(false));
    assert_eq!(guess_reg_side("resx"), Some(true));
    assert_eq!(guess_reg_side("res_y"), Some(false));
    assert_eq!(guess_reg_side("windowsizex"), Some(true));
    for n in [
        "width",
        "windowposx",
        "windowx",
        "iconwidth",
        "screenmanager resolution width_h182942802",
        "resourcewidth",
        "maxscreenwidth",
        "volume",
    ] {
        assert_eq!(guess_reg_side(n), None, "{n}");
    }
    assert!(display_mode(1920, 1080) && display_mode(1280, 1024) && display_mode(5120, 1440));
    assert!(!display_mode(1080, 1920) && !display_mode(320, 240) && !display_mode(8192, 4320));
}

#[test]
fn settings_files_are_told_by_name() {
    for p in [
        r"C:\G\settings.ini",
        r"C:\G\Video.json",
        r"C:\Users\a\Documents\G\user.cfg",
        r"D:\G\GraphicsSettings.xml",
        r"C:\G\config",
    ] {
        assert!(settings_named(p), "{p}");
    }
    for p in [
        r"C:\G\data\items.json",
        r"C:\G\readme.txt",
        r"C:\G\level.dat",
        r"\\server\g\settings.ini",
    ] {
        assert!(!settings_named(p), "{p}");
    }
}

#[test]
fn width_and_height_keys_are_paired() {
    for (a, b) in [
        ("screenwidth", "screenheight"),
        ("width", "height"),
        ("resolutionsizex", "resolutionsizey"),
        ("resx", "resy"),
        ("x_res", "y_res"),
        ("setting.defaultres", "setting.defaultresheight"),
        ("iresw", "iresh"),
        ("windowwidth", "windowheight"),
    ] {
        assert!(pair_of(a, b), "{a}/{b}");
    }
    for (a, b) in [
        ("windowx", "windowy"),
        ("posx", "posy"),
        ("x", "y"),
        ("w", "h"),
        ("uireferencewidth", "uireferenceheight"),
        ("shadowmapwidth", "shadowmapheight"),
        ("maxwidth", "maxheight"),
        ("width", "width"),
        ("screenwidth", "windowheight"),
    ] {
        assert!(!pair_of(a, b), "{a}/{b}");
    }
}

#[test]
fn resolutions_are_found_in_common_formats() {
    // INI.
    assert_eq!(
        rules(
            "[Display]\r\nScreenWidth=1024\r\nScreenHeight=768\r\nFullscreen=1\r\n",
            1024,
            768
        ),
        vec![pair("screenwidth", "screenheight")]
    );
    // XML elements and attributes.
    assert_eq!(
        rules(
            "<Video>\n  <Width>1280</Width>\n  <Height>720</Height>\n</Video>\n",
            1280,
            720
        ),
        vec![pair("width", "height")]
    );
    assert_eq!(
        rules(
            r#"<Resolution width="1920" height="1080" refresh="60"/>"#,
            1920,
            1080
        ),
        vec![pair("width", "height")]
    );
    // JSON, on one line and nested.
    assert_eq!(
        rules(
            r#"{"graphics":{"resX":1600,"resY":900,"vsync":true}}"#,
            1600,
            900
        ),
        vec![pair("resx", "resy")]
    );
    assert_eq!(
        rules(
            "{\n  \"Resolution\": [1920, 1080],\n  \"Quality\": 3\n}",
            1920,
            1080
        ),
        vec![Rule::Joined("resolution".into())]
    );
    // One value: an engine's options.txt, "WxH" strings, Source's cfg.
    assert_eq!(
        rules(
            "resolution                = 1024 768\r\nrefreshRate = 100 1\r\n",
            1024,
            768
        ),
        vec![Rule::Joined("resolution".into())]
    );
    assert_eq!(
        rules("ScreenMode=1\nResolution=\"1920x1080\"\n", 1920, 1080),
        vec![Rule::Joined("resolution".into())]
    );
    assert_eq!(
        rules(
            "\"setting.defaultres\"\t\t\"1920\"\n\"setting.defaultresheight\"\t\t\"1080\"\n",
            1920,
            1080
        ),
        vec![pair("setting.defaultres", "setting.defaultresheight")]
    );
    // YAML and Lua.
    assert_eq!(
        rules("display:\n  width: 2560\n  height: 1440\n", 2560, 1440),
        vec![pair("width", "height")]
    );
    assert_eq!(
        rules("screen_width = 800\nscreen_height = 600\n", 800, 600),
        vec![pair("screen_width", "screen_height")]
    );
}

#[test]
fn other_sizes_and_numbers_are_not_taken() {
    // Not the frames' size, or only one side of it.
    assert!(rules("Width=1024\nHeight=600\n", 1024, 768).is_empty());
    // Sizes of other things.
    assert!(rules("ShadowMapWidth=1024\nShadowMapHeight=768\nUIReferenceWidth=1024\nUIReferenceHeight=768\n", 1024, 768).is_empty());
    assert!(
        rules(
            "MaxWidth=1024\nMaxHeight=768\nWindowPosX=1024\nWindowPosY=768\n",
            1024,
            768
        )
        .is_empty()
    );
    // A list of modes, decimals, numbers inside names, negatives.
    assert!(rules("modes = 1024 768 1280 720\n", 1024, 768).is_empty());
    assert!(rules("Width=1024.5\nHeight=768.0\n", 1024, 768).is_empty());
    assert!(rules("tex1024=1\nb768=2\nWidth=-1024\nHeight=-768\n", 1024, 768).is_empty());
    // A joined value on a key that isn't the screen's.
    assert!(rules("aspect = 1024 768\n", 1024, 768).is_empty());
    // The two far apart.
    let far = format!("Width=1024\n{}Height=768\n", "x=1\n".repeat(60));
    assert!(rules(&far, 1024, 768).is_empty());
}

#[test]
fn learned_places_read_as_the_pane_and_go_back_on_write() {
    let real = "; video\r\n[Display]\r\nScreenWidth = 1024\r\nScreenHeight = 768\r\nGamma=1.2\r\n";
    let r = vec![pair("screenwidth", "screenheight")];
    let (view, changed) = apply(real.as_bytes(), &r, 1720, 1440);
    assert_eq!(
        String::from_utf8(view.clone()).unwrap(),
        real.replace("1024", "1720").replace("768", "1440")
    );
    assert_eq!(
        changed,
        vec!["screenwidth/screenheight 1024x768->1720x1440".to_owned()]
    );
    // The game writes the pane's back with a setting changed: its resolution goes back.
    let written = String::from_utf8(view)
        .unwrap()
        .replace("Gamma=1.2", "Gamma=1.5");
    let merged = restore(written.as_bytes(), real.as_bytes(), &r);
    assert_eq!(
        String::from_utf8(merged).unwrap(),
        real.replace("Gamma=1.2", "Gamma=1.5")
    );
    // No real file yet: kept as written.
    assert_eq!(restore(written.as_bytes(), b"", &r), written.as_bytes());
    // A value that isn't a screen size (0: "native", -1) isn't changed.
    let auto = "ScreenWidth=0\nScreenHeight=0\n";
    assert_eq!(apply(auto.as_bytes(), &r, 1720, 1440).0, auto.as_bytes());
    // Joined, keeping its separator.
    let j = vec![Rule::Joined("resolution".into())];
    assert_eq!(
        apply(b"Resolution=\"1920x1080\"\n", &j, 1720, 1440).0,
        b"Resolution=\"1720x1440\"\n"
    );
    assert_eq!(
        apply(b"resolution = 1024 768\n", &j, 1720, 1440).0,
        b"resolution = 1720 1440\n"
    );
}

#[test]
fn utf16_files_come_back_as_utf16() {
    let text = "[V]\r\nWidth=1024\r\nHeight=768\r\nName=Zo\u{eb}\r\n";
    let bytes: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let r = vec![pair("width", "height")];
    let (out, _) = view_bytes(&bytes, &r, 1720, 1440).unwrap();
    let want = text.replace("1024", "1720").replace("768", "1440");
    let want: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(want.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    assert_eq!(out, want);
    // Binary files aren't text.
    assert!(view_bytes(b"W\0i\0d\0t\0h\0", &r, 1720, 1440).is_none());
}

#[test]
fn settings_like_paths_and_cache_lines() {
    assert!(text_like(r"C:\Users\p\Documents\My Games\X\settings.ini"));
    assert!(text_like(r"\\?\C:\Games\X\config\video.JSON"));
    assert!(text_like(r"C:\Games\X\prefs"));
    assert!(!text_like(r"C:\Games\X\data.pak"));
    assert!(!text_like(r"\\.\pipe\x"));
    assert!(!text_like("CONIN$"));
    assert_eq!(
        file_id(
            r"C:\Users\p\AppData\Local\peerparty\saves\g\player-2\fs\Documents\My Games\X\cfg.ini"
        ),
        r"my games\x\cfg.ini"
    );
    assert_eq!(
        file_id(r"C:\Users\p\Cloud\Documents\My Games\X\cfg.ini"),
        r"my games\x\cfg.ini"
    );
    let l = parse_cache(
        "file\tmy games\\x\\cfg.ini\tpair\tscreenwidth\tscreenheight\nfile\tmy games\\x\\cfg.ini\tpair\tscreenwidth\tscreenheight\nfile\tbad\tpair\tw\th\textra\nfile\ta\\b\\c.txt\tjoined\tresolution\ntried\tid1\nconfirmed\tid2\nreg\tcompany\\game\twidth\theight\njunk\n",
    );
    assert_eq!(l.files.len(), 2, "duplicates once and rejects extra field");
    assert_eq!(l.tried.get("id1").copied(), Some(1));
    assert!(l.confirmed.contains("id2"));
    assert_eq!(
        l.regs,
        vec![(
            "company\\game".to_owned(),
            "width".to_owned(),
            "height".to_owned()
        )]
    );
    assert!(
        reg_sizeish("screenwidth")
            && reg_sizeish("resolution_h")
            && !reg_sizeish("screenmanager resolution width_h1")
            && !reg_sizeish("volume")
    );
}

#[test]
fn too_many_matches_are_counted() {
    let t = "A.Width=1024\nA.Height=768\nB.ScreenWidth=1024\nB.ScreenHeight=768\nC.ResX=1024\nC.ResY=768\nD.ViewWidth=1024\nD.ViewHeight=768\n";
    assert!(rules(t, 1024, 768).len() > MAX_RULES);
}
