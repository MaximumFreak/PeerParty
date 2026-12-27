use super::session_tests::{InputTestGuard, multi_monitor_session};
use super::*;
use peerparty_input::pad;
use peerparty_shell_ui as shell_ui;

/// `ShellUi` blocks only panes on its hosting monitor; panes on other monitors keep playing.
#[test]
fn pane_blocked_by_ui_isolates_shell_per_monitor() {
    let mut host = multi_monitor_session();
    assert!(
        !host.pane_blocked_by_ui(0) && !host.pane_blocked_by_ui(1) && !host.pane_blocked_by_ui(2)
    );

    // ShellUi open on Monitor 0: only Pane 0 is blocked; Monitor 1's panes stay live.
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    assert!(
        host.pane_blocked_by_ui(0),
        "pane 0 is on Monitor 0 with ShellUi"
    );
    assert!(
        !host.pane_blocked_by_ui(1),
        "pane 1 on Monitor 1 stays unblocked"
    );
    assert!(
        !host.pane_blocked_by_ui(2),
        "pane 2 on Monitor 1 stays unblocked"
    );

    // ShellUi retargeted to Monitor 1: Monitor 0's pane stays live; Monitor 1's panes are blocked.
    host.shell.monitor = Some(1);
    assert!(
        !host.pane_blocked_by_ui(0),
        "pane 0 on Monitor 0 stays unblocked"
    );
    assert!(
        host.pane_blocked_by_ui(1),
        "pane 1 is on Monitor 1 with ShellUi"
    );
    assert!(
        host.pane_blocked_by_ui(2),
        "pane 2 is on Monitor 1 with ShellUi"
    );

    // Standalone Layout Studio scopes blocking to `layout_studio.active_monitor` (clamped).
    host.shell.ui.active = false;
    host.shell.monitor = None;
    host.shell.studio.active = true;
    host.shell.studio.active_monitor = 0;
    assert!(
        host.pane_blocked_by_ui(0),
        "pane 0 is on Monitor 0 with LayoutStudio"
    );
    assert!(
        !host.pane_blocked_by_ui(1),
        "pane 1 on Monitor 1 stays unblocked"
    );
    assert!(
        !host.pane_blocked_by_ui(2),
        "pane 2 on Monitor 1 stays unblocked"
    );

    host.shell.studio.active_monitor = 1;
    assert!(
        !host.pane_blocked_by_ui(0),
        "pane 0 on Monitor 0 stays unblocked"
    );
    assert!(
        host.pane_blocked_by_ui(1),
        "pane 1 is on Monitor 1 with LayoutStudio"
    );
    assert!(
        host.pane_blocked_by_ui(2),
        "pane 2 is on Monitor 1 with LayoutStudio"
    );

    // Stale out-of-range `active_monitor` clamps to the last valid monitor (Monitor 1).
    host.shell.studio.active_monitor = 5;
    assert!(!host.pane_blocked_by_ui(0));
    assert!(host.pane_blocked_by_ui(1) && host.pane_blocked_by_ui(2));
}

/// A per-pane Compact Overlay blocks only its own pane, leaving other monitors and
/// sibling split-screen panes on the same monitor unblocked.
#[test]
fn pane_blocked_by_ui_isolates_compact_overlay_per_pane() {
    let mut host = multi_monitor_session();
    host.overlay.panes[1].visible = true;
    assert!(
        !host.pane_blocked_by_ui(0),
        "pane 0 on Monitor 0 stays unblocked"
    );
    assert!(
        host.pane_blocked_by_ui(1),
        "pane 1's own compact overlay blocks pane 1"
    );
    assert!(
        !host.pane_blocked_by_ui(2),
        "pane 2 sharing Monitor 1 stays unblocked"
    );

    // Combining ShellUi on Monitor 0 with Pane 1's compact overlay on Monitor 1 still
    // leaves Pane 2 on Monitor 1 completely unblocked.
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    assert!(host.pane_blocked_by_ui(0));
    assert!(host.pane_blocked_by_ui(1));
    assert!(
        !host.pane_blocked_by_ui(2),
        "pane 2 stays unblocked alongside ShellUi on Monitor 0 and compact overlay on Pane 1"
    );
}

