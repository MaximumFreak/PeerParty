use std::time::Instant;

use crate::inputs::{layout_pane_chips, next_unassigned_pane, step_target_pane};
use crate::*;
use eframe::egui::{self, Modifiers, Pos2, Rect, pos2, vec2};
#[cfg(unix)]
use peerparty_display::unix::input;
#[cfg(windows)]
use peerparty_input::input;
use peerparty_input::pad::Style;
use peerparty_input::stage::StageDevice;
use peerparty_layout::{StudioPad, StudioSync};
use peerparty_perf::PerfSnapshot;
use peerparty_rt::launch_types::InstanceInputs;
type ShellUi = crate::ShellUi;
use super::sample_inputs_view;

#[test]
fn inputs_tab_renders_categorized_devices_and_dimmed_live_panes() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: true,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((200, 200)),
            initial_pad: 0,
            show_pointer: true,
        },
    );
    shell.stage_t = 1.0;

    let perf = PerfSnapshot::default();
    let (acts, layer, stage_px) = shell.tick(ShellTickArgs {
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
    assert!(acts.is_empty());
    assert!(layer.is_some());
    assert!(stage_px.is_some());
    assert_eq!(
        shell.inputs_tab.pane_rects.len(),
        2,
        "both dimmed live panes should be registered"
    );
    assert!(shell.inputs_tab.pane_rects[0].1.max.x <= shell.inputs_tab.pane_rects[1].1.min.x + 1.0);
    assert!(
        shell.inputs_tab.any_active,
        "active keyboard should keep Touch-to-Identify pulse alive"
    );
    assert!(shell.is_animating());
    if let Some((_, mut td)) = layer {
        td.clear();
    }
}

#[test]
fn inputs_tab_drag_drop_assigns_to_pane_and_snaps_back_on_miss() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
    let (slots, info, view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: true,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((1500, 300)),
            initial_pad: 0,
            show_pointer: true,
        },
    );
    shell.stage_t = 1.0;
    let perf = PerfSnapshot::default();
    // Initial frame populates `pane_rects`.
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
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };

    // Simulate active sidebar drag released directly onto P2's dimmed live pane.
    shell.inputs_tab.input_drag = Some(InputDrag {
        device: kb.clone(),
        from_pane: None,
        origin: pos2(1500.0, 300.0),
        start_pos: pos2(1500.0, 300.0),
        ghost_pos: p2_center,
        phase: DragPhase::Active {
            picked_at: Instant::now(),
        },
    });
    shell.pointer.cursor = p2_center;
    shell.pointer.down = false;
    let mut actions = Vec::new();
    let stage_rect = compute_stage_rect(vec2(1920.0, 1080.0), ShellTab::Inputs, 1.0);
    shell.draw_inputs_stage_overlay(
        &shell.ctx.clone(),
        crate::inputs_stage::InputsStageArgs {
            stage_rect,
            ease: 1.0,
            studio_info: &info,
            view: &view,
            cursor: p2_center,
            pointer_down: false,
            pressed_now: false,
            released_now: true,
            clicked_mon_pill: false,
        },
        &mut actions,
    );
    assert!(
        actions.iter().any(
            |a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)
        ),
        "dropping onto P2 should emit AssignInputDevice"
    );
    assert_eq!(
        shell.inputs_tab.drop_ripples.len(),
        1,
        "drop should spawn an expanding ripple"
    );

    // Simulate active sidebar drag released outside all panes -> snap-back animation.
    shell.inputs_tab.input_drag = Some(InputDrag {
        device: kb.clone(),
        from_pane: None,
        origin: pos2(1500.0, 300.0),
        start_pos: pos2(1500.0, 300.0),
        ghost_pos: pos2(1600.0, 900.0),
        phase: DragPhase::Active {
            picked_at: Instant::now(),
        },
    });
    actions.clear();
    shell.draw_inputs_stage_overlay(
        &shell.ctx.clone(),
        crate::inputs_stage::InputsStageArgs {
            stage_rect,
            ease: 1.0,
            studio_info: &info,
            view: &view,
            cursor: pos2(1600.0, 900.0),
            pointer_down: false,
            pressed_now: false,
            released_now: true,
            clicked_mon_pill: false,
        },
        &mut actions,
    );
    assert!(
        actions.is_empty(),
        "missing all panes from sidebar should not assign"
    );
    assert_eq!(
        shell.inputs_tab.snap_backs.len(),
        1,
        "miss should trigger smooth snap-back"
    );
}

