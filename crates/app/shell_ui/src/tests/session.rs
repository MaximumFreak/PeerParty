use super::sample_inputs_view;
use crate::*;
use eframe::egui::{pos2, vec2};
use peerparty_layout::{StudioPad, StudioSync};
use peerparty_protocol::session::PaneSlot;
use std::time::Duration;
type ShellUi = crate::ShellUi;

#[test]
fn prepare_tick_gates_idle_view_construction_until_dirty() {
    let mut shell = ShellUi::new(false);
    let slots = peerparty_protocol::session::LayoutPreset::Horizontal.to_slots(2);
    shell.open(
        ShellTab::Players,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: false,
        },
    );
    let info = StudioInfo {
        screen: (1280, 800),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![Some((640, 800)), Some((640, 800))],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Gate Test".into(),
            player_count: 2,
            total_players: 2,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    let pad = StudioPad::default();

    // First frame must prepare and render, then settle once zoom/egui animations finish.
    let mut t = 1.0;
    let mut rendered = false;
    for _ in 0..8 {
        if let Some(prep) = shell.prepare_tick(ShellPrepareTickArgs {
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            pad,
            view_gen: 1,
            perf_gen: 1,
            accept_input: true,
        }) {
            let (_, layer, _) = shell.finish_tick(ShellFinishTickArgs {
                prepared: prep,
                time: t,
                studio_info: &info,
                view: &view,
                perf: &perf,
                gpu_mode: true,
                hwnd: 0,
            });
            if let Some((_, mut td)) = layer {
                td.clear();
                rendered = true;
            }
            t += 0.2;
        }
    }
    assert!(rendered, "initial shell frame should render");
    // Ensure settled state (clear any remaining egui tween flag).
    shell.cache.dirty = false;
    shell.cache.egui_fast_anim = false;
    shell.stage_t = 1.0;

    // Idle tick with unchanged (view_gen=1, perf_gen=1) must return None so host skips cloning.
    assert!(
        shell
            .prepare_tick(ShellPrepareTickArgs {
                screen_px: (1280, 800),
                dpi_scale: 1.0,
                overlay_scale: 1.0,
                pad,
                view_gen: 1,
                perf_gen: 1,
                accept_input: true,
            })
            .is_none(),
        "idle tick with unchanged generations must skip view construction"
    );

    // Bumping view_gen wakes prepare_tick immediately.
    let prep = shell
        .prepare_tick(ShellPrepareTickArgs {
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            pad,
            view_gen: 2,
            perf_gen: 1,
            accept_input: true,
        })
        .expect("view_gen bump must wake prepare_tick");
    let (_, layer, _) = shell.finish_tick(ShellFinishTickArgs {
        prepared: prep,
        time: t,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    // Identical data short-circuits redraw and records view_gen=2, so next idle tick is None again.
    assert!(
        shell
            .prepare_tick(ShellPrepareTickArgs {
                screen_px: (1280, 800),
                dpi_scale: 1.0,
                overlay_scale: 1.0,
                pad,
                view_gen: 2,
                perf_gen: 1,
                accept_input: true,
            })
            .is_none(),
        "subsequent idle tick at view_gen=2 must skip view construction"
    );

    // Bumping perf_gen wakes prepare_tick.
    let prep = shell
        .prepare_tick(ShellPrepareTickArgs {
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            pad,
            view_gen: 2,
            perf_gen: 2,
            accept_input: true,
        })
        .expect("perf_gen bump must wake prepare_tick");
    let (_, layer, _) = shell.finish_tick(ShellFinishTickArgs {
        prepared: prep,
        time: t + 0.1,
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        shell
            .prepare_tick(ShellPrepareTickArgs {
                screen_px: (1280, 800),
                dpi_scale: 1.0,
                overlay_scale: 1.0,
                pad,
                view_gen: 2,
                perf_gen: 2,
                accept_input: true,
            })
            .is_none()
    );

    // Changing pad buttons wakes prepare_tick even with unchanged generations.
    let pad_down = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::DOWN,
        ..Default::default()
    };
    assert!(
        shell
            .prepare_tick(ShellPrepareTickArgs {
                screen_px: (1280, 800),
                dpi_scale: 1.0,
                overlay_scale: 1.0,
                pad: pad_down,
                view_gen: 2,
                perf_gen: 2,
                accept_input: true,
            })
            .is_some(),
        "pad button change must wake prepare_tick"
    );

    // Switching tab wakes prepare_tick even with unchanged generations.
    shell.tab = ShellTab::Performance;
    assert!(
        shell
            .prepare_tick(ShellPrepareTickArgs {
                screen_px: (1280, 800),
                dpi_scale: 1.0,
                overlay_scale: 1.0,
                pad,
                view_gen: 2,
                perf_gen: 2,
                accept_input: true,
            })
            .is_some(),
        "tab switch must wake prepare_tick"
    );
}

#[test]
fn idle_and_session_mode_transitions_and_tab_clamping() {
    fn assert_send<T: Send>() {}
    assert_send::<crate::IdleShellUi>();

    let mut shell = ShellUi::new_idle();
    assert_eq!(shell.mode(), ShellMode::Idle);
    assert_eq!(shell.tab, ShellTab::Library);
    assert!(shell.active);
    assert_eq!(ShellTab::tabs_for(ShellMode::Idle), &ShellTab::IDLE);
    assert_eq!(ShellTab::tabs_for(ShellMode::Session), &ShellTab::ALL);

    // Session-only tabs are rejected while in Idle mode.
    for tab in [ShellTab::Layout, ShellTab::Inputs, ShellTab::Performance] {
        assert!(tab.is_session_only());
        shell.switch_tab(tab, false);
        assert_eq!(
            shell.tab,
            ShellTab::Library,
            "Idle mode must ignore session-only tab {tab:?}"
        );
    }

    // Idle cycling wraps strictly across Library -> Players -> Settings -> Library.
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Players);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Settings);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Library);
    assert!(shell.cycle_tab(-1, false));
    assert_eq!(shell.tab, ShellTab::Settings);

    // Opening a session switches to Session mode and unlocks all 6 tabs.
    shell.open(
        ShellTab::Layout,
        ShellOpenArgs {
            slots: vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)],
            sync: StudioSync::default(),
            animations: false,
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: true,
        },
    );
    assert_eq!(shell.mode(), ShellMode::Session);
    assert_eq!(shell.tab, ShellTab::Layout);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Inputs);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Performance);

    // Exiting session returns to Idle mode and clamps session-only tab back to Library.
    shell.exit_session();
    assert_eq!(shell.mode(), ShellMode::Idle);
    assert_eq!(shell.tab, ShellTab::Library);
    assert!(shell.active);

    // Exiting session from a shared tab (Settings) preserves it.
    shell.open(
        ShellTab::Settings,
        ShellOpenArgs {
            slots: vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)],
            sync: StudioSync::default(),
            animations: false,
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: true,
        },
    );
    shell.exit_session();
    assert_eq!(shell.mode(), ShellMode::Idle);
    assert_eq!(shell.tab, ShellTab::Settings);
}