/// `shell_pad(target_mon)` reads only controllers belonging to running panes on `target_mon`,
/// isolating gamepads on other monitors from navigating `ShellUi`.
#[test]
fn shell_pad_isolates_gamepad_input_to_target_monitor() {
    let mut host = multi_monitor_session();
    host.input.pads = PadFrame {
        all: pad::SOUTH | pad::EAST | pad::NORTH | pad::WEST,
        per: vec![pad::SOUTH, pad::EAST, pad::NORTH],
        spare: pad::WEST,
        homes: vec![],
    };
    let p0 = host.shell_pad(0);
    assert!(p0.buttons & pad::SOUTH != 0, "Monitor 0 reads Pane 0's pad");
    assert!(
        p0.buttons & (pad::EAST | pad::NORTH) == 0,
        "Monitor 0 ignores Monitor 1's pads"
    );

    let p1 = host.shell_pad(1);
    assert!(
        p1.buttons & (pad::EAST | pad::NORTH) == (pad::EAST | pad::NORTH),
        "Monitor 1 reads Panes 1 & 2"
    );
    assert!(
        p1.buttons & pad::SOUTH == 0,
        "Monitor 1 ignores Monitor 0's pad"
    );

    // A copy that ended no longer feeds `shell_pad` on its monitor.
    host.instances[2].mark_gone();
    let p1_after = host.shell_pad(1);
    assert!(p1_after.buttons & pad::EAST != 0);
    assert!(
        p1_after.buttons & pad::NORTH == 0,
        "ended pane 2's pad is excluded"
    );
}

/// Moving the last pane off `shell_monitor` while `ShellUi` is open must not soft-lock
/// controller navigation or leak the invoker's controller into the destination monitor.
#[test]
fn moving_last_pane_off_shell_monitor_preserves_navigation_and_blocks_invoker() {
    let mut host = multi_monitor_session();
    host.input.pads = PadFrame {
        all: pad::SOUTH | pad::EAST | pad::NORTH,
        per: vec![pad::SOUTH, pad::EAST, pad::NORTH],
        spare: 0,
        homes: vec![],
    };
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.shell.invoker = Some(0);

    // Move Pane 0 (the only pane on Monitor 0 and the ShellUi invoker) onto Monitor 1.
    let mut slots = host.compositor.as_ref().unwrap().slots().to_vec();
    slots[0].monitor = 1;
    host.compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(slots));

    let p0 = host.shell_pad(0);
    assert!(
        p0.buttons & pad::SOUTH != 0,
        "invoker controller still navigates ShellUi on Monitor 0"
    );
    assert!(
        p0.buttons & (pad::EAST | pad::NORTH) == 0,
        "unrelated Monitor 1 controllers stay isolated"
    );
    assert!(
        host.pane_blocked_by_ui(0),
        "moved invoker pane stays blocked while ShellUi is open"
    );
    assert!(
        !host.pane_blocked_by_ui(1),
        "unrelated pane 1 on Monitor 1 stays unblocked"
    );
    assert!(
        !host.pane_blocked_by_ui(2),
        "unrelated pane 2 on Monitor 1 stays unblocked"
    );

    // Even with no recorded invoker, emptying shell_monitor falls back to all pads so
    // ShellUi never soft-locks, and blocks panes so inputs do not leak while open.
    host.shell.invoker = None;
    let p_fallback = host.shell_pad(0);
    assert_eq!(p_fallback.buttons, pad::SOUTH | pad::EAST | pad::NORTH);
    assert!(host.pane_blocked_by_ui(0) && host.pane_blocked_by_ui(1) && host.pane_blocked_by_ui(2));
}

