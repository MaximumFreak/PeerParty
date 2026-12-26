use super::sample_inputs_view;
use crate::*;
use eframe::egui::vec2;
use peerparty_layout::{StudioPad, StudioSync};
use peerparty_protocol::session::PaneSlot;
type ShellUi = crate::ShellUi;

#[test]
fn open_launching_warmup_passes_produce_deltas_and_final_layer() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new(true);
    let (slots, info, view) = sample_inputs_view();
    shell.open_launching(ShellOpenArgs {
        slots,
        sync: StudioSync::Full,
        animations: false,
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        cursor_rel_px: None,
        initial_pad: 0,
        show_pointer: true,
    });
    let perf = PerfSnapshot::default();
    let mut saw_font_delta = false;
    for pass in 0..3 {
        shell.mark_dirty();
        let (actions, frame, stage_px) = shell.tick(ShellTickArgs {
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: 1.0 + pass as f64 * 0.016,
            pad: StudioPad::default(),
            studio_info: &info,
            view: &view,
            perf: &perf,
            gpu_mode: true,
            hwnd: 0,
            accept_input: pass == 2,
        });
        assert!(actions.is_empty());
        assert!(stage_px.is_some());
        let (layer, mut delta) = frame.expect("marked-dirty launching pass must emit a GPU layer");
        assert!(!layer.shapes.is_empty());
        if !delta.set.is_empty() {
            saw_font_delta = true;
        }
        delta.clear();
    }
    assert!(
        saw_font_delta,
        "offscreen warm-up passes should emit initial font/texture deltas"
    );
}

#[test]
fn tracked_modifier_keys_drive_current_modifiers_for_shift_tab_close() {
    let mut shell = ShellUi::new(true);
    assert!(!shell.current_modifiers().shift);
    shell.input.mods.shift_down = true;
    assert!(
        shell.current_modifiers().shift,
        "tracked Shift state must be visible to Shift+Tab close even when OS key_down is false"
    );
    shell.input.mods.ctrl_down = true;
    assert!(shell.current_modifiers().ctrl);
    shell.input.mods.alt_down = true;
    assert!(shell.current_modifiers().alt);
    shell.input.mods.shift_down = false;
    assert!(!shell.current_modifiers().shift);
}

#[cfg(unix)]
#[test]
fn take_overlay_pixels_returns_none_while_idle_until_marked_dirty() {
    let mut shell = ShellUi::new(false);
    assert!(shell.take_overlay_pixels().is_none());

    let mut canvas = peerparty_gfx::raster::Canvas::new(2, 2);
    canvas.px.fill(0xFF_11_22_33); // ARGB: A=FF, R=11, G=22, B=33
    let built = ShellUi::build_overlay_rgba(&canvas).expect("2x2 overlay");
    assert_eq!((built.width, built.height), (2, 2));
    assert_eq!(&built.rgba[0..4], &[0x11, 0x22, 0x33, 0xFF]);

    shell.cache.overlay_rgba = Some(built);
    shell.cache.overlay_dirty = true;
    assert!(
        shell.take_overlay_pixels().is_some(),
        "first take yields updated overlay"
    );
    assert!(
        shell.take_overlay_pixels().is_none(),
        "idle second take avoids redundant upload"
    );

    shell.mark_dirty();
    assert!(
        shell.take_overlay_pixels().is_some(),
        "mark_dirty re-arms overlay upload for recreated outputs"
    );
}

#[test]
fn stage_rect_for_aspect_preserves_target_monitor_aspect_ratio() {
    // Host monitor is 16:10 (Steam Deck 1280x800), previewing a 16:9 TV or 9:16 portrait display.
    let deck = vec2(1280.0, 800.0);
    let tv_stage = compute_stage_rect_for_aspect(deck, 16.0 / 9.0, ShellTab::Layout, 1.0);
    let tv_ratio = tv_stage.width() / tv_stage.height();
    assert!(
        (tv_ratio - 16.0 / 9.0).abs() < 0.02,
        "expected 16:9 stage ratio, got {tv_ratio:.3}"
    );

    let portrait_stage = compute_stage_rect_for_aspect(deck, 9.0 / 16.0, ShellTab::Players, 1.0);
    let portrait_ratio = portrait_stage.width() / portrait_stage.height();
    assert!(
        (portrait_ratio - 9.0 / 16.0).abs() < 0.02,
        "expected 9:16 stage ratio, got {portrait_ratio:.3}"
    );
    assert!(
        portrait_stage.width() < tv_stage.width(),
        "portrait preview should be narrower than landscape"
    );
}

