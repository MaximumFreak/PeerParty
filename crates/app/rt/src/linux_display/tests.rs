use super::*;

#[test]
fn parses_drm_and_mode_lines() {
    assert_eq!(parse_mode_line("1920x1080"), Some((1920, 1080, 60)));
    assert_eq!(parse_mode_line("2560x1440@144Hz"), Some((2560, 1440, 144)));
    assert_eq!(parse_mode_line("bad"), None);
    assert_eq!(clean_drm_connector("card0-HDMI-A-1"), "HDMI-A-1");
    assert_eq!(clean_drm_connector("card1-eDP-1"), "eDP-1");
    assert_eq!(xrr_mode_hz(148_500_000, 2200, 1125), 60);
    assert_eq!(xrr_mode_hz(594_000_000, 4400, 2250), 60);
    assert_eq!(
        parse_xft_dpi("Xcursor.size:\t24\nXft.dpi:\t144\n"),
        Some(144)
    );
    assert_eq!(parse_xft_dpi("Xft.dpi: 120.4\n"), Some(120));
    assert_eq!(parse_xft_dpi("Xcursor.size: 24\n"), None);
    assert_eq!(env_scale_dpi(Some("1.5"), None), Some(144));
    assert_eq!(env_scale_dpi(None, Some("2")), Some(192));
    assert_eq!(env_scale_dpi(Some("bad"), Some("0")), None);
    assert_eq!(
        effective_output_dpi(192, 2160),
        192,
        "4K TV keeps 200% KDE Xft.dpi"
    );
    assert_eq!(
        effective_output_dpi(192, 800),
        120,
        "Steam Deck 1280x800 clamps leaked 200% Xft.dpi"
    );
    assert_eq!(
        effective_output_dpi(96, 800),
        96,
        "100% DPI passes through unchanged"
    );
    assert_eq!(effective_output_dpi(144, 1080), 144, "1080p keeps 150% DPI");
    assert_eq!(
        effective_output_dpi(288, 2160),
        240,
        "ceiling caps at 2.5x (240 DPI)"
    );

    // Mock docked Steam Deck: portrait internal eDP-1 + external 1080p HDMI-A-1 + disabled DP-1.
    let dir = std::env::temp_dir().join(format!("peerparty-drm-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("card0-eDP-1")).unwrap();
    std::fs::write(dir.join("card0-eDP-1/status"), "connected\n").unwrap();
    std::fs::write(dir.join("card0-eDP-1/enabled"), "enabled\n").unwrap();
    std::fs::write(dir.join("card0-eDP-1/modes"), "800x1280\n").unwrap();

    std::fs::create_dir_all(dir.join("card0-HDMI-A-1")).unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/status"), "connected\n").unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/enabled"), "enabled\n").unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/modes"), "1920x1080\n1280x720\n").unwrap();

    std::fs::create_dir_all(dir.join("card0-DP-1")).unwrap();
    std::fs::write(dir.join("card0-DP-1/status"), "connected\n").unwrap();
    std::fs::write(dir.join("card0-DP-1/enabled"), "disabled\n").unwrap();
    std::fs::write(dir.join("card0-DP-1/modes"), "3840x2160\n").unwrap();

    let mons = read_drm_monitors(&dir);
    assert_eq!(mons.len(), 2, "disabled DP-1 is skipped");
    assert_eq!(mons[0].name, "eDP-1");
    assert_eq!(
        (
            mons[0].bounds.x,
            mons[0].bounds.width,
            mons[0].bounds.height,
            mons[0].primary
        ),
        (0, 1280, 800, true)
    );
    assert_eq!(mons[1].name, "HDMI-A-1");
    assert_eq!(
        (
            mons[1].bounds.x,
            mons[1].bounds.width,
            mons[1].bounds.height,
            mons[1].primary
        ),
        (1280, 1920, 1080, false)
    );
    let _ = std::fs::remove_dir_all(&dir);

    // Mirrored outputs at identical (0, 0, 1920, 1080) collapse to one entry, keeping primary.
    let mirrored = vec![
        MonitorInfo {
            bounds: MonitorBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                dpi: 96,
            },
            name: "eDP-1".into(),
            refresh_hz: 60,
            primary: false,
        },
        MonitorInfo {
            bounds: MonitorBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                dpi: 96,
            },
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: true,
        },
        MonitorInfo {
            bounds: MonitorBounds {
                x: 1920,
                y: 0,
                width: 1280,
                height: 800,
                dpi: 96,
            },
            name: "DP-1".into(),
            refresh_hz: 60,
            primary: false,
        },
    ];
    let deduped = dedupe_mirrored_monitors(mirrored);
    assert_eq!(deduped.len(), 2);
    assert_eq!(deduped[0].name, "HDMI-A-1");
    assert!(deduped[0].primary);
    assert_eq!(deduped[1].name, "DP-1");
}

