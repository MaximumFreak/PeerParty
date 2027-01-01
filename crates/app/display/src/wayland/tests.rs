use super::*;

#[test]
fn fractional_scale_extent_and_coordinate_transforms() {
    // 4K TV at 175% (210/120): logical 2194x1234 -> physical 3840x2160.
    assert_eq!(
        physical_extent_for_fractional_scale(2194, 1234, 210),
        (3840, 2160)
    );
    // 1440p monitor at 125% (150/120): logical 2048x1152 -> physical 2560x1440.
    assert_eq!(
        physical_extent_for_fractional_scale(2048, 1152, 150),
        (2560, 1440)
    );
    // 1080p at 150% (180/120): logical 1280x720 -> physical 1920x1080.
    assert_eq!(
        physical_extent_for_fractional_scale(1280, 720, 180),
        (1920, 1080)
    );
    // Steam Deck 1280x800 at 100% (120/120).
    assert_eq!(
        physical_extent_for_fractional_scale(1280, 800, 120),
        (1280, 800)
    );

    // Fullscreen physical snapping eliminates off-by-1 fractional rounding (1280x801 -> 1280x800).
    // 150% (180/120): logical 853x534 -> raw 1280x801 -> snapped to exact 1280x800.
    assert_eq!(
        physical_extent_for_fractional_scale(853, 534, 180),
        (1280, 801)
    );
    assert_eq!(
        fullscreen_physical_extent(853, 534, 180, Some((1280, 800)), Some((853, 534))),
        ((1280, 800), true)
    );
    // 135% (162/120): logical 948x593 -> raw 1280x801 -> snapped to exact 1280x800.
    assert_eq!(
        physical_extent_for_fractional_scale(948, 593, 162),
        (1280, 801)
    );
    assert_eq!(
        fullscreen_physical_extent(948, 593, 162, Some((1280, 800)), None),
        ((1280, 800), true)
    );
    // Exact match is not flagged as snapped.
    assert_eq!(
        fullscreen_physical_extent(2194, 1234, 210, Some((3840, 2160)), Some((2194, 1234))),
        ((3840, 2160), false)
    );
    // Non-fullscreen / distant size does not snap to output mode.
    assert_eq!(
        fullscreen_physical_extent(640, 400, 120, Some((1280, 800)), Some((1280, 800))),
        ((640, 400), false)
    );

    // Handheld wp_viewporter swapchain cap: 4K -> 1080p on SteamOS, untouched on desktop or <=1080p.
    assert_eq!(
        handheld_swapchain_extent((3840, 2160), true, true),
        ((1920, 1080), true)
    );
    assert_eq!(
        handheld_swapchain_extent((2560, 1440), true, true),
        ((1920, 1080), true)
    );
    assert_eq!(
        handheld_swapchain_extent((1920, 1080), true, true),
        ((1920, 1080), false)
    );
    assert_eq!(
        handheld_swapchain_extent((1280, 800), true, true),
        ((1280, 800), false)
    );
    assert_eq!(
        handheld_swapchain_extent((3840, 2160), false, true),
        ((3840, 2160), false)
    );
    assert_eq!(
        handheld_swapchain_extent((3840, 2160), true, false),
        ((3840, 2160), false)
    );
    assert_eq!(swapchain_scale_120((1920, 1080), (1920, 1080), 240), 120);
    assert_eq!(swapchain_scale_120((1280, 800), (948, 593), 162), 162);

    // Multi-monitor Wayland focus bitmask & effective focus decisions.
    let mut mask = 0u64;
    mask = wayland_focus_mask_update(mask, 0, true);
    mask = wayland_focus_mask_update(mask, 1, true);
    assert_eq!(mask, 0b11);
    // Monitor 0 Leave while Monitor 1 still holds focus keeps mask non-zero.
    mask = wayland_focus_mask_update(mask, 0, false);
    assert_eq!(mask, 0b10);
    assert!(wayland_effective_focus(mask, false, false));
    // Monitor 1 Leave drops mask to 0: stays focused only if XWayland session or couch mode.
    mask = wayland_focus_mask_update(mask, 1, false);
    assert_eq!(mask, 0);
    assert!(!wayland_effective_focus(0, false, false));
    assert!(wayland_effective_focus(0, true, false));
    assert!(wayland_effective_focus(0, false, true));

    // Pointer logical <-> physical roundtrip at 150% (180/120).
    assert_eq!(logical_to_physical_pos(100.0, 200.0, 180), (150, 300));
    let (lx, ly) = physical_to_logical_pos(150, 300, 180);
    assert!((lx - 100.0).abs() < 1e-6 && (ly - 200.0).abs() < 1e-6);

    // Mouse buttons and scroll wheel polarity (Wayland + = down -> Win32 -120).
    assert_eq!(
        wayland_button_to_mouse(BTN_LEFT),
        Some((MOUSE_LEFT, Some(true)))
    );
    assert_eq!(
        wayland_button_to_mouse(BTN_RIGHT),
        Some((MOUSE_RIGHT, Some(false)))
    );
    assert_eq!(
        wayland_button_to_mouse(BTN_MIDDLE),
        Some((MOUSE_MIDDLE, None))
    );
    assert_eq!(wayland_button_to_mouse(BTN_SIDE), Some((MOUSE_X1, None)));
    assert_eq!(wayland_button_to_mouse(BTN_EXTRA), Some((MOUSE_X2, None)));
    assert_eq!(wayland_button_to_mouse(0x999), None);

    let (steps_up, delta_up) = wayland_axis_to_wheel(-15.0);
    assert!((steps_up - 1.0).abs() < 1e-4 && delta_up == 120);
    let (steps_dn, delta_dn) = wayland_axis_to_wheel(15.0);
    assert!((steps_dn + 1.0).abs() < 1e-4 && delta_dn == -120);
}