#[cfg(unix)]
#[test]
fn off_monitor_esc_does_not_dismiss_shell_ui() {
    struct UnixInputGuard(
        #[expect(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for UnixInputGuard {
        fn drop(&mut self) {
            input::capture(false);
            input::set_capture_monitor(None);
            input::clear_keys();
            let _ = input::take();
        }
    }

    let _guard = UnixInputGuard(input::TEST_LOCK.lock());
    input::clear_keys();
    input::set_capture_monitor(Some(1));
    input::capture(true);
    let _ = input::take();

    let mut shell = ShellUi::new(false);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open(
        ShellTab::Players,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: true,
        },
    );
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 2,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 2,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();

    // Warm up initial frame so ShellUi is rendered and idle.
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
    assert!(shell.is_visible() && shell.is_opening());

    // Esc pressed on unblocked Monitor 0 sets KEYS_DOWN[0x1B] but must not dismiss Monitor 1's ShellUi.
    assert!(!input::push_key_on(0, 0x1B, true));
    assert!(peerparty_display::desktop::key_down(0x1B));
    assert!(!input::global_esc_down());
    let (actions, layer, _) = shell.tick(ShellTickArgs {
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
    assert!(
        actions.is_empty(),
        "Monitor 0 Esc must not close Monitor 1 ShellUi (got {} actions)",
        actions.len()
    );
    assert!(shell.is_visible() && shell.is_opening());
    assert!(!input::push_key_on(0, 0x1B, false));

    // Esc pressed on captured Monitor 1 enters QUEUE and dismisses ShellUi.
    assert!(input::push_key_on(1, 0x1B, true));
    let (actions, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.10,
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
    assert!(
        actions.iter().any(|a| matches!(a, ShellAction::Resume)),
        "Monitor 1 Esc must dismiss ShellUi (got {} actions)",
        actions.len()
    );
    assert!(!shell.is_opening());
}

#[cfg(unix)]
#[test]
fn off_monitor_modifiers_and_tab_do_not_leak_into_shell_ui() {
    struct UnixInputGuard(
        #[expect(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for UnixInputGuard {
        fn drop(&mut self) {
            input::capture(false);
            input::set_capture_monitor(None);
            input::clear_keys();
            let _ = input::take();
        }
    }

    let _guard = UnixInputGuard(input::TEST_LOCK.lock());
    input::clear_keys();
    input::set_capture_monitor(Some(1));
    input::capture(true);
    let _ = input::take();

    // Monitor 0 holds Shift, Ctrl, Alt, and Tab while Monitor 1 opens ShellUi.
    assert!(!input::push_key_on(0, 0xA0, true));
    assert!(!input::push_key_on(0, 0xA2, true));
    assert!(!input::push_key_on(0, 0xA4, true));
    assert!(!input::push_key_on(0, 0x09, true));

    let mut shell = ShellUi::new(false);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    shell.open(
        ShellTab::Layout,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: true,
        },
    );
    assert!(
        !shell.input.mods.shift_down && !shell.input.mods.ctrl_down && !shell.input.mods.alt_down
    );
    assert!(
        shell.input.tab_armed,
        "Monitor 0 Tab must not disarm Monitor 1 ShellUi"
    );
    let mods = shell.current_modifiers();
    assert!(
        !mods.shift && !mods.ctrl && !mods.alt,
        "Monitor 0 modifiers must not leak into current_modifiers()"
    );

    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 2,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 2,
            ..Default::default()
        },
        ..Default::default()
    };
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
    assert!(
        !shell.input.mods.alt_down,
        "Monitor 0 Alt must not flip ShellUi alt_down during tick"
    );

    // Monitor 1 pressing Alt still toggles ShellUi alt_down cleanly.
    assert!(input::push_key_on(1, 0xA4, true));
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
    assert!(
        shell.input.mods.alt_down,
        "Monitor 1 Alt must toggle ShellUi alt_down"
    );
    assert!(shell.current_modifiers().alt);
}

#[test]
fn shift_from_os_self_heals_while_hook_shift_persists() {
    let _lock = input::TEST_LOCK.lock();
    let _ = input::take();
    let mut shell = ShellUi::new(false);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test".into(),
            player_count: 1,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    shell.open(
        ShellTab::Players,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((1500, 400)),
            initial_pad: 0,
            show_pointer: true,
        },
    );
    // Simulate Shift held when Shift+Tab opened the shell, whose OS release was missed.
    shell.input.mods.shift_down = true;
    shell.input.mods.shift_from_os = true;
    shell.mark_dirty();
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
    if input::allow_global_key_poll() && !peerparty_display::desktop::key_down(0x10) {
        assert!(
            !shell.input.mods.shift_down && !shell.input.mods.shift_from_os,
            "OS-seeded shift_down must self-heal once OS Shift is up"
        );
    }
    // Shift pressed via hook while ShellUi is open (`shift_from_os == false`) must persist.
    shell.input.mods.shift_down = true;
    shell.input.mods.shift_from_os = false;
    shell.mark_dirty();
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
    assert!(
        shell.input.mods.shift_down,
        "hook-tracked shift_down must persist for Shift+Tab close"
    );
}