/// `other_monitor_has_unblocked_pinned_kbm()` only suppresses global low-level capture
/// on Windows (`WH_KEYBOARD_LL`); Unix X11 capture is already scoped per-monitor.
#[test]
fn other_monitor_has_unblocked_pinned_kbm_is_windows_only() {
    let mut host = multi_monitor_session();
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.input.routing.profiles.get_mut()[1].keyboard =
        peerparty_rt::launch_types::KbmDeviceBinding::Pinned(42);
    #[cfg(windows)]
    {
        let _guard = InputTestGuard::lock();
        assert!(
            host.other_monitor_has_unblocked_pinned_kbm(),
            "Windows skips global hook swallow for pinned KBM on Monitor 1"
        );
        // Enabling capture while pinned KBM is active on Monitor 1 arms the local
        // compositor WM_* fallback on Monitor 0 instead of leaving ShellUi deaf.
        host.update_capture();
        let _ = input::take();
        assert_eq!(input::local_fallback_monitor(), Some(0));
        assert!(
            !input::global_esc_down(),
            "local fallback suppresses global Esc polling"
        );
        input::push_local(input::Input::Pos { x: 120, y: 80 });
        input::push_local_button(true, true);
        input::push_local_key(0x1B, true); // Esc passes through
        input::push_local_key(0x5B, true); // VK_LWIN is filtered out
        input::release_local_state();
        let got = input::take();
        assert_eq!(
            got,
            vec![
                input::Input::Pos { x: 120, y: 80 },
                input::Input::Button {
                    left: true,
                    down: true
                },
                input::Input::Key {
                    vk: 0x1B,
                    down: true
                },
                input::Input::Button {
                    left: true,
                    down: false
                },
            ]
        );

        // Closing ShellUi disarms local fallback cleanly.
        host.shell.ui.active = false;
        host.update_capture();
        assert_eq!(input::local_fallback_monitor(), None);
    }
    #[cfg(not(windows))]
    assert!(
        !host.other_monitor_has_unblocked_pinned_kbm(),
        "Unix X11 capture is monitor-scoped and must not suppress Monitor 0 capture"
    );
}

/// `overlay_owns_mask()` sets independent per-monitor bits so simultaneous `ShellUi`
/// on Monitor 0 and a Compact Overlay on Monitor 1 (or standalone `LayoutStudio` on
/// Monitor 1) each hide the native OS cursor on their own monitor without double cursors.
#[test]
fn overlay_owns_mask_tracks_independent_monitors_and_hw_cursor() {
    let mut host = multi_monitor_session();
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.overlay.panes[1].visible = true;

    // Software cursor mode (Linux / fallback): both Monitor 0 (ShellUi) and Monitor 1 (Pane 1) hide native cursor.
    assert_eq!(
        host.overlay
            .overlay_owns_mask(&host.shell, host.compositor.as_ref(), true, false),
        0b11
    );
    // Hardware shell cursor active with visible pointer: Monitor 0 uses OS cursor, Monitor 1 still hides it.
    host.shell.ui.set_hardware_cursor(true, (0, 0));
    assert!(host.shell.ui.pointer_visible());
    assert_eq!(
        host.overlay
            .overlay_owns_mask(&host.shell, host.compositor.as_ref(), true, true),
        0b10
    );
    // Unfocused or under Game Bar: native cursor is never hidden.
    assert_eq!(
        host.overlay
            .overlay_owns_mask(&host.shell, host.compositor.as_ref(), false, false),
        0
    );
    host.overlay.under_gamebar = true;
    assert_eq!(
        host.overlay
            .overlay_owns_mask(&host.shell, host.compositor.as_ref(), true, false),
        0
    );
    host.overlay.under_gamebar = false;

    // Standalone Layout Studio on Monitor 1 hides native cursor on Monitor 1 only.
    host.shell.ui.active = false;
    host.shell.monitor = None;
    host.overlay.panes[1].visible = false;
    host.shell.studio.active = true;
    host.shell.studio.active_monitor = 1;
    assert_eq!(
        host.overlay
            .overlay_owns_mask(&host.shell, host.compositor.as_ref(), true, false),
        0b10
    );
}