#[test]
fn inputs_tab_controller_pick_step_assign_and_cancel_flow() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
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
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: false,
        },
    );
    let perf = PerfSnapshot::default();
    // Frame 1: focus lands on first device card (Mechanical Keyboard).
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
    // Frame 2: press South (A) on focused device card -> enters pane-targeting mode on P1 (0).
    let pad_a = StudioPad {
        buttons: peerparty_input::pad::SOUTH,
        connected: true,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.1,
        pad: pad_a,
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
        shell.inputs_tab.selected_device.is_some(),
        "pressing A on device card should pick it up"
    );
    assert_eq!(
        shell.inputs_tab.pad_target_pane,
        Some(0),
        "initial target should be unassigned P1"
    );

    // Release A, then press Right on D-pad -> target moves to P2 (1).
    let pad_idle = StudioPad {
        connected: true,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.2,
        pad: pad_idle,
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
    let pad_right = StudioPad {
        buttons: peerparty_input::pad::RIGHT,
        connected: true,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.3,
        pad: pad_right,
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
    assert_eq!(
        shell.inputs_tab.pad_target_pane,
        Some(1),
        "D-pad Right should move halo to P2"
    );

    // Press B (East) -> cancels pane-targeting mode WITHOUT closing the shell!
    let pad_b = StudioPad {
        buttons: peerparty_input::pad::EAST,
        connected: true,
        ..StudioPad::default()
    };
    let (acts, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.4,
        pad: pad_b,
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
    assert!(acts.is_empty());
    assert!(
        shell.is_opening(),
        "B while targeting must cancel targeting, not close shell"
    );
    assert!(shell.inputs_tab.pad_target_pane.is_none());
    assert!(shell.inputs_tab.selected_device.is_none());

    // Pick again and press A -> assigns to P2!
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };
    shell.inputs_tab.selected_device = Some(kb.clone());
    shell.inputs_tab.pad_target_pane = Some(1);
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.5,
        pad: pad_idle,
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
    let (acts, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: 1.6,
        pad: pad_a,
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
        acts.iter().any(
            |a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)
        ),
        "pressing A in pane-targeting mode should assign device to targeted pane"
    );
    assert!(shell.inputs_tab.pad_target_pane.is_none());
    assert!(shell.inputs_tab.selected_device.is_none());
}