#[test]
fn read_drm_monitors_clamps_high_dpi_on_small_panel() {
    let env_dpi = env_scale_dpi(Some("2"), None).unwrap_or(96);

    let dir = std::env::temp_dir().join(format!("peerparty-drm-dpi-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("card0-eDP-1")).unwrap();
    std::fs::write(dir.join("card0-eDP-1/status"), "connected\n").unwrap();
    std::fs::write(dir.join("card0-eDP-1/enabled"), "enabled\n").unwrap();
    std::fs::write(dir.join("card0-eDP-1/modes"), "800x1280\n").unwrap();

    std::fs::create_dir_all(dir.join("card0-HDMI-A-1")).unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/status"), "connected\n").unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/enabled"), "enabled\n").unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/modes"), "3840x2160\n").unwrap();

    let mons = read_drm_monitors_with_dpi(&dir, env_dpi);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(mons.len(), 2);
    assert_eq!(mons[0].name, "eDP-1");
    assert_eq!(
        mons[0].bounds.dpi,
        effective_output_dpi(192, 800),
        "800p internal panel clamps leaked 200% DPI"
    );
    assert_eq!(mons[0].bounds.dpi, 120);
    assert_eq!(mons[1].name, "HDMI-A-1");
    assert_eq!(
        mons[1].bounds.dpi, 192,
        "4K external display keeps 200% QT_SCALE_FACTOR"
    );
}