/// Moving a pane with an open Compact Overlay across monitors clears the old monitor's
/// overlay owner and dirties the moved pane so it redraws on its new monitor.
#[test]
fn reconcile_pane_overlay_monitors_clears_stale_owner_on_cross_monitor_move() {
    let _guard = InputTestGuard::lock();
    use peerparty_protocol::session::NormRect;
    let mut host = multi_monitor_session();
    host.overlay.panes[1].visible = true;
    host.overlay.panes[1].render.dirty = false;
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(1)));

    // Still on Monitor 1: ownership stays intact.
    host.reconcile_pane_overlay_monitors();
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        Some(OverlayOwner::Pane(1))
    );
    assert!(!host.overlay.panes[1].render.dirty);

    // Move Pane 1 to Monitor 0 via layout update: Monitor 1 owner is cleared and Pane 1 marked dirty.
    let mut s0 = PaneSlot::new(NormRect {
        x: 0,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(NormRect {
        x: 5_000,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s1.monitor = 0;
    let mut s2 = PaneSlot::new(NormRect::FULL);
    s2.monitor = 1;
    host.compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(vec![s0, s1, s2]));

    host.reconcile_pane_overlay_monitors();
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        None
    );
    assert!(
        host.overlay.panes[1].render.dirty,
        "moved pane should redraw its Compact Overlay on Monitor 0"
    );
}

/// `reconcile_pane_overlay_monitors()` hides any Compact Overlay that lands on the
/// active `shell_monitor` without clobbering `ShellUi`'s overlay ownership.
#[test]
fn reconcile_pane_overlay_monitors_hides_overlay_landing_on_shell_monitor() {
    let _guard = InputTestGuard::lock();
    use peerparty_protocol::session::NormRect;
    let mut host = multi_monitor_session();
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.set_monitor_overlay_owner(0, Some(OverlayOwner::Shell));
    host.overlay.panes[1].visible = true;
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(1)));

    // Move Pane 1 onto Monitor 0 (where `ShellUi` is open).
    let mut s0 = PaneSlot::new(NormRect {
        x: 0,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(NormRect {
        x: 5_000,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s1.monitor = 0;
    let mut s2 = PaneSlot::new(NormRect::FULL);
    s2.monitor = 1;
    host.compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(vec![s0, s1, s2]));

    host.reconcile_pane_overlay_monitors();
    assert!(
        !host.overlay.panes[1].visible,
        "Compact Overlay landing on shell_monitor must be hidden"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.first().copied().flatten(),
        Some(OverlayOwner::Shell),
        "ShellUi owner on Monitor 0 must stay intact"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        None,
        "stale Monitor 1 owner must be cleared"
    );
}

/// When two visible Compact Overlays merge onto Monitor 0 (e.g. after a layout change
/// or monitor disconnect), `reconcile_pane_overlay_monitors()` keeps at most one per
/// monitor—preferring `self.focus`, or falling back to the lowest pane index.
#[test]
fn reconcile_pane_overlay_monitors_deduplicates_merged_overlays_preferring_focus() {
    let _guard = InputTestGuard::lock();
    use peerparty_protocol::session::NormRect;
    let mut host = multi_monitor_session();
    host.overlay.panes[0].visible = true;
    host.overlay.panes[0].render.dirty = false;
    host.set_monitor_overlay_owner(0, Some(OverlayOwner::Pane(0)));
    host.overlay.panes[1].visible = true;
    host.overlay.panes[1].render.dirty = false;
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(1)));
    host.focus.set(1);

    // Merge Panes 0 and 1 onto Monitor 0: focused Pane 1 wins, Pane 0 is hidden.
    let mut s0 = PaneSlot::new(NormRect {
        x: 0,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(NormRect {
        x: 5_000,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s1.monitor = 0;
    let mut s2 = PaneSlot::new(NormRect::FULL);
    s2.monitor = 1;
    host.compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(vec![s0, s1, s2]));

    host.reconcile_pane_overlay_monitors();
    assert!(
        !host.overlay.panes[0].visible,
        "non-focused colliding Compact Overlay must be hidden"
    );
    assert!(
        host.overlay.panes[1].visible,
        "focused Compact Overlay must remain visible"
    );
    assert!(
        host.overlay.panes[1].render.dirty,
        "kept Compact Overlay must redraw on Monitor 0"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        None,
        "stale Monitor 1 owner must be cleared"
    );

    // When `self.focus` is not one of the colliding overlays, keep the lowest pane index.
    let mut host2 = multi_monitor_session();
    host2.overlay.panes[0].visible = true;
    host2.set_monitor_overlay_owner(0, Some(OverlayOwner::Pane(0)));
    host2.overlay.panes[2].visible = true;
    host2.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(2)));
    host2.focus.set(1);

    let mut a0 = PaneSlot::new(NormRect {
        x: 0,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    a0.monitor = 0;
    let mut a1 = PaneSlot::new(NormRect::FULL);
    a1.monitor = 1;
    let mut a2 = PaneSlot::new(NormRect {
        x: 5_000,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    a2.monitor = 0;
    host2
        .compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(vec![a0, a1, a2]));

    host2.reconcile_pane_overlay_monitors();
    assert!(
        host2.overlay.panes[0].visible,
        "lowest pane index wins when focus is not among colliding overlays"
    );
    assert!(
        !host2.overlay.panes[2].visible,
        "higher pane index colliding overlay must be hidden"
    );
}

/// Global Linux `Xft.dpi` from a docked 4K TV (200%) must clamp on a 1280×800 Steam Deck
/// screen so `ShellUi` retains >= 640 logical pixels of vertical room, while preserving
/// full 2.0x on the 4K TV, handheld couch zoom, and explicit `PEERPARTY_UI_SCALE`.
#[test]
fn unix_shell_dpi_scale_clamps_global_dpi_on_small_docked_display() {
    let tv_4k = MonitorBounds {
        x: 1280,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };
    let deck_docked = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 192,
    };
    let deck_handheld = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let tv_1080_bogus_dpi = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 288,
    };

    assert!((SessionHost::unix_shell_dpi_scale_ex(tv_4k, false, false, None) - 2.0).abs() < 1e-4);
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(deck_docked, false, false, None) - 1.25).abs() < 1e-4
    );
    // Couch / SteamOS Game Mode matches `couch_target_ppp` 1:1 and ignores inflated EDID DPI.
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(deck_handheld, false, true, None) - 1.0).abs() < 1e-4
    );
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(deck_docked, false, true, None) - 1.0).abs() < 1e-4
    );
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(tv_1080_bogus_dpi, false, true, None) - 1.2).abs()
            < 1e-4
    );
    assert!((SessionHost::unix_shell_dpi_scale_ex(tv_4k, false, true, None) - 2.0).abs() < 1e-4);
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(deck_docked, false, false, Some("1.5")) - 1.5).abs()
            < 1e-4
    );

    // Verified per-output fractional DPI (Wayland wp_fractional_scale_v1 / zxdg_output_v1 /
    // KDE QT_SCREEN_SCALE_FACTORS) bypasses the global height clamp so mixed-DPI pairs
    // (e.g. a 1080p laptop at 175% beside a 4K TV at 200% or Deck at 100%) match 1:1.
    let laptop_1080_175 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 168,
    };
    let qhd_125 = MonitorBounds {
        x: 1920,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 120,
    };
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(laptop_1080_175, true, false, None) - 1.75).abs()
            < 1e-4
    );
    assert!((SessionHost::unix_shell_dpi_scale_ex(qhd_125, true, false, None) - 1.25).abs() < 1e-4);
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(deck_handheld, true, false, None) - 1.0).abs() < 1e-4
    );
}

