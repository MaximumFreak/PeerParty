use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui::{self, pos2};
use peerparty_input::pad;
use peerparty_rt::store::{self, Settings};
use peerparty_ui_kit::shared::POINTER_EXIT_PAD_DIST;

use super::super::{App, Category, input_stage, widgets};
use super::{noop_backend, run_test_frame, sample};
use crate::IdleShellUi;
use crate::backend::{GameEntry as Game, GameSource as Source};

#[test]
fn embedded_library_input_stage_accepts_live_hub_devices() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    let mut app = App::new_embedded(ctx.clone(), noop_backend());
    app.shell.library_scan_started = true;
    app.modals.input_stage = Some(input_stage::InputStage::open(
        "demo-game".into(),
        "Demo Game".into(),
        2,
    ));
    assert!(
        app.has_input_stage_open(),
        "embedded App should report open InputStage to ShellUi"
    );
    assert!(
        app.input_stage_allows_scroll(),
        "idle InputStage should allow right-stick smooth scrolling"
    );
    app.set_embedded_pad_scroll(420.0);

    let live_pads = vec![pad::DeviceInfo {
        id: "hid:deck-live".into(),
        label: "Steam Deck".into(),
        badge: "Steam".into(),
        kind: pad::DeviceKind::Gamepad,
        style: pad::Style::Xbox,
        active: true,
    }];
    let mut confirm_close = false;
    run_test_frame(&ctx, raw, |ui| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let _ = app.draw_library_embedded(
                    ui,
                    crate::desktop::embedded::EmbeddedLibraryArgs {
                        live_game_name: "Demo Game",
                        live_players: 2,
                        live_fps: 60.0,
                        confirm_close: &mut confirm_close,
                        live_pads: &live_pads,
                        live_kbm: &[],
                    },
                );
            });
    });
    assert!(
        app.has_input_stage_open(),
        "InputStage should remain open while rendering live pads"
    );
    assert_eq!(
        app.modals.input_stage.as_ref().map(|s| s.pad_scroll_vel),
        Some(420.0),
        "embedded InputStage should receive forwarded right-stick scroll velocity"
    );
}

#[test]
fn embedded_library_right_stick_scroll_targets_focused_pane() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    let mut app = App::new_embedded(ctx.clone(), noop_backend());
    app.shell.library_scan_started = true;
    app.set_embedded_pad_mode(true);
    assert!(
        app.nav.pad_mode,
        "set_embedded_pad_mode should sync pad_mode"
    );

    let mut card_id = egui::Id::NULL;
    let mut details_btn_id = egui::Id::NULL;
    run_test_frame(&ctx, raw, |ui| {
        egui::Panel::right("test-details")
            .exact_size(400.0)
            .show(ui, |ui| {
                app.lib.details_rect = Some(ui.max_rect());
                details_btn_id = ui.button("Play").id;
            });
        egui::CentralPanel::default().show(ui, |ui| {
            card_id = ui.button("Game Card").id;
        });
    });

    ctx.memory_mut(|m| m.request_focus(card_id));
    assert!(
        app.should_scroll_library(&ctx),
        "embedded Library card focus must allow right-stick scrolling of Library"
    );
    assert!(
        !app.focus_in_details(&ctx),
        "embedded Library card focus must not scroll Game Details"
    );

    ctx.memory_mut(|m| m.request_focus(details_btn_id));
    assert!(
        app.focus_in_details(&ctx),
        "Game Details focus must allow right-stick scrolling of Game Details"
    );
    assert!(
        !app.should_scroll_library(&ctx),
        "Game Details focus must not scroll Library"
    );
}

#[test]
fn empty_library_exposes_focusable_action_and_header_ids() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    app.lib.entries.clear();
    app.lib.search = "no-such-game".into();
    run_test_frame(&ctx, raw, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            app.library(ui);
        });
    });
    assert!(
        app.lib.empty_state_first.is_some(),
        "0-match search must register Clear button for controller focus recovery"
    );
    assert!(
        !app.lib.chip_ids.is_empty(),
        "Library chips must register in chip_ids"
    );
    let first_chip = *app.lib.chip_ids.iter().next().unwrap();
    assert!(
        app.lib.is_header_id(first_chip),
        "chip_ids must be recognized as Library header IDs"
    );
}