#[test]
fn per_output_fractional_dpi_and_edid_parsers() {
    // Wayland 1/120th snapping and rotation handling.
    assert!((wayland_fractional_scale(3840, 2160, 0, 2194, 1234, 2) - 1.75).abs() < 1e-4);
    assert!((wayland_fractional_scale(2560, 1440, 0, 2048, 1152, 2) - 1.25).abs() < 1e-4);
    assert!((wayland_fractional_scale(1920, 1080, 0, 1280, 720, 2) - 1.5).abs() < 1e-4);
    assert!((wayland_fractional_scale(1280, 800, 0, 1280, 800, 1) - 1.0).abs() < 1e-4);
    // Rotated portrait panel (800x1280 physical, 90° transform -> 1280x800 landscape).
    assert!((wayland_fractional_scale(800, 1280, 1, 1024, 640, 1) - 1.25).abs() < 1e-4);

    // KDE QT_SCREEN_SCALE_FACTORS & kdeglobals.
    let qt = parse_qt_screen_scale_factors("eDP-1=1;HDMI-A-1=2;DP-1=1.25;bad=xyz;=1.5");
    assert_eq!(lookup_connector_scale(&qt, "eDP-1"), Some(1.0));
    assert_eq!(lookup_connector_scale(&qt, "hdmi-a-1"), Some(2.0));
    assert_eq!(lookup_connector_scale(&qt, "DP-1"), Some(1.25));
    assert_eq!(lookup_connector_scale(&qt, "DP-2"), None);

    let kg = "[General]\nName=Plasma\n[KScreen]\nScreenScaleFactors=eDP-1=1;HDMI-A-1=1.75;\n[Other]\nFoo=1\n";
    let kg_scales = parse_kdeglobals_screen_scales(kg);
    assert_eq!(lookup_connector_scale(&kg_scales, "HDMI-A-1"), Some(1.75));
    assert_eq!(lookup_connector_scale(&kg_scales, "eDP-1"), Some(1.0));

    // Plasma 6 kwinoutputconfig.json.
    let kwin_json = r#"[
        {"name":"outputs","data":[
            {"connectorName":"eDP-1","scale":1.0},
            {"connectorName":"HDMI-A-1","scale":1.75},
            {"connectorName":"DP-1","scale":1.25}
        ]},
        {"name":"setups","data":[]}
    ]"#;
    let kwin_scales = parse_kwin_output_scales(kwin_json);
    assert_eq!(lookup_connector_scale(&kwin_scales, "HDMI-A-1"), Some(1.75));
    assert_eq!(lookup_connector_scale(&kwin_scales, "DP-1"), Some(1.25));

    // XRRGetCrtcTransform 16.16 fixed-point matrix.
    let one = 1 << 16;
    assert_eq!(xrr_transform_scale(one, one, one), None);
    let s125 = xrr_transform_scale((0.8 * 65536.0) as i32, (0.8 * 65536.0) as i32, one).unwrap();
    assert!((s125 - 1.25).abs() < 1e-3);

    // Priority chain: verified per-output scales bypass height clamping; global fallback clamps.
    assert_eq!(
        resolve_output_dpi(1080, Some(1.75), Some(2.0), None, None, 192),
        (168, true)
    );
    assert_eq!(
        resolve_output_dpi(800, None, Some(1.0), Some(1.5), None, 192),
        (96, true)
    );
    assert_eq!(
        resolve_output_dpi(1080, None, None, Some(1.5), None, 96),
        (144, true)
    );
    assert_eq!(
        resolve_output_dpi(1080, None, None, None, Some(1.25), 96),
        (120, true)
    );
    assert_eq!(
        resolve_output_dpi(800, None, None, None, None, 192),
        (120, false)
    );

    // Native Wayland backend selection predicate.
    assert!(want_native_wayland(Some("wayland-0"), false, None));
    assert!(
        !want_native_wayland(Some("wayland-0"), true, None),
        "Gamescope uses XWayland"
    );
    assert!(!want_native_wayland(Some("wayland-0"), false, Some("x11")));
    assert!(want_native_wayland(
        Some("wayland-0"),
        true,
        Some("wayland")
    ));
    assert!(!want_native_wayland(None, false, Some("wayland")));

    // EDID product name descriptor (0xFC) & PNP fallback.
    let mut edid = [0u8; 128];
    edid[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    // Manufacturer "GSM" (7, 19, 13 -> (7<<10)|(19<<5)|13 = 0x1E6D)
    edid[8] = 0x1E;
    edid[9] = 0x6D;
    assert_eq!(parse_edid_monitor_name(&edid).as_deref(), Some("GSM"));
    edid[54..59].copy_from_slice(&[0, 0, 0, 0xFC, 0]);
    edid[59..70].copy_from_slice(b"LivingRoom\n");
    assert_eq!(
        parse_edid_monitor_name(&edid).as_deref(),
        Some("LivingRoom")
    );

    // Per-output DPI tracking table.
    record_output_dpi_source("HDMI-A-1", true);
    record_output_dpi_source("VGA-1", false);
    assert!(output_has_per_output_dpi("hdmi-a-1"));
    assert!(!output_has_per_output_dpi("VGA-1"));
    assert!(!output_has_per_output_dpi("UNKNOWN-9"));

    // Gamescope detection ignores stale GAMESCOPE_WAYLAND_DISPLAY left in systemd --user.
    let rt = Path::new("/run/user/1000");
    assert!(is_gamescope_env(Some("gamescope"), None, Some(rt), |_| {
        false
    }));
    assert!(is_gamescope_env(None, Some("gamescope-0"), Some(rt), |p| p
        == rt.join("gamescope-0")));
    assert!(
        !is_gamescope_env(None, Some("gamescope-0"), Some(rt), |_| false),
        "missing socket is stale"
    );
    assert!(
        !is_gamescope_env(Some("KDE"), Some("gamescope-0"), Some(rt), |_| true),
        "KDE desktop overrides stale env"
    );
    assert!(!is_gamescope_env(
        Some("KDE:Plasma"),
        Some("gamescope-0"),
        None,
        |_| true
    ));
    assert!(is_gamescope_env(
        Some("steamos"),
        Some("gamescope-0"),
        Some(rt),
        |p| p == rt.join("gamescope-0")
    ));
    assert!(!is_gamescope_env(None, None, Some(rt), |_| true));

    // Cross-check WAYLAND_DISPLAY against GAMESCOPE_WAYLAND_DISPLAY (other live compositor vs
    // pressure-vessel bind-mounted same inode vs missing fallback socket).
    assert!(!is_gamescope_env_with_wayland(
        None,
        Some("gamescope-0"),
        Some("wayland-1"),
        Some(rt),
        |_| true,
        |_, _| false,
    ));
    assert!(is_gamescope_env_with_wayland(
        None,
        Some("gamescope-0"),
        Some("wayland-0"),
        Some(rt),
        |_| true,
        |a, b| a == rt.join("gamescope-0") && b == rt.join("wayland-0"),
    ));
    assert!(is_gamescope_env_with_wayland(
        None,
        Some("gamescope-0"),
        Some("wayland-0"),
        Some(rt),
        |p| p == rt.join("gamescope-0"),
        |_, _| false,
    ));
    // Absolute GAMESCOPE_WAYLAND_DISPLAY with relative WAYLAND_DISPLAY and no XDG_RUNTIME_DIR
    // must not probe a relative WAYLAND_DISPLAY path in CWD; absolute WAYLAND_DISPLAY is probed.
    assert!(is_gamescope_env_with_wayland(
        None,
        Some("/run/user/1000/gamescope-0"),
        Some("wayland-1"),
        None,
        |_| true,
        |_, _| false,
    ));
    assert!(!is_gamescope_env_with_wayland(
        None,
        Some("gamescope-0"),
        Some("/run/user/1000/wayland-1"),
        None,
        |p| p == Path::new("/run/user/1000/wayland-1"),
        |_, _| false,
    ));
}