#[test]
fn steamos_couch_shell_launch_and_controller_chord_parity() {
    let mut prefs = Prefs::default();
    assert_eq!(
        effective_chord(&prefs, false),
        0,
        "desktop default keeps chord off"
    );
    assert_eq!(
        effective_chord(&prefs, true),
        COUCH_DEFAULT_CHORD,
        "couch mode enables View+Menu chord"
    );
    assert_eq!(COUCH_DEFAULT_CHORD, pad::BACK | pad::START);

    prefs.hotkeys.chord = pad::LB | pad::RB;
    assert_eq!(
        effective_chord(&prefs, true),
        pad::LB | pad::RB,
        "explicit user chord overrides couch default"
    );
    assert_eq!(effective_chord(&prefs, false), pad::LB | pad::RB);

    // Unix/SteamOS split-screen sessions open the launching ShellUi automatically.
    assert!(should_open_launching_shell(false, true, true, true));
    assert!(!should_open_launching_shell(false, true, false, true));
    assert!(!should_open_launching_shell(false, true, true, false));
    assert!(!should_open_launching_shell(false, false, true, true));
    assert!(should_open_launching_shell(true, false, false, false));

    // Controller triggers in 2+ player single-monitor split screen open full ShellUi in couch mode,
    // while desktop multi-pane controller triggers continue opening per-pane Compact Overlay.
    assert!(should_open_full_shell_on_trigger(false, 0, 2, false, true));
    assert!(should_open_full_shell_on_trigger(false, 0, 4, false, true));
    assert!(!should_open_full_shell_on_trigger(
        false, 0, 2, false, false
    ));
    assert!(should_open_full_shell_on_trigger(false, 0, 2, true, false));
    assert!(should_open_full_shell_on_trigger(false, 0, 1, false, false));
    assert!(should_open_full_shell_on_trigger(false, 1, 1, false, true));
    assert!(!should_open_full_shell_on_trigger(
        false, 1, 1, false, false
    ));
    assert!(!should_open_full_shell_on_trigger(true, 0, 2, false, true));

    // Couch triggers on a secondary monitor must open ShellUi on that monitor (not Monitor 0).
    assert_eq!(
        should_open_full_shell_on_trigger(false, 1, 1, false, true).then_some(1),
        Some(1)
    );
    assert_eq!(
        should_open_full_shell_on_trigger(false, 0, 1, false, true).then_some(0),
        Some(0)
    );
    assert_eq!(
        should_open_full_shell_on_trigger(false, 1, 1, false, false).then_some(1),
        None
    );
    assert_eq!(
        should_open_full_shell_on_trigger(true, 1, 1, false, true).then_some(1),
        None
    );
}