#[test]
fn target_output_selection_prefers_connector_name_then_origin_then_size() {
    let outputs = vec![
        ("eDP-1".into(), 0, 0, 1280, 800),
        ("HDMI-A-1".into(), 1280, 0, 3840, 2160),
    ];
    let tv = MonitorBounds {
        x: 1280,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };
    let deck = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    assert_eq!(
        select_target_output_index(&outputs, Some("HDMI-A-1"), deck, 0),
        Some(1)
    );
    assert_eq!(
        select_target_output_index(&outputs, Some("edp-1"), tv, 1),
        Some(0)
    );
    assert_eq!(select_target_output_index(&outputs, None, tv, 0), Some(1));
    assert_eq!(select_target_output_index(&outputs, None, deck, 1), Some(0));
    assert_eq!(
        select_target_output_index(&[], Some("HDMI-A-1"), tv, 0),
        None
    );
    assert_eq!(wayland_sync_bucket(0), 0);
    assert_eq!(wayland_sync_bucket(1), 1);
    assert_eq!(wayland_sync_bucket(2), 1);
    assert_eq!(wayland_sync_bucket(3), 1);
}

#[cfg(unix)]
#[test]
fn sync_wayland_scale_updates_dpi_and_flags_resize_only_on_change() {
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};

    use peerparty_base::sync::Mutex;

    use crate::x11::{OverlayStageState, Shared, ToastState, lock};

    let shared = Shared {
        want_rev: AtomicU64::new(0),
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        overlay_stage_rev: AtomicU64::new(0),
        overlay_stage: Mutex::new(OverlayStageState::default()),
        toast_state_rev: AtomicU64::new(0),
        toast_state: Mutex::new(ToastState::default()),
        supports_gpu_egui: AtomicBool::new(false),
        host_dmabuf_caps: Mutex::new(None),
        bounds: Mutex::new(MonitorBounds {
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
            dpi: 144,
        }),
        origin_x: AtomicI32::new(0),
        origin_y: AtomicI32::new(0),
        pending_bounds: Mutex::new(None),
        pending_warp: Mutex::new(None),
        xid: AtomicU64::new(0),
        live_scale_120: AtomicU32::new(180),
        click: Mutex::new(None),
        session_any_visible: AtomicBool::new(false),
        hide_cursor: AtomicBool::new(false),
        idle_hide_cursor: AtomicBool::new(false),
        sync_interval: AtomicU8::new(1),
        upscale: AtomicBool::new(true),
        refresh_hz: AtomicU32::new(60),
        resized: AtomicBool::new(false),
        close: AtomicBool::new(false),
        quit: AtomicBool::new(false),
        wake: None,
    };

    // Unchanged scale/DPI does not spuriously flag resized.
    assert!(!super::dispatch::sync_wayland_scale(&shared, 180));
    assert!(!shared.resized.load(Ordering::Acquire));

    // Constant-swapchain scale change (e.g. 150% -> 200% on 4K) updates live_scale_120,
    // bounds.dpi, and resized.
    assert!(super::dispatch::sync_wayland_scale(&shared, 240));
    assert_eq!(shared.live_scale_120.load(Ordering::Acquire), 240);
    assert_eq!(lock(&shared.bounds).dpi, 192);
    assert!(shared.resized.load(Ordering::Acquire));
}

