use eframe::egui;

use super::store::Settings;
use super::*;

#[test]
fn first_run_viewport_starts_maximized_and_preserves_saved_place() {
    let (vp, centered) =
        configure_viewport(egui::ViewportBuilder::default(), false, None, |_, _, _| {
            true
        });
    assert_eq!(vp.maximized, Some(true));
    assert!(centered);

    let saved = store::WindowPlace {
        x: 120.0,
        y: 80.0,
        w: 1100.0,
        h: 720.0,
        maximized: false,
        dpi: Some(96),
    };
    let (vp, centered) = configure_viewport(
        egui::ViewportBuilder::default(),
        false,
        Some(saved),
        |_, _, _| true,
    );
    assert_eq!(vp.maximized, Some(false));
    assert!(!centered);

    let (vp_couch, _) = configure_viewport(
        egui::ViewportBuilder::default(),
        true,
        Some(saved),
        |_, _, _| true,
    );
    assert_eq!(vp_couch.fullscreen, Some(true));
    assert_eq!(vp_couch.decorations, Some(false));
}

#[test]
fn handheld_zoom_and_steam_osk_rules() {
    assert!((handheld_zoom_for(true, 1280.0, None) - 1.0).abs() < 0.01);
    assert!((couch_target_ppp(true, 1920.0, 1080.0, None) - 1.2).abs() < 0.01);
    assert!((couch_zoom_for_native(1.0, 2.0) - 0.5).abs() < 0.01);
    assert!(IdleShellUi::can_open_osk_for(true, true));
    assert!(!IdleShellUi::can_open_osk_for(false, true));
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
