use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use peerparty_input::pad;
use peerparty_rt::i18n;
use peerparty_rt::store::{self, Settings};
use peerparty_ui_kit::{shell_chrome, theme, widgets};

use super::super::{App, Category, CloseConfirm, DangerConfirm, Session, SnackTone};
use super::{game, noop_backend, run_test_frame};
use crate::IdleShellUi;
use crate::backend::{GameSource as Source, NoopAppBackend, PlatformBackend};

#[test]
fn glyph_style_respects_user_override_and_falls_back_to_detected_pad() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx,
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    app.nav.pads.style = pad::Style::PlayStation;
    app.settings.prefs.glyphs = "auto".into();
    assert_eq!(app.glyph_style(), pad::Style::PlayStation);
    app.settings.prefs.glyphs = "nintendo".into();
    assert_eq!(app.glyph_style(), pad::Style::Nintendo);
    app.settings.prefs.glyphs = "xbox".into();
    assert_eq!(app.glyph_style(), pad::Style::Xbox);
    app.settings.prefs.glyphs = "playstation".into();
    assert_eq!(app.glyph_style(), pad::Style::PlayStation);
}

#[test]
fn library_controller_page_jump_and_search_selection_flow() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    app.lib.scanned = (0..20)
        .map(|i| game(&format!("Game {i:02}"), Source::Folder))
        .collect();
    app.rebuild();
    app.lib.category = Category::All;
    app.lib.grid_cols = 4;

    // Grid RT jumps forward by 2 rows (8 games), LT jumps back.
    let k0 = store::key_of(&app.lib.entries[0].exe);
    let k8 = store::key_of(&app.lib.entries[8].exe);
    let k16 = store::key_of(&app.lib.entries[16].exe);
    app.select_game(Some(k0.clone()));
    app.nav.pad_page_jump = 1;
    app.grid_pad(&ctx);
    assert_eq!(app.lib.selected.as_deref(), Some(k8.as_str()));
    assert!(app.lib.scroll_to_selected);

    app.lib.scroll_to_selected = false;
    app.nav.pad_page_jump = 1;
    app.grid_pad(&ctx);
    assert_eq!(app.lib.selected.as_deref(), Some(k16.as_str()));

    app.nav.pad_page_jump = -1;
    app.grid_pad(&ctx);
    assert_eq!(app.lib.selected.as_deref(), Some(k8.as_str()));

    // List view RT jumps by 8 rows and clamps at the end.
    app.settings.list_view = true;
    app.nav.pad_page_jump = 2;
    app.grid_pad(&ctx);
    let k19 = store::key_of(&app.lib.entries[19].exe);
    assert_eq!(app.lib.selected.as_deref(), Some(k19.as_str()));

    // Search-to-results: if current selection is filtered out, ensure_visible_selection
    // picks the first matching game; B-exit restores pre-search selection when visible.
    app.lib.search = "Game 05".into();
    app.ensure_visible_selection(None);
    let k5 = store::key_of(&app.lib.entries[5].exe);
    assert_eq!(app.lib.selected.as_deref(), Some(k5.as_str()));

    app.lib.search.clear();
    app.ensure_visible_selection(Some(k8.clone()));
    assert_eq!(app.lib.selected.as_deref(), Some(k8.as_str()));

    // Zero-result search clears selection so footer hints never target an invisible card.
    app.lib.search = "NoSuchGameTitle".into();
    app.ensure_visible_selection(None);
    assert!(app.lib.selected.is_none());

    // Category switch clears stale pre_search_selected and syncs visible selection.
    app.lib.search.clear();
    app.lib.pre_search_selected = Some(k8);
    app.lib.pick_category(Category::Recent);
    assert!(app.lib.pre_search_selected.is_none());
    app.ensure_visible_selection(None);
    assert!(
        app.lib.selected.is_none(),
        "empty Recent category clears selection"
    );
    app.lib.pick_category(Category::All);
    app.ensure_visible_selection(None);
    assert_eq!(app.lib.selected.as_deref(), Some(k0.as_str()));

    // SnackTone lifetimes & error classification for controller connect/disconnect toasts.
    app.say_tone("Connected", SnackTone::PadConnected);
    assert_eq!(
        app.modals.snack.as_ref().unwrap().lasts(),
        Some(Duration::from_secs(4))
    );
    assert!(!app.modals.snack.as_ref().unwrap().tone.is_error());
    app.say_tone("Disconnected", SnackTone::PadDisconnected);
    assert_eq!(
        app.modals.snack.as_ref().unwrap().lasts(),
        Some(Duration::from_secs(4))
    );
    assert!(!app.modals.snack.as_ref().unwrap().tone.is_error());
    app.say("Error", false);
    assert_eq!(app.modals.snack.as_ref().unwrap().lasts(), None);
    assert!(app.modals.snack.as_ref().unwrap().tone.is_error());
    app.say("Saved", true);
    assert_eq!(
        app.modals.snack.as_ref().unwrap().lasts(),
        Some(Duration::from_secs(5))
    );
    assert!(!app.modals.snack.as_ref().unwrap().tone.is_error());
}