#[test]
fn pad_mode_ignores_startup_pointer_and_jitter_but_exits_on_deliberate_move() {
    let ctx = egui::Context::default();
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
    widgets::set_nav_mode(&ctx, true);

    let feed = |shell: &mut IdleShellUi, focused: bool, events: Vec<egui::Event>| {
        let mut raw = egui::RawInput {
            focused,
            events,
            ..Default::default()
        };
        shell.prepare_raw_input(&ctx, &mut raw);
    };

    // Synthetic initial PointerMoved on window map/focus establishes anchor without clearing pad_mode.
    feed(
        &mut shell,
        true,
        vec![egui::Event::PointerMoved(pos2(640.0, 400.0))],
    );
    assert!(
        shell.desktop().nav.pad_mode,
        "initial PointerMoved must not clear pad_mode"
    );

    // Sub-threshold jitter (< POINTER_EXIT_PAD_DIST) stays in pad_mode.
    feed(
        &mut shell,
        true,
        vec![egui::Event::PointerMoved(pos2(643.0, 402.0))],
    );
    assert!(
        shell.desktop().nav.pad_mode,
        "sub-threshold pointer jitter must not clear pad_mode"
    );

    // Losing focus clears the anchor so refocus synthetic PointerMoved stays in pad_mode.
    feed(
        &mut shell,
        false,
        vec![
            egui::Event::PointerMoved(pos2(20.0, 20.0)),
            egui::Event::PointerMoved(pos2(300.0, 300.0)),
        ],
    );
    feed(
        &mut shell,
        true,
        vec![egui::Event::PointerMoved(pos2(100.0, 100.0))],
    );
    assert!(
        shell.desktop().nav.pad_mode,
        "synthetic PointerMoved after refocus must not clear pad_mode"
    );

    // Deliberate pointer travel (>= POINTER_EXIT_PAD_DIST) exits pad_mode.
    feed(
        &mut shell,
        true,
        vec![egui::Event::PointerMoved(pos2(
            100.0 + POINTER_EXIT_PAD_DIST + 2.0,
            100.0,
        ))],
    );
    assert!(
        !shell.desktop().nav.pad_mode,
        "deliberate pointer movement must exit pad_mode"
    );

    // Re-entering pad_mode and clicking immediately exits pad_mode.
    shell.desktop_mut().nav.pad_mode = true;
    widgets::set_nav_mode(&ctx, true);
    feed(
        &mut shell,
        true,
        vec![egui::Event::PointerButton {
            pos: pos2(110.0, 100.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(
        !shell.desktop().nav.pad_mode,
        "explicit pointer click must exit pad_mode"
    );

    // Touch events also exit pad_mode cleanly.
    shell.desktop_mut().nav.pad_mode = true;
    widgets::set_nav_mode(&ctx, true);
    feed(
        &mut shell,
        true,
        vec![egui::Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(1),
            phase: egui::TouchPhase::Start,
            pos: pos2(200.0, 200.0),
            force: None,
        }],
    );
    assert!(
        !shell.desktop().nav.pad_mode,
        "touch event must exit pad_mode"
    );
}

#[test]
fn pointer_drag_scrolls_library_grid_without_touch_event() {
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
    // Populate enough games to overflow a 1280x800 viewport vertically.
    app.lib.entries = (0..36)
        .map(|i| Game {
            name: format!("Test Game {i:02}"),
            exe: PathBuf::from(format!("/games/game-{i:02}/game.exe")),
            dir: PathBuf::from(format!("/games/game-{i:02}")),
            source: Source::Folder,
            cover: None,
            art: None,
        })
        .collect();
    app.lib.category = Category::All;
    let first_key = store::key_of(&app.lib.entries[0].exe);
    let first_card_id = egui::Id::unique(("card-rect", first_key.as_str()));

    let mut time = 0.0;
    let mut step = |events: Vec<egui::Event>| {
        time += 0.016;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        run_test_frame(&ctx, raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                app.library(ui);
            });
        });
    };

    // Render twice so egui ScrollArea records content_size and registers its drag rect.
    step(vec![]);
    step(vec![]);
    let first_rect = ctx
        .data(|d| d.get_temp::<egui::Rect>(first_card_id))
        .expect("first card should be visible before scrolling");
    let first_top_before = first_rect.top();

    // Start the swipe directly on top of the first card to ensure card clicks don't block drag-scroll.
    let start_pos = first_rect.center();
    // Simulate a Steam Deck Gamescope touchscreen swipe (primary pointer drag, no Event::Touch).
    step(vec![
        egui::Event::PointerMoved(start_pos),
        egui::Event::PointerButton {
            pos: start_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    for step_i in 1..=6 {
        step(vec![egui::Event::PointerMoved(pos2(
            start_pos.x,
            start_pos.y - step_i as f32 * 30.0,
        ))]);
    }
    ctx.data_mut(|d| d.insert_temp(first_card_id, egui::Rect::NOTHING));
    step(vec![egui::Event::PointerButton {
        pos: pos2(start_pos.x, start_pos.y - 180.0),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    }]);

    assert!(
        app.lib.selected.is_none(),
        "touch-dragging the library grid must not accidentally click/select a card"
    );
    let first_after = ctx
        .data(|d| d.get_temp::<egui::Rect>(first_card_id))
        .unwrap_or(egui::Rect::NOTHING);
    assert!(
        first_after == egui::Rect::NOTHING || first_after.top() < first_top_before - 30.0,
        "pointer drag without Event::Touch must scroll the library grid upward (before={first_top_before}, after={first_after:?})"
    );
}

#[test]
fn pad_mode_text_fields_do_not_trap_dpad_or_auto_open_osk() {
    let ctx = egui::Context::default();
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
        app.steamos.on_steamos = true;
        app.nav.pad_mode = true;
    }
    widgets::set_nav_mode(&ctx, true);
    widgets::set_pad_mode(&ctx, true);

    let mut p2 = "deck (2)".to_string();
    let mut p3 = "player3".to_string();
    let base_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(640.0, 240.0),
        )),
        ..Default::default()
    };
    let mut id_p2 = egui::Id::NULL;
    let mut id_p3 = egui::Id::NULL;

    // Frame 1: render two side-by-side text fields and focus the left one.
    run_test_frame(&ctx, base_raw.clone(), |ui| {
        ui.horizontal(|ui| {
            let a = widgets::text_field(ui, &mut p2, "Player 2", 180.0, 32);
            let b = widgets::text_field(ui, &mut p3, "Player 3", 180.0, 32);
            id_p2 = a.id;
            id_p3 = b.id;
            a.request_focus();
        });
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(id_p2));
    assert!(
        !shell.osk_triggered(),
        "focusing a text field must not auto-invoke the Steam OSK"
    );

    // Frame 2: D-pad Right in pad_mode must move focus to Player 3 instead of trapping in the caret.
    let mut raw_right = base_raw.clone();
    shell
        .desktop_mut()
        .keys_for(&mut raw_right, pad::RIGHT, &|raw, k| {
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
    run_test_frame(&ctx, raw_right, |ui| {
        ui.horizontal(|ui| {
            let _ = widgets::text_field(ui, &mut p2, "Player 2", 180.0, 32);
            let _ = widgets::text_field(ui, &mut p3, "Player 3", 180.0, 32);
        });
    });
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(id_p3),
        "D-pad Right must step from Player 2 to Player 3"
    );

    // Frame 3: in desktop keyboard mode (pad_mode = false), ArrowLeft stays inside Player 3's caret.
    widgets::set_pad_mode(&ctx, false);
    run_test_frame(&ctx, base_raw.clone(), |ui| {
        ui.horizontal(|ui| {
            let _ = widgets::text_field(ui, &mut p2, "Player 2", 180.0, 32);
            let _ = widgets::text_field(ui, &mut p3, "Player 3", 180.0, 32);
        });
    });
    let mut raw_left = base_raw;
    for pressed in [true, false] {
        raw_left.events.push(egui::Event::Key {
            key: egui::Key::ArrowLeft,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
    }
    run_test_frame(&ctx, raw_left, |ui| {
        ui.horizontal(|ui| {
            let _ = widgets::text_field(ui, &mut p2, "Player 2", 180.0, 32);
            let _ = widgets::text_field(ui, &mut p3, "Player 3", 180.0, 32);
        });
    });
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(id_p3),
        "physical keyboard ArrowLeft must keep focus inside TextEdit"
    );
}

#[test]
fn dpad_navigation_scrolls_offscreen_buttons_into_view() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(&ctx, true);
    widgets::set_pad_mode(&ctx, true);
    widgets::reset_focus_scroll(&ctx);

    let base_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(420.0, 180.0),
        )),
        ..Default::default()
    };
    let mut time = 0.0;

    let mut step = |events: Vec<egui::Event>, focus_first: bool| -> (Vec<egui::Id>, f32) {
        widgets::set_nav_mode(&ctx, true);
        time += 0.05;
        let mut raw = base_raw.clone();
        raw.time = Some(time);
        raw.events = events;
        let mut ids = Vec::new();
        let mut scroll_y = 0.0f32;
        run_test_frame(&ctx, raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let out = widgets::vscroll()
                    .id_salt("focus-scroll-test")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for i in 0..12 {
                            let r = widgets::button(
                                ui,
                                None,
                                &format!("Action {i}"),
                                widgets::Kind::Secondary,
                            );
                            if focus_first && i == 0 {
                                r.request_focus();
                            }
                            ids.push(r.id);
                        }
                    });
                scroll_y = out.state.clamped_offset().y;
            });
        });
        (ids, scroll_y)
    };

    step(vec![], true);
    let (ids, scroll_y) = step(vec![], false);
    assert_eq!(ctx.memory(|m| m.focused()), Some(ids[0]));
    assert!(
        scroll_y < 1.0,
        "initial scroll offset should start near top, got {scroll_y}"
    );

    // Navigate down 8 steps past the 180px viewport so focus lands on off-screen buttons.
    for _ in 0..8 {
        step(
            vec![
                egui::Event::Key {
                    key: egui::Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key: egui::Key::ArrowDown,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
        );
        // Settle frame lets scroll_focused_into_view run for the newly focused off-screen button.
        step(vec![], false);
    }

    // Extra settle frames for egui ScrollArea animation to complete.
    let mut final_scroll_y = 0.0;
    for _ in 0..10 {
        let (_, y) = step(vec![], false);
        final_scroll_y = y;
    }
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(ids[8]),
        "ArrowDown x8 must advance focus to Action 8"
    );
    assert!(
        final_scroll_y > 120.0,
        "ScrollArea must follow D-pad focus downward (scroll_y={final_scroll_y})"
    );
}