/// When monitor reconciliation drops/recreates a secondary output after a bounds shift,
/// `reset_recreated_monitor_overlays()` clears that monitor's overlay owner and
/// `shell_last_gpu_mon` and dirties active panes so the new GPU gets a fresh font atlas.
#[test]
fn reset_recreated_monitor_overlays_clears_stale_owner_and_dirties_overlays() {
    let mut host = multi_monitor_session();
    host.set_monitor_overlay_owner(0, Some(OverlayOwner::Shell));
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(1)));
    host.shell.last_gpu_mon = Some(1);
    host.overlay.panes[1].visible = true;
    host.overlay.panes[1].render.dirty = false;

    // Shift Monitor 1's origin (e.g., Monitor 0 resolution changed from 1920 to 2560).
    let shifted = vec![
        MonitorBounds {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            dpi: 96,
        },
        MonitorBounds {
            x: 2560,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        },
    ];
    assert!(
        host.compositor
            .as_mut()
            .unwrap()
            .reconcile_monitors(shifted)
    );
    let recreated = host.compositor.as_mut().unwrap().take_recreated_outputs();
    assert!(
        recreated.contains(&1),
        "shifted secondary monitor should be marked recreated: {recreated:?}"
    );
    assert!(
        !recreated.contains(&0),
        "Monitor 0 repositions in place without recreating: {recreated:?}"
    );

    host.shell.monitor = Some(1);
    host.shell.studio.active = true;
    host.shell.studio.active_monitor = 1;
    host.shell.studio.dirty = false;

    host.reset_recreated_monitor_overlays(&recreated, 2);
    assert_eq!(host.shell.monitor_overlay_owner[1], None);
    assert_eq!(host.shell.last_gpu_mon, None);
    assert!(
        host.shell.studio.dirty,
        "standalone LayoutStudio on recreated monitor must redraw"
    );
    assert!(
        host.overlay.panes[1].render.dirty,
        "open Compact Overlay on recreated monitor must re-upload snapshot"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner[0],
        Some(OverlayOwner::Shell),
        "unrecreated Monitor 0 owner stays intact"
    );
}