#[test]
fn filters_phantom_simpledrm_outputs() {
    assert!(is_phantom_output("Unknown-1"));
    assert!(is_phantom_output("UNKNOWN-2"));
    assert!(is_phantom_output("Unknown"));
    assert!(is_phantom_output("unknown"));
    assert!(is_phantom_output("None-1"));
    assert!(is_phantom_output("none-0"));
    assert!(!is_phantom_output("HDMI-A-1"));
    assert!(!is_phantom_output("DP-1"));
    assert!(!is_phantom_output("eDP-1"));
    assert!(!is_phantom_output("Output 1"));
    assert!(!is_phantom_output(""));

    let mk = |name: &str, x: i32, primary: bool| MonitorInfo {
        bounds: MonitorBounds {
            x,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        },
        name: name.into(),
        refresh_hz: 60,
        primary,
    };

    // Real + phantom outputs coexist, with phantom marked primary -> phantom dropped and
    // primary reassigned to a remaining real monitor.
    let mixed = vec![
        mk("Unknown-1", 0, true),
        mk("HDMI-A-1", 1024, false),
        mk("None-1", 2944, false),
    ];
    let filtered = filter_phantom_monitors(mixed);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].name, "HDMI-A-1");
    assert!(filtered[0].primary);

    // Existing primary on a real output is preserved when phantom is dropped.
    let mixed_real_primary = vec![
        mk("eDP-1", 0, false),
        mk("Unknown-1", 1280, false),
        mk("HDMI-A-1", 2304, true),
    ];
    let filtered = filter_phantom_monitors(mixed_real_primary);
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0].name, "eDP-1");
    assert!(!filtered[0].primary);
    assert_eq!(filtered[1].name, "HDMI-A-1");
    assert!(filtered[1].primary);

    // Phantom-only setup (headless/VM) preserves the phantom output.
    let only_phantom = vec![mk("Unknown-1", 0, true)];
    let kept = filter_phantom_monitors(only_phantom);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].name, "Unknown-1");
    assert!(kept[0].primary);

    // DRM sysfs: real + phantom ignores phantom in both display list and count.
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("peerparty-drm-phantom-test-{pid}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("card0-HDMI-A-1")).unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/status"), "connected\n").unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/enabled"), "enabled\n").unwrap();
    std::fs::write(dir.join("card0-HDMI-A-1/modes"), "1920x1080\n").unwrap();

    std::fs::create_dir_all(dir.join("card1-Unknown-1")).unwrap();
    std::fs::write(dir.join("card1-Unknown-1/status"), "connected\n").unwrap();
    std::fs::write(dir.join("card1-Unknown-1/enabled"), "enabled\n").unwrap();
    std::fs::write(dir.join("card1-Unknown-1/modes"), "1024x768\n").unwrap();

    let displays = read_drm_displays_with_edid(&dir);
    assert_eq!(displays.len(), 1);
    assert_eq!(displays[0].connector, "HDMI-A-1");
    assert_eq!(connected_drm_count_in(&dir), 1);
    let _ = std::fs::remove_dir_all(&dir);

    // DRM sysfs: phantom-only keeps the phantom output in both display list and count.
    let dir_only = std::env::temp_dir().join(format!("peerparty-drm-phantom-only-test-{pid}"));
    let _ = std::fs::remove_dir_all(&dir_only);
    std::fs::create_dir_all(dir_only.join("card0-Unknown-1")).unwrap();
    std::fs::write(dir_only.join("card0-Unknown-1/status"), "connected\n").unwrap();
    std::fs::write(dir_only.join("card0-Unknown-1/enabled"), "enabled\n").unwrap();
    std::fs::write(dir_only.join("card0-Unknown-1/modes"), "1024x768\n").unwrap();

    let displays = read_drm_displays_with_edid(&dir_only);
    assert_eq!(displays.len(), 1);
    assert_eq!(displays[0].connector, "Unknown-1");
    assert_eq!(connected_drm_count_in(&dir_only), 1);
    let _ = std::fs::remove_dir_all(&dir_only);
}

#[test]
fn phantom_output_matches_case_insensitively() {
    assert!(is_phantom_output("Unknown"));
    assert!(is_phantom_output("UNKNOWN-1"));
    assert!(is_phantom_output("none-2"));
    assert!(is_phantom_output("  NoNe-0 "));
    assert!(!is_phantom_output("DP-1"));
    assert!(!is_phantom_output("unk"));
    assert!(!is_phantom_output(""));
    assert!(!is_phantom_output("ünknown"));
}