#[test]
fn idle_tab_transition_direction_and_animation_toggle() {
    let ctx = egui::Context::default();
    let mut shell = ShellUi::new_idle();
    shell.switch_tab(ShellTab::Settings, false);
    assert_eq!(shell.tab, ShellTab::Settings);

    // With animations enabled, transition starts eased < 1.0 with positive slide direction.
    let (ease, slide) = shell.tab_transition(&ctx, true);
    assert!((0.0..=1.0).contains(&ease));
    assert!(slide >= 0.0, "forward tab switch should slide from right");

    // Backward switch flips slide direction negative.
    shell.switch_tab(ShellTab::Library, false);
    let (_ease_b, slide_b) = shell.tab_transition(&ctx, true);
    assert!(slide_b <= 0.0, "backward tab switch should slide from left");

    // Disabling animations immediately settles to (1.0, 0.0).
    let (ease_off, slide_off) = shell.tab_transition(&ctx, false);
    assert_eq!(ease_off, 1.0);
    assert_eq!(slide_off, 0.0);
}

#[test]
fn idle_raw_events_filter_pointer_jitter_and_exit_pad_mode_on_deliberate_move() {
    let mut shell = ShellUi::new_idle();
    let mut pad_mode = true;

    // First pointer move establishes the anchor and keeps pad_mode active.
    let raw_anchor = egui::RawInput {
        focused: true,
        events: vec![egui::Event::PointerMoved(pos2(100.0, 100.0))],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_anchor, &mut pad_mode);
    assert!(pad_mode, "initial pointer anchor must not exit pad_mode");

    // Sub-threshold jitter stays in pad_mode.
    let raw_jitter = egui::RawInput {
        focused: true,
        events: vec![egui::Event::PointerMoved(pos2(104.0, 102.0))],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_jitter, &mut pad_mode);
    assert!(pad_mode, "sub-threshold pointer jitter must keep pad_mode");

    // Deliberate travel past POINTER_EXIT_PAD_DIST exits pad_mode.
    let raw_move = egui::RawInput {
        focused: true,
        events: vec![egui::Event::PointerMoved(pos2(
            100.0 + peerparty_ui_kit::shared::POINTER_EXIT_PAD_DIST + 4.0,
            100.0,
        ))],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_move, &mut pad_mode);
    assert!(!pad_mode, "deliberate pointer move must exit pad_mode");

    // Unfocused pointer move while in pad_mode is ignored and resets the anchor.
    pad_mode = true;
    let raw_unfocused = egui::RawInput {
        focused: false,
        events: vec![egui::Event::PointerMoved(pos2(500.0, 500.0))],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_unfocused, &mut pad_mode);
    assert!(pad_mode, "unfocused pointer move must not exit pad_mode");

    // Arrow key navigation exits pad_mode into keyboard nav_mode.
    let raw_key = egui::RawInput {
        focused: true,
        events: vec![egui::Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    shell.process_idle_raw_events(&raw_key, &mut pad_mode);
    assert!(!pad_mode, "keyboard arrow must switch off pad_mode");
}

#[test]
fn idle_shortcuts_route_tabs_search_rescan_and_respect_modals() {
    let ctx = egui::Context::default();
    let mut shell = ShellUi::new_idle();

    let key_raw = |key: egui::Key, modifiers: egui::Modifiers| egui::RawInput {
        focused: true,
        events: vec![egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        }],
        ..Default::default()
    };

    // Ctrl+Tab cycles Library -> Players.
    let mut got = IdleShortcutResult::default();
    ctx.run_ui(key_raw(egui::Key::Tab, egui::Modifiers::COMMAND), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert_eq!(got.switched_tab, Some((ShellTab::Players, true)));

    // Ctrl+3 jumps directly to Settings.
    ctx.run_ui(key_raw(egui::Key::Num3, egui::Modifiers::COMMAND), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert_eq!(got.switched_tab, Some((ShellTab::Settings, true)));

    // Ctrl+F switches to Library and focuses search.
    shell.switch_tab(ShellTab::Settings, false);
    ctx.run_ui(key_raw(egui::Key::F, egui::Modifiers::COMMAND), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert_eq!(got.switched_tab, Some((ShellTab::Library, false)));
    assert!(got.focus_search);

    // F5 on Library triggers rescan when not already scanning.
    shell.switch_tab(ShellTab::Library, false);
    ctx.run_ui(key_raw(egui::Key::F5, egui::Modifiers::NONE), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert!(got.rescan);

    // Slash focuses search only when not typing and no modal is open.
    ctx.run_ui(key_raw(egui::Key::Slash, egui::Modifiers::NONE), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, true, true);
    })
    .textures_delta
    .clear();
    assert!(!got.focus_search, "slash while typing must not steal focus");
    ctx.run_ui(key_raw(egui::Key::Slash, egui::Modifiers::NONE), |_| {
        got = shell.handle_idle_shortcuts(&ctx, true, false, false, true);
    })
    .textures_delta
    .clear();
    assert!(
        !got.focus_search,
        "slash with modal open must not steal focus"
    );
    ctx.run_ui(key_raw(egui::Key::Slash, egui::Modifiers::NONE), |_| {
        got = shell.handle_idle_shortcuts(&ctx, false, false, false, true);
    })
    .textures_delta
    .clear();
    assert!(got.focus_search);
}

#[test]
fn unified_snack_and_error_toast_lifecycle() {
    let ctx = egui::Context::default();
    let mut shell = ShellUi::new_idle();
    assert!(!shell.has_toast());
    assert!(!shell.has_error_toast());

    // Ok snack is transient and non-dismissible.
    shell.show_snack("Saved!", SnackTone::Ok);
    assert!(shell.has_toast());
    assert!(!shell.has_error_toast());

    // Error snack is persistent and dismissible.
    shell.show_snack("Firewall rule failed", SnackTone::Error);
    assert!(shell.has_toast());
    assert!(shell.has_error_toast());

    // Esc in Session mode dismisses a persistent error toast before closing the shell.
    let mut esc_handled = false;
    let mut events = Vec::new();
    let mut close_reason = None;
    shell.handle_esc_dismiss(
        &mut esc_handled,
        crate::lifecycle::EscDismissFlags {
            modal_open: false,
            popup_open: false,
            wants_kb: false,
            push_release: false,
        },
        &mut events,
        &mut close_reason,
    );
    assert!(
        !shell.has_toast(),
        "Esc should dismiss persistent error toast first"
    );
    assert!(
        close_reason.is_none(),
        "dismissing error toast must not close the shell"
    );

    // Second Esc with no error toast requests shell close.
    esc_handled = false;
    shell.handle_esc_dismiss(
        &mut esc_handled,
        crate::lifecycle::EscDismissFlags {
            modal_open: false,
            popup_open: false,
            wants_kb: false,
            push_release: false,
        },
        &mut events,
        &mut close_reason,
    );
    assert_eq!(close_reason, Some("Esc"));

    // draw_snack_pill paints active toast and returns None once expired.
    let area = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let mut painted = None;
    ctx.run_ui(egui::RawInput::default(), |_| {
        painted = ShellUi::draw_snack_pill(
            &ctx,
            area,
            "Controller connected",
            SnackTone::PadConnected,
            Instant::now(),
            Some(Duration::from_secs(4)),
        );
    })
    .textures_delta
    .clear();
    let (rect, dismissed) = painted.expect("fresh snack should paint");
    assert!(rect.width() > 40.0 && rect.height() > 20.0);
    assert!(!dismissed);

    let expired_at = Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or_else(Instant::now);
    ctx.run_ui(egui::RawInput::default(), |_| {
        painted = ShellUi::draw_snack_pill(
            &ctx,
            area,
            "Expired",
            SnackTone::Ok,
            expired_at,
            Some(Duration::from_secs(5)),
        );
    })
    .textures_delta
    .clear();
    assert!(painted.is_none(), "expired snack should not paint");
}

#[test]
fn idle_top_and_bottom_bars_render_cleanly_in_desktop_and_pad_modes() {
    let ctx = egui::Context::default();
    let mut shell = ShellUi::new_idle();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(1280.0, 720.0),
        )),
        ..Default::default()
    };

    let mut bar_id_count = 0usize;
    let mut desktop_hints = 0usize;
    let mut pad_hints = 0usize;
    ctx.run_ui(raw.clone(), |ui| {
        let top_out = shell.draw_idle_top_bar(
            ui,
            &IdleTopBarState {
                library_count: 12,
                pad_mode: false,
                pad_style: peerparty_input::pad::Style::Xbox,
                pad_count: 2,
                pad_tooltip: "Pad 1\nPad 2".into(),
                room_summary: "Room ABCD".into(),
                room_dot: Some(peerparty_ui_kit::theme::GOOD),
                version_tag: "v1.0.0".into(),
                custom_chrome: true,
                maximized: false,
                embedded_live_session: false,
                running_sessions: 0,
                confirm_close: false,
                focus_close_cancel: false,
                close_hold_progress: 0.0,
                pending_launch: None,
            },
        );
        bar_id_count = top_out.bar_ids.len();
        desktop_hints = shell.draw_idle_bottom_bar(
            ui,
            &IdleBottomBarState {
                pad_mode: false,
                pad_style: peerparty_input::pad::Style::Xbox,
                visible_count: 12,
                scanning: false,
                version_tag: "v1.0.0".into(),
                focus: crate::IdleBottomBarFocus {
                    has_selected_game: true,
                    in_grid: true,
                    ..Default::default()
                },
                can_start_play: false,
                show_page_hint: true,
                modals: crate::IdleBottomBarModals::default(),
            },
        );
        pad_hints = shell.draw_idle_bottom_bar(
            ui,
            &IdleBottomBarState {
                pad_mode: true,
                pad_style: peerparty_input::pad::Style::PlayStation,
                visible_count: 12,
                scanning: false,
                version_tag: "v1.0.0".into(),
                focus: crate::IdleBottomBarFocus {
                    has_selected_game: true,
                    search_non_empty: true,
                    in_grid: true,
                    ..Default::default()
                },
                can_start_play: false,
                show_page_hint: true,
                modals: crate::IdleBottomBarModals::default(),
            },
        );
    })
    .textures_delta
    .clear();
    assert!(
        bar_id_count >= 3,
        "idle top bar should register at least the 3 global tabs"
    );
    assert!(desktop_hints >= 2, "desktop bottom bar should render hints");
    assert!(pad_hints >= 4, "gamepad bottom bar should render hints");
}