#[test]
fn library_cache_tracks_mutations_and_lookups() {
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
    app.lib.scanned = sample();
    app.rebuild();
    app.lib.category = Category::All;

    let initial_len = app.visible_len();
    assert_eq!(initial_len, app.lib.entries.len());
    assert!(!app.visible_is_empty());

    let first_key = app.lib.entry_key(0).to_string();
    assert_eq!(
        app.lib.game(&first_key).map(|g| g.name.as_str()),
        Some(app.lib.entries[0].name.as_str())
    );

    // Hiding a game invalidates counts, visible, and hidden() immediately.
    app.settings.hidden.push(first_key.clone());
    assert!(app.hidden(&first_key));
    assert_eq!(app.visible_len(), initial_len - 1);
    assert!(
        app.categories()
            .iter()
            .any(|&(c, n)| c == Category::Hidden && n == 1)
    );

    // Recent order updates invalidate cached Recent sort order.
    let k1 = app.lib.entry_key(1).to_string();
    let k2 = app.lib.entry_key(2).to_string();
    app.lib.recent = HashMap::from([(k1.clone(), 10), (k2.clone(), 20)]);
    app.lib.category = Category::Recent;
    assert_eq!(app.visible(), vec![2, 1]);
    app.lib.recent.insert(k1, 30);
    assert_eq!(app.visible(), vec![1, 2]);

    // Direct entries mutations invalidate entry_key and game() lookups.
    app.lib.entries.clear();
    assert!(app.visible_is_empty());
    assert!(app.lib.game(&first_key).is_none());
}