/// Calling `open_shell_on()` for `ShellTab::Layout` while `ShellUi` is already open
/// retargets `shell_ui.studio.active_monitor` (and syncs the selected pane) when the
/// target monitor differs, while preserving toggle-close on the same monitor.
#[test]
fn open_shell_on_retargets_layout_monitor_when_already_open() {
    let _guard = InputTestGuard::lock();
    let mut host = multi_monitor_session();
    let slots = host.compositor.as_ref().unwrap().slots().to_vec();
    host.shell.monitor = Some(0);
    host.shell.ui.open(
        shell_ui::ShellTab::Players,
        shell_ui::ShellOpenArgs {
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
    host.shell.ui.studio.active_monitor = 0;
    host.shell.ui.studio.selected = 0;

    // Switching from Players -> Layout targeting Monitor 1 retargets studio to Monitor 1.
    host.open_shell_on(
        1,
        Some(1),
        shell_ui::ShellTab::Layout,
        "Ctrl+Alt+E",
        true,
        false,
    );
    assert!(host.shell.ui.active);
    assert_eq!(host.shell.ui.tab, shell_ui::ShellTab::Layout);
    assert_eq!(host.shell.ui.studio.active_monitor, 1);
    assert_eq!(
        host.shell.ui.studio.selected, 1,
        "selected pane synced to Monitor 1"
    );

    // Re-invoking Layout with allow_toggle=true targeting Monitor 0 retargets instead of closing.
    host.open_shell_on(
        0,
        Some(0),
        shell_ui::ShellTab::Layout,
        "Ctrl+Alt+E",
        true,
        false,
    );
    assert!(
        host.shell.ui.active,
        "different target monitor retargets instead of closing"
    );
    assert_eq!(host.shell.ui.studio.active_monitor, 0);
    assert_eq!(
        host.shell.ui.studio.selected, 0,
        "selected pane synced to Monitor 0"
    );

    // Out-of-range monitor index clamps to mon_count - 1 (Monitor 1) and retargets when !allow_toggle.
    host.open_shell_on(9, None, shell_ui::ShellTab::Layout, "Guide", false, true);
    assert!(host.shell.ui.active);
    assert_eq!(host.shell.ui.studio.active_monitor, 1);
    assert_eq!(host.shell.ui.studio.selected, 1);

    // Same monitor with allow_toggle=false keeps the shell open.
    host.open_shell_on(1, None, shell_ui::ShellTab::Layout, "Guide", false, true);
    assert!(
        host.shell.ui.active,
        "Guide never closes shell on same monitor"
    );

    // Same monitor with allow_toggle=true preserves toggle-close behavior.
    host.open_shell_on(
        1,
        Some(1),
        shell_ui::ShellTab::Layout,
        "Ctrl+Alt+E",
        true,
        false,
    );
    assert!(
        !host.shell.ui.active,
        "same monitor with allow_toggle=true closes shell"
    );
}

/// Unplugging a middle monitor (M1) in a 3-monitor setup (`[M0, M1, M2]`) must remap
/// `shell_monitor`, `active_monitor`, `shell_last_gpu_mon`, and `monitor_overlay_owner`
/// for surviving M2 (`2 -> 1`), while closing `ShellUi` when it was hosted on vanished M1.
#[test]
fn apply_monitor_remap_tracks_surviving_monitor_and_closes_vanished_shell() {
    let mut host = multi_monitor_session();
    let slots = host.compositor.as_ref().unwrap().slots().to_vec();
    let remap = [Some(0), None, Some(1)]; // M0 -> 0, M1 vanished, M2 -> 1

    // Case 1: ShellUi open on surviving M2 (index 2) with Layout targeting M2.
    host.shell.monitor = Some(2);
    host.shell.last_gpu_mon = Some(2);
    host.set_monitor_overlay_owner(2, Some(OverlayOwner::Shell));
    host.shell.ui.open(
        shell_ui::ShellTab::Layout,
        shell_ui::ShellOpenArgs {
            slots: slots.clone(),
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 2,
            show_pointer: true,
        },
    );
    host.shell.ui.studio.active_monitor = 2;

    let (shell_gone, _) = host.apply_monitor_remap(Some(&remap), 2);
    assert!(!shell_gone, "surviving M2 must NOT falsely close ShellUi");
    assert_eq!(host.shell.monitor, Some(1), "shell_monitor remaps 2 -> 1");
    assert_eq!(
        host.shell.last_gpu_mon,
        Some(1),
        "shell_last_gpu_mon remaps 2 -> 1"
    );
    assert_eq!(
        host.shell.ui.studio.active_monitor, 1,
        "Layout active_monitor remaps 2 -> 1"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        Some(OverlayOwner::Shell)
    );

    // Case 2: ShellUi open on vanished M1 (index 1) must report gone instead of hijacking M2.
    host.shell.monitor = Some(1);
    host.shell.last_gpu_mon = Some(1);
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Shell));
    let (shell_gone, _) = host.apply_monitor_remap(Some(&remap), 2);
    assert!(
        shell_gone,
        "vanished M1 must close ShellUi instead of hijacking shifted M2"
    );
    assert_eq!(host.shell.last_gpu_mon, None);
}