#[cfg(unix)]
#[test]
fn remove_output_global_clears_target_output_and_stale_dimensions() {
    use crate::wayland_outputs::WaylandOutputInfo;

    let mut outputs = vec![
        WaylandOutputInfo {
            phys_w: 1280,
            phys_h: 800,
            log_w: 1280,
            log_h: 800,
            ..Default::default()
        },
        WaylandOutputInfo {
            phys_w: 3840,
            phys_h: 2160,
            log_w: 1920,
            log_h: 1080,
            ..Default::default()
        },
    ];
    let mut names = vec![Some(10), Some(20)];
    let mut target = Some(1);
    let mut size_changed = false;

    // Unknown global name is a no-op.
    assert!(!dispatch::remove_output_global_entry(
        &mut outputs,
        &mut names,
        &mut target,
        &mut size_changed,
        99,
    ));
    assert_eq!(target, Some(1));
    assert!(!size_changed);

    // Removing the non-target output clears its geometry without disturbing target_output_idx.
    assert!(dispatch::remove_output_global_entry(
        &mut outputs,
        &mut names,
        &mut target,
        &mut size_changed,
        10,
    ));
    assert_eq!(names[0], None);
    assert_eq!((outputs[0].phys_w, outputs[0].phys_h), (0, 0));
    assert_eq!(target, Some(1));
    assert!(!size_changed);

    // Removing the target output clears target_output_idx and flags size_changed.
    assert!(dispatch::remove_output_global_entry(
        &mut outputs,
        &mut names,
        &mut target,
        &mut size_changed,
        20,
    ));
    assert_eq!(names[1], None);
    assert_eq!((outputs[1].phys_w, outputs[1].phys_h), (0, 0));
    assert_eq!(target, None);
    assert!(size_changed);
}

#[cfg(unix)]
#[test]
fn select_live_target_output_skips_tombstoned_entries_and_preserves_original_index() {
    use crate::wayland_outputs::WaylandOutputInfo;

    let mut outputs = vec![
        WaylandOutputInfo {
            name: "DP-1".into(),
            phys_w: 1920,
            phys_h: 1080,
            log_w: 1920,
            log_h: 1080,
            log_x: 0,
            log_y: 0,
            ..Default::default()
        },
        WaylandOutputInfo {
            name: "HDMI-A-1".into(),
            phys_w: 2560,
            phys_h: 1440,
            log_w: 2560,
            log_h: 1440,
            log_x: 1920,
            log_y: 0,
            ..Default::default()
        },
    ];
    let mut names = vec![Some(10), Some(20)];
    let mut target = Some(0);
    let mut size_changed = false;

    // Tombstone slot 0 ("DP-1" at origin 0,0).
    assert!(dispatch::remove_output_global_entry(
        &mut outputs,
        &mut names,
        &mut target,
        &mut size_changed,
        10,
    ));
    assert!(outputs[0].name.is_empty());

    let bounds_origin_zero = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    // Even with target_name="DP-1" and origin (0, 0), tombstoned slot 0 must be skipped
    // and the surviving live output at original index 1 selected.
    assert_eq!(
        dispatch::select_live_target_output_index(
            &outputs,
            &names,
            Some("DP-1"),
            bounds_origin_zero,
            0,
        ),
        Some(1)
    );

    // Once all outputs are tombstoned, no target output index is returned.
    assert!(dispatch::remove_output_global_entry(
        &mut outputs,
        &mut names,
        &mut target,
        &mut size_changed,
        20,
    ));
    assert_eq!(
        dispatch::select_live_target_output_index(
            &outputs,
            &names,
            Some("HDMI-A-1"),
            bounds_origin_zero,
            0,
        ),
        None
    );
}

#[cfg(unix)]
#[test]
fn cursor_visibility_action_requires_cursor_shape_dev_and_pointer() {
    // No change needed.
    assert_eq!(
        dispatch::cursor_visibility_action(false, false, true, true),
        (false, None)
    );
    assert_eq!(
        dispatch::cursor_visibility_action(true, true, true, true),
        (true, None)
    );
    // Without pointer/serial, state stays untouched.
    assert_eq!(
        dispatch::cursor_visibility_action(true, false, false, true),
        (false, None)
    );
    assert_eq!(
        dispatch::cursor_visibility_action(false, true, false, true),
        (true, None)
    );
    // Without cursor_shape_dev, never hide and never clear hidden state prematurely.
    assert_eq!(
        dispatch::cursor_visibility_action(true, false, true, false),
        (false, None)
    );
    assert_eq!(
        dispatch::cursor_visibility_action(false, true, true, false),
        (true, None)
    );
    // With cursor_shape_dev and pointer/serial, transitions apply and update state.
    assert_eq!(
        dispatch::cursor_visibility_action(true, false, true, true),
        (true, Some(true))
    );
    assert_eq!(
        dispatch::cursor_visibility_action(false, true, true, true),
        (false, Some(false))
    );
}

#[cfg(unix)]
#[test]
fn needs_idle_elapsed_only_when_not_force_hidden_and_idle_hide_enabled() {
    assert!(!dispatch::needs_idle_elapsed(false, false));
    assert!(!dispatch::needs_idle_elapsed(true, false));
    assert!(!dispatch::needs_idle_elapsed(true, true));
    assert!(dispatch::needs_idle_elapsed(false, true));
}