#[test]
fn focused_is_text_edit_distinguishes_buttons_from_text_inputs() {
    let ctx = egui::Context::default();
    let mut text = String::from("hello");
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(640.0, 320.0),
        )),
        ..Default::default()
    };
    // Frame 1: render a button and a TextEdit, then focus the button.
    run_test_frame(&ctx, raw.clone(), |ui| {
        let b = ui.button("Play");
        let _ = ui.text_edit_singleline(&mut text);
        b.request_focus();
    });
    // Frame 2: button holds focus -> focused_is_text_edit MUST be false.
    let mut on_button = true;
    run_test_frame(&ctx, raw.clone(), |ui| {
        let _ = ui.button("Play");
        let e = ui.text_edit_singleline(&mut text);
        on_button = widgets::focused_is_text_edit(ui.ctx());
        e.request_focus();
    });
    assert!(
        !on_button,
        "focused button must not be treated as a TextEdit"
    );
    // Frame 3: TextEdit holds focus -> focused_is_text_edit MUST be true.
    let mut on_edit = false;
    run_test_frame(&ctx, raw, |ui| {
        let _ = ui.button("Play");
        let _ = ui.text_edit_singleline(&mut text);
        on_edit = widgets::focused_is_text_edit(ui.ctx());
    });
    assert!(on_edit, "focused TextEdit must be detected as a text input");
}

#[test]
fn top_bar_fits_within_viewport_at_1280x800_couch_zoom_and_1080p() {
    for (w, h, zoom) in [
        (1280.0f32, 800.0f32, 1.08f32),
        (1280.0, 800.0, 1.15),
        (1280.0, 800.0, 1.25),
        (1920.0, 1080.0, 1.0),
        (3840.0, 2160.0, 1.5),
    ] {
        let ctx = egui::Context::default();
        ctx.set_zoom_factor(zoom);
        let mut settings = Settings {
            onboarded: true,
            ..Settings::default()
        };
        settings.prefs.room = "ABCD1234".into();
        let mut shell =
            IdleShellUi::new_desktop_with_scan(ctx.clone(), settings, false, noop_backend());
        shell.desktop_mut().nav.pad_mode = true;
        let logical = egui::vec2(w / zoom, h / zoom);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
            ..Default::default()
        };
        // Warm-up frame consumes `new_zoom_factor` so egui applies `raw.screen_rect`
        // cleanly instead of scaling the initial 10000x10000 default rect.
        run_test_frame(&ctx, raw.clone(), |_| {});
        let mut bar_rect = egui::Rect::NOTHING;
        run_test_frame(&ctx, raw, |ui| {
            egui::Panel::top("unified-nav-test")
                .resizable(false)
                .exact_size(shell_chrome::TOP_BAR_H)
                .frame(
                    egui::Frame::new()
                        .fill(theme::SIDEBAR)
                        .inner_margin(egui::Margin::ZERO),
                )
                .show(ui, |ui| {
                    shell.unified_top_bar(ui);
                    bar_rect = ui.min_rect();
                });
        });
        assert!(
            (ctx.pixels_per_point() - zoom).abs() < 0.001,
            "expected zoom {zoom}, got {}",
            ctx.pixels_per_point()
        );
        assert!(
            bar_rect.width() <= logical.x + 1.0,
            "top bar overflowed at {w}x{h} @ {zoom}x: bar={} > logical={}",
            bar_rect.width(),
            logical.x
        );
    }
}