#[test]
fn inputs_tab_quick_assign_pills_toggle_assign_and_unassign() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
    let (slots, info, mut view) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((200, 200)),
            initial_pad: 0,
            show_pointer: true,
        },
    );
    let perf = PerfSnapshot::default();
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };
    let (tok, _) = kb.name_entry();

    // Render twice so egui ScrollArea / Area layout settles before reading P1 pill rect.
    for t in [1.0, 1.05] {
        shell.cache.dirty = true;
        let (_, layer, _) = shell.tick(ShellTickArgs {
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: t,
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
    }
    let p1_rect = shell
        .ctx
        .data(|d| d.get_temp::<Rect>(egui::Id::unique(("shell-inputs-pill", &tok, 0usize))))
        .expect("P1 quick-assign pill rect recorded");

    // Click P1 pill when unassigned -> emits AssignInputDevice { target: 0 }.
    let mut actions = Vec::new();
    let click_at = |shell: &mut ShellUi,
                    view: &ShellSessionView,
                    pos: Pos2,
                    t0: f64,
                    actions: &mut Vec<ShellAction>| {
        let stage_rect = compute_stage_rect(vec2(1920.0, 1080.0), ShellTab::Inputs, 1.0);
        for (dt, down, pressed, released) in [
            (0.0, false, false, false),
            (0.05, true, true, false),
            (0.10, false, false, true),
        ] {
            let mut evs = vec![egui::Event::PointerMoved(pos)];
            if pressed || released {
                evs.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: down,
                    modifiers: Modifiers::NONE,
                });
            }
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0))),
                time: Some(t0 + dt),
                focused: true,
                events: evs,
                ..Default::default()
            };
            let mut out = shell.ctx.clone().run_ui(raw, |ui| {
                let mut sa = Vec::new();
                let mut ask_close = false;
                shell.draw_shell(
                    ui,
                    crate::chrome::DrawShellArgs {
                        screen: vec2(1920.0, 1080.0),
                        stage_rect,
                        studio_info: &info,
                        view,
                        perf: &perf,
                        pad_style: Style::Xbox,
                        pad_connected: false,
                        cursor: pos,
                        pointer_down: down,
                        pressed_now: pressed,
                        released_now: released,
                        alt_down: false,
                    },
                    &mut sa,
                    actions,
                    &mut ask_close,
                );
            });
            out.textures_delta.clear();
        }
    };
    click_at(&mut shell, &view, p1_rect.center(), 1.2, &mut actions);
    assert!(
        actions.iter().any(
            |a| matches!(a, ShellAction::AssignInputDevice { target: 0, device } if device == &kb)
        ),
        "clicking unassigned P1 pill should emit AssignInputDevice"
    );

    // Apply assignment to view and click P1 pill again -> emits UnassignInputDevice { target: 0 }.
    peerparty_input::stage::assign_device_to_instance(&mut view.input.profiles, 0, &kb);
    actions.clear();
    click_at(&mut shell, &view, p1_rect.center(), 1.6, &mut actions);
    assert!(
        actions.iter().any(
            |a| matches!(a, ShellAction::UnassignInputDevice { target: 0, device } if device == &kb)
        ),
        "clicking already-assigned P1 pill should toggle/unassign it"
    );
}

#[test]
fn inputs_tab_single_esc_cancels_drag_or_selection_without_closing_shell() {
    let mut shell = ShellUi::new();
    let (slots, _, _) = sample_inputs_view();
    shell.open(
        ShellTab::Inputs,
        ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: Some((200, 200)),
            initial_pad: 0,
            show_pointer: true,
        },
    );
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };

    // Active drag: calling handle_esc_dismiss twice with the same `esc_handled` guard
    // (simulating both `esc_now` polling and `Input::Key { vk: 0x1B }` arriving on one tick)
    // must cancel only the drag and leave the shell open.
    shell.inputs_tab.input_drag = Some(InputDrag {
        device: kb.clone(),
        from_pane: None,
        origin: pos2(1500.0, 300.0),
        start_pos: pos2(1500.0, 300.0),
        ghost_pos: pos2(900.0, 400.0),
        phase: DragPhase::Active {
            picked_at: Instant::now(),
        },
    });
    let mut esc_handled = false;
    let mut events = Vec::new();
    let mut close_reason = None;
    shell.handle_esc_dismiss(
        &mut esc_handled,
        crate::lifecycle::EscDismissFlags {
            modal_open: false,
            popup_open: false,
            wants_kb: false,
            push_release: true,
        },
        &mut events,
        &mut close_reason,
    );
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
        shell.inputs_tab.input_drag.is_none(),
        "Esc should cancel active drag"
    );
    assert!(
        close_reason.is_none(),
        "single Esc press must not cascade into closing shell"
    );

    // Selected device + pane targeting: same single-Esc guard cancels only targeting.
    shell.inputs_tab.selected_device = Some(kb);
    shell.inputs_tab.pad_target_pane = Some(0);
    esc_handled = false;
    shell.handle_esc_dismiss(
        &mut esc_handled,
        crate::lifecycle::EscDismissFlags {
            modal_open: false,
            popup_open: false,
            wants_kb: false,
            push_release: true,
        },
        &mut events,
        &mut close_reason,
    );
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
    assert!(shell.inputs_tab.selected_device.is_none());
    assert!(shell.inputs_tab.pad_target_pane.is_none());
    assert!(
        close_reason.is_none(),
        "single Esc press must not close shell while clearing selection"
    );
}