/// Opening the Unified Shell or Layout Studio targeting the headless virtual Companion
/// Screen (`cm`) must always host `ShellUi` on Monitor 0 (never `cm`), and calling
/// `show()` for a pane on `cm` must redirect to Monitor 0's `ShellUi` instead of
/// opening an invisible off-screen compact overlay.
#[test]
fn companion_monitor_redirects_shell_and_compact_overlay_to_monitor_0() {
    let mut host = multi_monitor_session();
    let cm = {
        let c = host.compositor.as_mut().unwrap();
        let cm = c.attach_companion_monitor(
            MonitorBounds {
                x: 16_384,
                y: 0,
                width: 1920,
                height: 1080,
                dpi: 96,
            },
            60,
        );
        let mut slots = c.slots().to_vec();
        peerparty_layout::move_pane_to_monitor(&mut slots, 1, cm, c.monitors().len());
        c.set_layout(peerparty_protocol::session::LayoutPreset::Slots(slots));
        cm
    };
    assert_eq!(host.compositor.as_ref().unwrap().pane_monitor(1), cm);

    // 1. Opening Players tab targeting `cm` redirects ShellUi host and studio to Monitor 0.
    let c = host.compositor.as_ref().unwrap();
    assert_eq!(
        session_shell::resolve_shell_open_monitors(c, cm, shell_ui::ShellTab::Players),
        (0, 0)
    );

    // 2. Opening Layout Studio targeting `cm` hosts ShellUi on Monitor 0 while previewing `cm`.
    assert_eq!(
        session_shell::resolve_shell_open_monitors(c, cm, shell_ui::ShellTab::Layout),
        (0, cm)
    );

    // Physical monitor 1 continues hosting ShellUi directly on Monitor 1.
    assert_eq!(
        session_shell::resolve_shell_open_monitors(c, 1, shell_ui::ShellTab::Players),
        (1, 1)
    );

    // 3. `show()` for a pane on `cm` never opens an invisible off-screen compact overlay.
    host.show(1, Page::Players, false, "Shift+Tab");
    assert!(!host.overlay.panes[1].visible);

    // 4. Any compact overlay whose pane is on `cm` is flagged as conflicting by reconciliation.
    host.overlay.panes[1].visible = true;
    let to_hide =
        host.overlay
            .conflicting_pane_overlays(1, host.compositor.as_ref().unwrap(), None, None);
    assert!(to_hide.contains(&1));
}

/// Stopping Companion Screen via `ShellAction::ToggleCompanion(false)` while `ShellUi` on
/// Monitor 0 is previewing the Companion Screen (`cm = 2`) on a 2-physical-monitor setup
/// must reset `studio.active_monitor` back to the host monitor (`0`) rather than clamping
/// to Monitor `1` while `stage_monitor` reverted to `None`.
#[test]
fn toggle_companion_off_resets_active_monitor_to_shell_host_on_multi_monitor() {
    let mut host = multi_monitor_session();
    host.shell.monitor = Some(0);
    let init_slots = host.compositor.as_ref().unwrap().slots().to_vec();
    host.shell.ui.open(
        shell_ui::ShellTab::Layout,
        shell_ui::ShellOpenArgs {
            slots: init_slots,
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

    session_companion::apply_shell_action(&mut host, shell_ui::ShellAction::ToggleCompanion(true));
    let cm = host
        .compositor
        .as_ref()
        .unwrap()
        .companion_monitor()
        .expect("companion monitor attached");
    assert_eq!(cm, 2);

    // Preview the virtual Companion monitor (`cm = 2`) on Monitor 0.
    let mon_count = host.compositor.as_ref().unwrap().monitors().len();
    host.shell
        .retarget_layout_monitor(cm, mon_count, host.compositor.as_mut(), &host.instances);
    assert_eq!(host.shell.ui.studio.active_monitor, cm);

    // Stopping Companion must return `active_monitor` to Monitor 0 (matching cleared stage preview),
    // NOT clamp `2 -> 1` (which would overlay M2's slots onto M1's live stage).
    session_companion::apply_shell_action(&mut host, shell_ui::ShellAction::ToggleCompanion(false));
    assert_eq!(host.compositor.as_ref().unwrap().companion_monitor(), None);
    assert_eq!(host.shell.ui.studio.active_monitor, 0);
}