#[test]
fn embedded_desktop_slot_and_command_routes_through_shell() {
    use std::sync::Arc;
    let mut shell = crate::ShellUi::new(true);
    let desktop = crate::desktop::DesktopState::new_embedded(
        egui::Context::default(),
        Arc::new(crate::backend::NoopAppBackend),
    );
    shell.set_desktop_slot(crate::desktop::DesktopSlot::Owned(Box::new(desktop)));
    shell.tab = ShellTab::Library;
    assert!(!shell.input_stage_open());

    shell.forget_cached_images();
    shell.arm_panel_focus();
    shell.input.last_nav_was_pad = true;
    shell.input.pad_scroll_y = 240.0;
    shell.close_now();
    let pad_mode = shell.with_desktop_ref(|d| d.nav.pad_mode).unwrap_or(false);
    let pad_scroll = shell
        .with_desktop_ref(|d| d.nav.pad_scroll_y)
        .unwrap_or(-1.0);
    let focus_first = shell
        .with_desktop_ref(|d| d.nav.focus_first)
        .unwrap_or(false);
    assert!(
        pad_mode,
        "close_now must preserve controller pad_mode for the desktop state"
    );
    assert_eq!(pad_scroll, 0.0, "close_now must clear pad scroll velocity");
    assert!(focus_first, "arm_panel_focus must set nav.focus_first");
    shell.detach_desktop();
    assert!(shell.with_desktop_ref(|_| ()).is_none());
}