#[test]
fn inputs_tab_keyboard_pane_targeting_arrows_and_enter() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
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
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: false,
        },
    );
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
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };
    shell.inputs_tab.selected_device = Some(kb.clone());
    shell.inputs_tab.pad_target_pane = Some(0);

    let mut actions = Vec::new();
    // Right arrow (0x27) steps from P1 (0) to P2 (1).
    assert!(shell.handle_inputs_targeting_key(0x27, &view, &mut actions));
    assert_eq!(shell.inputs_tab.pad_target_pane, Some(1));
    assert!(actions.is_empty());

    // Enter (0x0D) commits assignment to P2 (1) and clears targeting.
    assert!(shell.handle_inputs_targeting_key(0x0D, &view, &mut actions));
    assert!(
        actions.iter().any(
            |a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)
        ),
        "Enter in keyboard pane-targeting mode should assign device to targeted pane"
    );
    assert!(shell.inputs_tab.pad_target_pane.is_none());
    assert!(shell.inputs_tab.selected_device.is_none());
}

#[test]
fn step_target_pane_stays_on_single_visible_pane() {
    let only_p2 = vec![(
        1usize,
        Rect::from_min_size(pos2(20.0, 60.0), vec2(800.0, 450.0)),
    )];
    assert_eq!(
        step_target_pane(1, peerparty_input::pad::RIGHT, &only_p2, 4),
        1
    );
    assert_eq!(
        step_target_pane(0, peerparty_input::pad::LEFT, &only_p2, 4),
        1
    );
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "KB".into(),
    };
    let profiles = vec![InstanceInputs::auto(); 4];
    assert_eq!(next_unassigned_pane(&profiles, &kb, 4, &only_p2), 1);
}

#[test]
fn inputs_tab_controller_nav_skips_player_mini_pills() {
    let _input_guard = input::TEST_LOCK.lock();
    let mut shell = ShellUi::new();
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
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: false,
        },
    );
    let perf = PerfSnapshot::default();
    let mut t = 1.0;
    // Frame 1 & 2: panel-first focus lands on the first device card (Mechanical Keyboard).
    for _ in 0..2 {
        let (_, layer, _) = shell.tick(ShellTickArgs {
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            time: t,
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
        t += 0.05;
    }
    let kb = StageDevice::Keyboard {
        key: 0x1111,
        label: "Mechanical Keyboard".into(),
    };
    let mouse = StageDevice::Mouse {
        key: 0x2222,
        label: "Optical Mouse".into(),
    };
    assert_eq!(
        shell.inputs_tab.focused_device,
        Some(kb),
        "initial panel-first focus should land on first device card"
    );

    // Press D-pad Down once: must step straight to the second device card, never onto P1/P2 pills.
    let down = StudioPad {
        connected: true,
        buttons: peerparty_input::pad::DOWN,
        ..StudioPad::default()
    };
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
        pad: down,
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
    t += 0.05;
    let (_, layer, _) = shell.tick(ShellTickArgs {
        screen_px: (1920, 1080),
        dpi_scale: 1.0,
        overlay_scale: 1.0,
        time: t,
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
    assert_eq!(
        shell.inputs_tab.focused_device,
        Some(mouse),
        "D-pad Down should skip mouse-only P1..PN pills and move directly to the next device card"
    );
}

#[test]
fn layout_pane_chips_adapts_between_horizontal_rows_and_vertical_stack() {
    // Wide pane with 2 chips that fit side-by-side -> 1 horizontal row.
    let rows = layout_pane_chips(&[180.0, 160.0], 520.0, 8.0);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0], vec![(0, 180.0), (1, 160.0)]);

    // Wide pane with 3 chips where first 2 fit on row 1 and 3rd wraps -> 2 rows.
    let rows = layout_pane_chips(&[180.0, 170.0, 190.0], 400.0, 8.0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], vec![(0, 180.0), (1, 170.0)]);
    assert_eq!(rows[1], vec![(2, 190.0)]);

    // Narrow pane (< 320) -> vertical stack (1 chip per row).
    let rows = layout_pane_chips(&[120.0, 120.0], 280.0, 8.0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], vec![(0, 120.0)]);
    assert_eq!(rows[1], vec![(1, 120.0)]);

    // Wide pane but long chip labels that don't fit side-by-side -> vertical stack.
    let rows = layout_pane_chips(&[260.0, 240.0], 420.0, 8.0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], vec![(0, 260.0)]);
    assert_eq!(rows[1], vec![(1, 240.0)]);
}