#[test]
fn wheel_scroll_stays_vertical_after_reopen_and_arms_fast_anim() {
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
    let _lock = CleanupGuard(input::TEST_LOCK.lock());
    let _ = input::take();
    let mut shell = ShellUi::new(false);
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    let info = StudioInfo {
        screen: (1920, 1080),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test".into(),
            player_count: 1,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    // Open (launch), close + evict (zoom into game), then reopen (Shift+Tab).
    shell.open_launching(ShellOpenArgs {
        slots: slots.clone(),
        sync: StudioSync::Full,
        animations: false,
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        cursor_rel_px: Some((1500, 400)),
        initial_pad: 0,
        show_pointer: true,
    });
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
    shell.close_now();
    if let Some(mut td) = shell.drain_eviction_delta() {
        td.clear();
    }
    shell.open(
        ShellTab::Players,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((1500, 400)),
            initial_pad: 0,
            show_pointer: true,
        },
    );
    // Even with Shift held (e.g. immediately after Shift+Tab), wheel must scroll vertically.
    shell.input.mods.shift_down = true;
    shell.input.mods.shift_from_os = false;
    #[cfg(windows)]
    input::push_local(input::Input::Wheel(-1.0));
    #[cfg(unix)]
    {
        input::capture(true);
        input::push_wheel(-1.0);
    }
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 2.0,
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
    let wheel = shell.ctx.input(|i| {
        i.events.iter().find_map(|ev| match ev {
            egui::Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } => Some((*unit, *delta, *modifiers)),
            _ => None,
        })
    });
    assert_eq!(
        wheel,
        Some((
            egui::MouseWheelUnit::Point,
            vec2(0.0, -120.0),
            egui::Modifiers::NONE
        )),
        "vertical wheel after reopen must emit 120pt Point delta with no Shift modifier"
    );
    shell.cache.egui_fast_anim = true;
    assert!(
        shell.is_fast_animating(),
        "active egui smooth-scroll/tween must arm fast 8ms tick pacing"
    );
}

#[test]
fn shell_pad_mode_starts_active_on_steamos_and_ignores_synthetic_pointer_jitter() {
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
    let _lock = CleanupGuard(input::TEST_LOCK.lock());
    let _ = input::take();
    let mut shell = ShellUi::new(false);
    shell.on_steamos = true;
    let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
    let info = StudioInfo {
        screen: (1280, 800),
        monitor_count: 1,
        players: vec![],
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None],
    };
    let view = ShellSessionView {
        session: ShellPlayersView {
            game_name: "Test".into(),
            player_count: 1,
            ..Default::default()
        },
        chrome: ShellChromeView {
            monitor_count: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let perf = PerfSnapshot::default();
    // Even with show_pointer=true (e.g. SteamOS Desktop Mode), on_steamos starts in pad mode.
    shell.open(
        ShellTab::Layout,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1280, 800),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: true,
        },
    );
    assert!(
        shell.input.last_nav_was_pad,
        "SteamOS should start ShellUi in controller hint mode"
    );
    assert!(
        !shell.pointer.visible,
        "SteamOS should hide software pointer until deliberate mouse move"
    );

    // Initial synthetic Input::Pos establishes baseline without clearing pad mode.
    #[cfg(windows)]
    input::push_local(input::Input::Pos { x: 640, y: 400 });
    #[cfg(unix)]
    {
        input::capture(true);
        input::push_pos(640, 400);
    }
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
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
    assert!(
        shell.input.last_nav_was_pad,
        "initial Input::Pos must not exit pad mode"
    );

    // Sub-threshold Input::Move jitter stays in pad mode.
    #[cfg(windows)]
    input::push_local(input::Input::Move { dx: 2, dy: 1 });
    #[cfg(unix)]
    input::push_move(2, 1);
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.1,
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
    assert!(
        shell.input.last_nav_was_pad,
        "sub-threshold pointer jitter must not exit pad mode"
    );

    // Deliberate pointer travel exits pad mode and reveals the pointer.
    #[cfg(windows)]
    input::push_local(input::Input::Pos { x: 680, y: 400 });
    #[cfg(unix)]
    input::push_pos(680, 400);
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1280, 800),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.2,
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
    assert!(
        !shell.input.last_nav_was_pad,
        "deliberate pointer move must exit pad mode"
    );
    assert!(
        shell.pointer.visible,
        "deliberate pointer move must reveal pointer"
    );
}