#[test]
fn idle_osk_helpers_honor_explicit_steamos_flag() {
    assert!(crate::IdleShellUi::can_open_osk_for(true, true));
    assert!(!crate::IdleShellUi::can_open_osk_for(false, true));
    let mut shell = crate::IdleShellUi::new_desktop();
    shell.on_steamos = true;
    assert!(
        !shell.trigger_osk_for(true, false),
        "explicit on_steamos=false must override shell.on_steamos when not in Gamescope"
    );
    assert!(!shell.osk_triggered());
}

#[test]
fn losing_accept_input_releases_pointer_and_cancels_active_drag() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: f32::NAN,
            overlay_scale: f32::INFINITY,
            cursor_rel_px: Some((1500, 300)),
            initial_pad: 0,
            show_pointer: true,
        },
    );
    assert!(shell.ppp.is_finite() && shell.ppp >= 0.75);
    shell.stage_t = 1.0;
    let perf = PerfSnapshot::default();
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.0,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    let p2_center = shell.inputs_tab.pane_rects[1].1.center();
    shell.pointer.cursor = p2_center;
    shell.pointer.down = true;
    shell.inputs_tab.input_drag = Some(InputDrag {
        device: StageDevice::Keyboard {
            key: 0x1111,
            label: "Mechanical Keyboard".into(),
        },
        from_pane: None,
        origin: pos2(1500.0, 300.0),
        start_pos: pos2(1500.0, 300.0),
        ghost_pos: p2_center,
        phase: DragPhase::Active {
            picked_at: Instant::now(),
        },
    });

    // System overlay takes input focus (`accept_input = false`): pointer.down must reset
    // and active input_drag must cancel without accidentally assigning to P2.
    let (actions, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.1,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: false,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        !shell.pointer.down,
        "pointer.down must reset when accept_input drops"
    );
    assert!(
        shell.inputs_tab.input_drag.is_none(),
        "active input drag must cancel when accept_input drops"
    );
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, ShellAction::AssignInputDevice { .. })),
        "cancelling drag on focus loss must not drop-assign onto the hovered pane"
    );
}