#[test]
fn stepper_keyboard_traversal_and_value_change_signal() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(&ctx, true);
    let labels: Vec<String> = ["Auto", "Xbox", "PlayStation", "Nintendo"]
        .into_iter()
        .map(String::from)
        .collect();
    let mut idx = 0usize;
    let base_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(480.0, 240.0),
        )),
        ..Default::default()
    };
    // Frame 1: focus the stepper.
    run_test_frame(&ctx, base_raw.clone(), |ui| {
        let r = widgets::stepper(ui, "glyph-test", &labels, &mut idx, 220.0);
        r.request_focus();
    });
    assert!(!widgets::take_value_changed(&ctx));

    // Frame 2: ArrowRight advances index and marks value_changed for focus-delta haptics.
    let mut right_raw = base_raw.clone();
    right_raw.events.push(egui::Event::Key {
        key: egui::Key::ArrowRight,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    run_test_frame(&ctx, right_raw, |ui| {
        let _ = widgets::stepper(ui, "glyph-test", &labels, &mut idx, 220.0);
    });
    assert_eq!(idx, 1);
    assert!(
        widgets::take_value_changed(&ctx),
        "stepper change must signal focus-delta haptics"
    );
    assert!(
        !widgets::take_value_changed(&ctx),
        "signal must clear after consumption"
    );

    // Frame 3: idle frame keeps signal false.
    run_test_frame(&ctx, base_raw, |ui| {
        let _ = widgets::stepper(ui, "glyph-test", &labels, &mut idx, 220.0);
    });
    assert!(!widgets::take_value_changed(&ctx));
}

#[test]
fn confirm_close_tracks_button_and_renders_hold_overlay() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(&ctx, true);
    let mut shell = IdleShellUi::new_desktop_with_scan(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    {
        let app = shell.desktop_mut();
        app.nav.pad_mode = true;
        app.sessions.sessions.push(Session {
            id: 1,
            key: "k".into(),
            name: "Test Game".into(),
            player: 1,
            split_players: 2,
            started: Instant::now(),
            started_wall: SystemTime::now(),
            user_closed: false,
            stderr: Arc::default(),
            pid: 0,
        });
        app.sessions.confirm_close = Some(CloseConfirm { focus: false });
    }
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    // Frame 1: records CloseAll danger button, then focus it.
    run_test_frame(&ctx, raw.clone(), |ui| {
        egui::Panel::top("unified-nav-confirm")
            .resizable(false)
            .exact_size(shell_chrome::TOP_BAR_H)
            .show(ui, |ui| shell.unified_top_bar(ui));
    });
    let btn_id = shell.desktop().nav.danger_confirm_btns[DangerConfirm::CloseAll as usize]
        .expect("CloseAll danger button should be recorded");
    ctx.memory_mut(|m| m.request_focus(btn_id));
    // Advance hold state mid-way and render Frame 2 to exercise radial progress overlay painting.
    let t0 = Instant::now();
    {
        let app = shell.desktop_mut();
        let _ = app.nav.close_hold.step_target(Some(btn_id), false, t0);
        let _ = app.nav.close_hold.step_target(Some(btn_id), true, t0);
        let _ = app
            .nav
            .close_hold
            .step_target(Some(btn_id), true, t0 + Duration::from_millis(280));
    }
    run_test_frame(&ctx, raw, |ui| {
        egui::Panel::top("unified-nav-confirm")
            .resizable(false)
            .exact_size(shell_chrome::TOP_BAR_H)
            .show(ui, |ui| shell.unified_top_bar(ui));
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(btn_id));
    assert!(
        ctx.has_requested_repaint(),
        "active hold-confirm must keep repainting"
    );
}

#[test]
fn post_end_pass_focus_delta_detects_move_and_stays_silent_at_boundary() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(&ctx, true);
    let mut shell = IdleShellUi::new_desktop_with_scan(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    shell.desktop_mut().nav.pad_mode = true;
    let base_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(640.0, 320.0),
        )),
        ..Default::default()
    };
    let mut id_top = egui::Id::NULL;
    let mut id_bot = egui::Id::NULL;
    // Frame 1: render two stacked buttons and focus the top one.
    run_test_frame(&ctx, base_raw.clone(), |ui| {
        ui.vertical(|ui| {
            let a = widgets::button(ui, None, "First", widgets::Kind::Primary);
            let b = widgets::button(ui, None, "Second", widgets::Kind::Secondary);
            id_top = a.id;
            id_bot = b.id;
            a.request_focus();
        });
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(id_top));

    // Frame 2: ArrowDown via keys_for arms nav_haptic_armed and moves focus to Second after end_pass.
    let mut raw_down = base_raw.clone();
    shell
        .desktop_mut()
        .keys_for(&mut raw_down, pad::DOWN, &|raw, k| {
            for pressed in [true, false] {
                raw.events.push(egui::Event::Key {
                    key: k,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
        });
    assert!(shell.desktop().nav.nav_haptic_armed);
    assert_eq!(shell.desktop().nav.nav_prev_focus, Some(id_top));
    run_test_frame(&ctx, raw_down, |ui| {
        ui.vertical(|ui| {
            let _ = widgets::button(ui, None, "First", widgets::Kind::Primary);
            let _ = widgets::button(ui, None, "Second", widgets::Kind::Secondary);
        });
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(id_bot));
    assert_ne!(
        ctx.memory(|m| m.focused()),
        shell.desktop().nav.nav_prev_focus,
        "focus moved -> post-end_pass delta must be true"
    );

    // Frame 3: prepare_raw_input consumes nav_haptic_armed cleanly.
    let mut idle_raw = base_raw.clone();
    shell.prepare_raw_input(&ctx, &mut idle_raw);
    assert!(!shell.desktop().nav.nav_haptic_armed);

    // Frame 4: pressing Down again at the bottom boundary keeps focus on Second (no delta).
    let mut raw_bound = base_raw;
    shell
        .desktop_mut()
        .keys_for(&mut raw_bound, pad::DOWN, &|raw, k| {
            for pressed in [true, false] {
                raw.events.push(egui::Event::Key {
                    key: k,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
        });
    assert_eq!(shell.desktop().nav.nav_prev_focus, Some(id_bot));
    run_test_frame(&ctx, raw_bound, |ui| {
        ui.vertical(|ui| {
            let _ = widgets::button(ui, None, "First", widgets::Kind::Primary);
            let _ = widgets::button(ui, None, "Second", widgets::Kind::Secondary);
        });
    });
    assert_eq!(
        ctx.memory(|m| m.focused()),
        shell.desktop().nav.nav_prev_focus,
        "at list boundary focus did not change"
    );
}

#[test]
fn bottom_hint_bar_fits_hold_confirm_across_verbose_locales_at_handheld_zoom() {
    use peerparty_ui_kit::icons::Glyph;

    let right_ver = format!("PeerParty {}", NoopAppBackend.version_tag());
    for (idx, &(lang_code, _, _)) in i18n::LANGS.iter().enumerate() {
        let tbl = i18n::parse(i18n::text(idx));
        let k = |key: &str| -> &str { tbl.get(key).copied().expect(key) };

        let shell_confirm_hints = [
            (Some(Glyph::South), "", k("hint.hold_confirm")),
            (Some(Glyph::East), "", k("common.cancel")),
            (Some(Glyph::Lb), "", k("shell.hint_switch_tab")),
        ];
        let app_confirm_hints = [
            (Some(Glyph::South), "", k("hint.hold_confirm")),
            (Some(Glyph::East), "", k("hint.back")),
            (Some(Glyph::North), "", k("nav.together")),
            (Some(Glyph::RStick), "", k("hint.scroll")),
        ];
        let lib_grid_hints = [
            (Some(Glyph::South), "", k("hint.play")),
            (Some(Glyph::West), "", k("hint.options")),
            (Some(Glyph::North), "", k("nav.together")),
            (Some(Glyph::Lb), "", k("hint.filter")),
            (Some(Glyph::Back), "", k("shell.hint_search")),
            (Some(Glyph::Rt), "", k("hint.page")),
            (Some(Glyph::RStick), "", k("hint.scroll")),
        ];

        for zoom in [1.08f32, 1.25f32] {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(zoom);
            let logical = egui::vec2(1280.0 / zoom, 800.0 / zoom);
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
                ..Default::default()
            };
            run_test_frame(&ctx, raw.clone(), |_| {});

            let mut shell_shown = 0usize;
            let mut app_shown = 0usize;
            let mut grid_shown = 0usize;
            run_test_frame(&ctx, raw, |ui| {
                egui::Panel::bottom("shell-hold-test")
                    .resizable(false)
                    .exact_size(shell_chrome::BOTTOM_BAR_H)
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        shell_shown = shell_chrome::bottom_hint_bar(
                            ui,
                            &shell_confirm_hints,
                            pad::Style::Xbox,
                            &right_ver,
                        );
                    });
                egui::Panel::bottom("app-hold-test")
                    .resizable(false)
                    .exact_size(shell_chrome::BOTTOM_BAR_H)
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        app_shown = shell_chrome::bottom_hint_bar(
                            ui,
                            &app_confirm_hints,
                            pad::Style::Xbox,
                            &right_ver,
                        );
                    });
                egui::Panel::bottom("grid-hints-test")
                    .resizable(false)
                    .exact_size(shell_chrome::BOTTOM_BAR_H)
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        grid_shown = shell_chrome::bottom_hint_bar(
                            ui,
                            &lib_grid_hints,
                            pad::Style::Xbox,
                            "42 games",
                        );
                    });
            });

            assert_eq!(
                shell_shown, 3,
                "ShellUi hold-confirm bar truncated hints in {lang_code} at 1280x800@{zoom}x (shown {shell_shown}/3)"
            );
            assert!(
                app_shown >= 3,
                "App hold-confirm bar truncated primary hints in {lang_code} at 1280x800@{zoom}x (shown {app_shown}/4)"
            );
            assert!(
                grid_shown >= 4,
                "Library grid bar truncated primary hints in {lang_code} at 1280x800@{zoom}x (shown {grid_shown}/7)"
            );
        }
    }

    // Exercise IdleShellUi::bottom_bar directly in controller mode at 1280x800@1.25x (grid & hold-confirm).
    let ctx = egui::Context::default();
    ctx.set_zoom_factor(1.25);
    let logical = egui::vec2(1280.0 / 1.25, 800.0 / 1.25);
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
        ..Default::default()
    };
    run_test_frame(&ctx, raw.clone(), |_| {});
    let mut shell = IdleShellUi::new_desktop_with_scan(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    let fake_btn = egui::Id::unique("close-all-bottom-bar-test");
    {
        let app = shell.desktop_mut();
        app.nav.pad_mode = true;
        app.sessions.confirm_close = Some(CloseConfirm { focus: false });
        app.nav.danger_confirm_btns[DangerConfirm::CloseAll as usize] = Some(fake_btn);
    }
    ctx.memory_mut(|m| m.request_focus(fake_btn));
    let mut live_shown = 0usize;
    run_test_frame(&ctx, raw, |ui| {
        egui::Panel::bottom("live-app-bottom-bar")
            .resizable(false)
            .exact_size(shell_chrome::BOTTOM_BAR_H)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                live_shown = shell.bottom_bar(ui);
            });
    });
    assert!(
        live_shown >= 3,
        "live IdleShellUi::bottom_bar should fit hold-confirm hints at 1280x800@1.25x (got {live_shown})"
    );
}
