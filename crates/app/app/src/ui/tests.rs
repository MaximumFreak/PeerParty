use eframe::egui::{self, Pos2, Rect, pos2, vec2};
use peerparty_shell_ui::desktop::{couch_physical_size, couch_physical_width, icons};

use super::store::Settings;
use super::*;

#[test]
fn first_run_viewport_starts_maximized_and_preserves_saved_place() {
    // First run (no saved WindowPlace): maximized with a sensible 1080x700 restore size.
    let (vp, centered) =
        configure_viewport(egui::ViewportBuilder::default(), false, None, |_, _, _| {
            true
        });
    assert_eq!(vp.maximized, Some(true));
    assert_eq!(vp.inner_size, Some(vec2(1080.0, 700.0)));
    assert_eq!(vp.min_inner_size, Some(vec2(900.0, 560.0)));
    assert!(centered);

    // Couch mode: fullscreen borderless, not maximized, and small safe minimum size so
    // Gamescope never receives an oversized X11 PMinSize when native DPI > 1.0.
    let (vp, _) = configure_viewport(egui::ViewportBuilder::default(), true, None, |_, _, _| true);
    assert_eq!(vp.fullscreen, Some(true));
    assert_eq!(vp.decorations, Some(false));
    assert_eq!(vp.min_inner_size, Some(vec2(320.0, 240.0)));
    assert_ne!(vp.maximized, Some(true));

    // Saved non-maximized window on screen: restores exact place, forwards saved DPI, and stays unmaximized.
    let saved = store::WindowPlace {
        x: 120.0,
        y: 60.0,
        w: 1120.0,
        h: 680.0,
        maximized: false,
        dpi: Some(192),
    };
    let mut seen_dpi = None;
    let (vp, centered) = configure_viewport(
        egui::ViewportBuilder::default(),
        false,
        Some(saved),
        |_, _, dpi| {
            seen_dpi = dpi;
            true
        },
    );
    assert_eq!(seen_dpi, Some(192));
    assert_eq!(vp.maximized, Some(false));
    assert_eq!(vp.inner_size, Some(vec2(1120.0, 680.0)));
    assert_eq!(vp.position, Some(pos2(120.0, 60.0)));
    assert!(!centered);

    // Saved off-screen window: re-centred while preserving saved maximized state and clamped size.
    let saved_tiny = store::WindowPlace {
        x: 9999.0,
        y: 9999.0,
        w: 500.0,
        h: 400.0,
        maximized: true,
        dpi: None,
    };
    let (vp, centered) = configure_viewport(
        egui::ViewportBuilder::default(),
        false,
        Some(saved_tiny),
        |_, _, _| false,
    );
    assert_eq!(vp.maximized, Some(true));
    assert_eq!(vp.inner_size, Some(vec2(900.0, 560.0)));
    assert_eq!(vp.position, None);
    assert!(centered);
}

#[test]
fn handheld_zoom_and_steam_osk_rules() {
    assert_eq!(couch_target_ppp(false, 1920.0, 1080.0, None), 1.0);
    assert_eq!(couch_target_ppp(true, 1280.0, 800.0, None), 1.0);
    assert_eq!(couch_target_ppp(true, 1280.0, 720.0, None), 1.0);
    assert_eq!(couch_target_ppp(true, 1920.0, 1080.0, None), 1.2);
    assert_eq!(couch_target_ppp(true, 2560.0, 1440.0, None), 1.4);
    assert_eq!(couch_target_ppp(true, 3840.0, 2160.0, None), 2.0);
    // Tiny display clamps below 1.0 so the UI never overflows.
    assert_eq!(couch_target_ppp(true, 800.0, 600.0, None), 0.75);
    assert_eq!(couch_target_ppp(false, 1280.0, 800.0, Some("1.25")), 1.25);
    assert_eq!(couch_target_ppp(true, 1280.0, 800.0, Some("0.2")), 0.5);
    assert_eq!(couch_target_ppp(true, 1280.0, 800.0, Some("5.0")), 3.0);
    assert_eq!(couch_target_ppp(true, 1280.0, 800.0, Some("bad")), 1.0);

    // Cancelling native XWayland/EDID scale prevents double-scaling on Deck and 4K TVs.
    for (w, h, native_ppp) in [
        (1280.0, 800.0, 2.0),
        (1920.0, 1080.0, 3.0),
        (3840.0, 2160.0, 2.0),
        (1280.0, 720.0, 4.0),
    ] {
        let target = couch_target_ppp(true, w, h, None);
        let zoom = couch_zoom_for_native(target, native_ppp);
        let effective = native_ppp * zoom;
        assert!(
            (effective - target).abs() < 1e-4,
            "{w}x{h} native={native_ppp}: effective={effective} != target={target}"
        );
        assert!(
            w / effective >= 1099.0 && h / effective >= 639.0,
            "logical viewport too small on {w}x{h}"
        );
    }

    assert!(peerparty_steamos::should_open_steam_keyboard(
        true, true, false, true
    ));
    assert!(peerparty_steamos::should_open_steam_keyboard(
        true, false, true, true
    ));
    assert!(!peerparty_steamos::should_open_steam_keyboard(
        false, true, true, true
    ));
    assert!(!peerparty_steamos::should_open_steam_keyboard(
        true, false, false, true
    ));
    assert!(!peerparty_steamos::should_open_steam_keyboard(
        true, true, true, false
    ));
    assert!(IdleShellUi::can_open_osk_for(true, true));
    assert!(!IdleShellUi::can_open_osk_for(false, true));

    assert_eq!(icons::glyph_width(icons::Glyph::Back), 28.0);
    assert_eq!(icons::glyph_width(icons::Glyph::Start), 28.0);
    let phys_deck = couch_physical_width(1280.0 / 1.0, 1.0).unwrap();
    assert!((phys_deck - 1280.0).abs() < 0.01);
    let phys_4k = couch_physical_width(3840.0 / 2.0, 2.0).unwrap();
    assert!((phys_4k - 3840.0).abs() < 0.01);
    let (sw, sh) =
        couch_physical_size(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 400.0)), 2.0).unwrap();
    assert!((sw - 1280.0).abs() < 0.01 && (sh - 800.0).abs() < 0.01);
    assert!(couch_physical_width(200.0, 1.0).is_none());
    assert!(couch_physical_width(f32::NAN, 1.0).is_none());
}

#[test]
fn backend_provides_version_and_idle_shell_constructs() {
    let b = backend();
    assert!(!b.version_tag().is_empty());
    assert!(!b.current_version().is_empty());
    let mut shell =
        IdleShellUi::new_desktop_with_scan(egui::Context::default(), Settings::default(), false, b);
    shell.desktop_mut().say_public("ready", true);
}