#[test]
fn losing_accept_input_releases_primary_and_secondary_without_clicking() {
    struct CleanupGuard(
        #[expect(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            #[cfg(unix)]
            input::capture(false);
            let _ = input::take();
        }
    }
    let _guard = CleanupGuard(input::TEST_LOCK.lock());
    let _ = input::take();

    let push_btn = |left: bool, down: bool| {
        #[cfg(windows)]
        input::push_local(input::Input::Button { left, down });
        #[cfg(unix)]
        {
            input::capture(true);
            input::push_button(left, down);
        }
    };

    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((400, 300)),
            initial_pad: 0,
            show_pointer: true,
        },
    );
    shell.stage_t = 1.0;
    let perf = PerfSnapshot::default();
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.0,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }

    // Press both primary and secondary mouse buttons while input is accepted.
    push_btn(true, true);
    push_btn(false, true);
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.05,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: true,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(shell.pointer.down);
    assert!(
        shell
            .ctx
            .input(|i| i.pointer.button_down(egui::PointerButton::Primary))
    );
    assert!(
        shell
            .ctx
            .input(|i| i.pointer.button_down(egui::PointerButton::Secondary))
    );

    // Dropping accept_input must release both buttons without generating a click.
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.1,
        pad: StudioPad::default(),
        studio_info: &info,
        view: &view,
        perf: &perf,
        gpu_mode: true,
        hwnd: 0,
        accept_input: false,
    });
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(!shell.pointer.down);
    assert!(
        !shell.ctx.input(|i| i.pointer.any_down()),
        "all egui pointer buttons must be released when accept_input drops"
    );
    assert!(
        !shell.ctx.input(|i| i.pointer.any_click()),
        "focus-loss release must not trigger an egui click on the widget under the cursor"
    );
    assert!(
        shell.ctx.input(|i| i.pointer.latest_pos()).is_none(),
        "focus-loss release must clear pointer hover via PointerGone"
    );
}

#[test]
fn one_copy_session_has_no_layout_tab() {
    let mut shell = ShellUi::new(false);
    assert!(shell.tabs().contains(&ShellTab::Layout));
    shell.set_single_copy(true);
    assert_eq!(shell.tabs(), &ShellTab::SINGLE_COPY);
    assert!(!shell.tabs().contains(&ShellTab::Layout));

    shell.tab = ShellTab::Settings;
    shell.switch_tab(ShellTab::Layout, false);
    assert_eq!(shell.tab, ShellTab::Settings);
    assert!(shell.cycle_tab(1, false));
    assert_eq!(shell.tab, ShellTab::Inputs);

    // A shell with no session keeps its tabs.
    let mut idle = ShellUi::new_idle();
    idle.set_single_copy(true);
    assert_eq!(idle.tabs(), &ShellTab::IDLE);

    // Enabling single-copy mode while on Layout clamps back to Players.
    shell.set_single_copy(false);
    shell.tab = ShellTab::Layout;
    shell.set_single_copy(true);
    assert_eq!(shell.tab, ShellTab::Players);

    // Opening directly on Layout in single-copy mode clamps to Players.
    shell.open(
        ShellTab::Layout,
        ShellOpenArgs {
            slots: vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)],
            sync: StudioSync::default(),
            animations: false,
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: true,
        },
    );
    assert_eq!(shell.tab, ShellTab::Players);
}
