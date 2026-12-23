use super::{
    Api, FAILED, HIGHER_LAYER_IDLE_MS, HIGHER_LAYER_REFRESH_MS, HOOKED, HigherLayerTracker,
    INSTALLING, MAX_HIGHER_LAYER_HWNDS, NOT_TRIED, RESHADE_CHECK_INTERVAL_MS, TryInstallGuard,
    VideoState, api_defers_to_entry, higher_layer_presents, note_higher_layer_present,
    obs_vulkan_env_active, should_eager_install, should_probe_reshade, should_spawn_install_thread,
    window_destroyed,
};

#[test]
fn video_state_deduplicates_viewport_updates() {
    let state = VideoState::new();
    assert!(state.record_viewport(1280, 720, 0x100, "d3d11"));
    assert!(!state.record_viewport(1280, 720, 0x100, "d3d11"));
    assert!(state.record_viewport(1920, 1080, 0x100, "d3d11"));
    assert!(!state.record_viewport(1920, 1080, 0x100, "d3d11"));
    assert!(state.record_viewport(1920, 1080, 0x200, "d3d11"));
    assert!(state.record_viewport(1920, 1080, 0x200, "d3d12"));
    assert_eq!(
        *crate::sys::lock(&state.last_viewport),
        (1920, 1080, 0x200, "d3d12")
    );
}

#[test]
fn early_redirect_suppresses_background_install_thread() {
    assert!(!should_spawn_install_thread(true, true, false, NOT_TRIED));
    assert!(!should_spawn_install_thread(true, true, true, NOT_TRIED));
    assert!(should_spawn_install_thread(false, true, false, NOT_TRIED));
    assert!(should_spawn_install_thread(false, false, true, NOT_TRIED));
    assert!(!should_spawn_install_thread(false, false, false, NOT_TRIED));
    assert!(!should_spawn_install_thread(false, true, false, INSTALLING));
    assert!(!should_spawn_install_thread(false, true, false, HOOKED));
    assert!(!should_spawn_install_thread(false, true, false, FAILED));
}

#[test]
fn early_redirect_defers_eager_ipc_install() {
    assert!(!should_eager_install(true, NOT_TRIED));
    assert!(should_eager_install(false, NOT_TRIED));
    assert!(!should_eager_install(false, INSTALLING));
    assert!(!should_eager_install(false, HOOKED));
    assert!(!should_eager_install(false, FAILED));

    assert!(api_defers_to_entry(Api::Dxgi, true, false));
    assert!(!api_defers_to_entry(Api::Dxgi, false, true));
    assert!(api_defers_to_entry(Api::D3d9, false, true));
    assert!(!api_defers_to_entry(Api::D3d9, true, false));
    assert!(!api_defers_to_entry(Api::Gl, true, true));
    assert!(!api_defers_to_entry(Api::Vulkan, true, true));
}

#[test]
fn graphics_modules_are_known_by_name() {
    assert_eq!(Api::of_module("D3D11.dll"), Some(Api::Dxgi));
    assert_eq!(Api::of_module("d3d12.dll"), Some(Api::Dxgi));
    assert_eq!(Api::of_module("dxgi.dll"), Some(Api::Dxgi));
    assert_eq!(Api::of_module("d3d9.dll"), Some(Api::D3d9));
    assert_eq!(Api::of_module("OPENGL32.DLL"), Some(Api::Gl));
    assert_eq!(Api::of_module("winevulkan.dll"), Some(Api::Vulkan));
    assert_eq!(Api::of_module("d3dcompiler_47.dll"), None);
}

#[test]
fn try_install_reentrancy_guard_avoids_self_deadlock() {
    let _d3d9 = TryInstallGuard::enter(Api::D3d9).expect("first entry succeeds");
    assert!(
        TryInstallGuard::enter(Api::D3d9).is_none(),
        "same-thread re-entry into same API is rejected"
    );
    assert!(
        Api::D3d9.try_install().is_none(),
        "re-entrant try_install returns None instead of deadlocking"
    );
    let _dxgi = TryInstallGuard::enter(Api::Dxgi).expect("independent API can still be entered");
    assert!(TryInstallGuard::enter(Api::Dxgi).is_none());
    drop(_dxgi);
    assert!(
        TryInstallGuard::enter(Api::Dxgi).is_some(),
        "bit cleared after drop"
    );
}

#[test]
fn higher_layer_tracker_tracks_expires_evicts_and_forgets() {
    let tracker = HigherLayerTracker::new();
    assert_eq!(tracker.active_at(0, 100), None);
    assert_eq!(tracker.active_at(0x100, 100), None);

    // Zero hwnd is ignored.
    tracker.note_at(0, "d3d11", 100);
    assert_eq!(tracker.active_at(0, 100), None);

    // Active on hwnd A only; independent OpenGL window B is unaffected.
    tracker.note_at(0x100, "d3d11", 100);
    assert_eq!(tracker.active_at(0x100, 100), Some("d3d11"));
    assert_eq!(
        tracker.active_at(0x100, 100 + HIGHER_LAYER_IDLE_MS - 1),
        Some("d3d11")
    );
    assert_eq!(tracker.active_at(0x200, 150), None);

    // Expires once idle for HIGHER_LAYER_IDLE_MS so legitimate API transitions work.
    assert_eq!(tracker.active_at(0x100, 100 + HIGHER_LAYER_IDLE_MS), None);

    // Refreshing updates the API and timestamp; forget clears immediately.
    tracker.note_at(0x100, "d3d9", 500);
    assert_eq!(tracker.active_at(0x100, 600), Some("d3d9"));
    tracker.note_at(0x100, "d3d12", 700);
    assert_eq!(tracker.active_at(0x100, 800), Some("d3d12"));
    tracker.forget(0x100);
    assert_eq!(tracker.active_at(0x100, 800), None);

    // Bounded LRU eviction: touching hwnd 1 promotes it so hwnd 2 is evicted.
    for i in 1..=MAX_HIGHER_LAYER_HWNDS {
        tracker.note_at(i, "d3d11", 1000 + i as u64);
    }
    tracker.note_at(1, "d3d11", 1050);
    tracker.note_at(99, "d3d11", 1060);
    assert_eq!(tracker.active_at(1, 1060), Some("d3d11"));
    assert_eq!(tracker.active_at(2, 1060), None);
    assert_eq!(tracker.active_at(99, 1060), Some("d3d11"));
}

#[test]
fn higher_layer_tracker_refresh_cadence_and_stale_pruning() {
    let tracker = HigherLayerTracker::new();
    assert!(!tracker.needs_refresh_at(100));

    tracker.note_at(0x100, "d3d11", 1_000);
    assert!(!tracker.needs_refresh_at(1_000));
    assert!(!tracker.needs_refresh_at(1_000 + HIGHER_LAYER_REFRESH_MS - 1));
    assert!(tracker.needs_refresh_at(1_000 + HIGHER_LAYER_REFRESH_MS));

    // Refreshing resets the oldest timestamp so steady-state frames return to the fast path.
    tracker.note_at(0x100, "d3d11", 2_000);
    assert!(!tracker.needs_refresh_at(2_000));
    assert!(!tracker.needs_refresh_at(2_000 + HIGHER_LAYER_REFRESH_MS - 1));

    // With two windows, a stopped window keeps refresh armed until it expires and is pruned.
    tracker.note_at(0x200, "d3d11", 2_500);
    assert!(tracker.needs_refresh_at(2_000 + HIGHER_LAYER_REFRESH_MS));
    tracker.note_at(0x200, "d3d11", 3_100);
    assert!(
        tracker.needs_refresh_at(3_100),
        "older window 0x100 is still due for refresh"
    );
    // Once 0x100 passes HIGHER_LAYER_IDLE_MS, noting 0x200 prunes 0x100 and clears refresh.
    tracker.note_at(0x200, "d3d11", 2_000 + HIGHER_LAYER_IDLE_MS);
    assert!(!tracker.needs_refresh_at(2_000 + HIGHER_LAYER_IDLE_MS));
    assert_eq!(tracker.active_at(0x100, 2_000 + HIGHER_LAYER_IDLE_MS), None);
    assert_eq!(
        tracker.active_at(0x200, 2_000 + HIGHER_LAYER_IDLE_MS),
        Some("d3d11")
    );
}

#[test]
fn higher_layer_suppression_clears_on_window_destroyed_and_capture_reset() {
    let _turn = super::capture::tests::scoped_capture_test();
    let (hwnd_a, hwnd_b) = (0xA0028usize, 0xB0028usize);
    assert_eq!(higher_layer_presents(hwnd_a), None);

    note_higher_layer_present(hwnd_a, "d3d11");
    assert_eq!(higher_layer_presents(hwnd_a), Some("d3d11"));
    assert_eq!(higher_layer_presents(hwnd_b), None);

    window_destroyed(hwnd_a);
    assert_eq!(
        higher_layer_presents(hwnd_a),
        None,
        "window teardown immediately releases OpenGL suppression"
    );

    note_higher_layer_present(hwnd_a, "d3d9");
    assert_eq!(higher_layer_presents(hwnd_a), Some("d3d9"));
    super::capture::reset();
    assert_eq!(higher_layer_presents(hwnd_a), None);
}

#[test]
fn obs_vulkan_env_active_parses_values() {
    assert!(!obs_vulkan_env_active(None));
    assert!(!obs_vulkan_env_active(Some("")));
    assert!(!obs_vulkan_env_active(Some("   ")));
    assert!(!obs_vulkan_env_active(Some("0")));
    assert!(!obs_vulkan_env_active(Some("false")));
    assert!(!obs_vulkan_env_active(Some("OFF")));
    assert!(!obs_vulkan_env_active(Some(" no ")));
    assert!(obs_vulkan_env_active(Some("1")));
    assert!(obs_vulkan_env_active(Some("true")));
    assert!(obs_vulkan_env_active(Some("on")));
    assert!(obs_vulkan_env_active(Some("yes")));
}

#[test]
fn should_probe_reshade_latches_and_throttles() {
    assert!(!should_probe_reshade(true, 0, 1));
    assert!(!should_probe_reshade(true, 1, 10_000));
    assert!(should_probe_reshade(false, 0, 1));
    assert!(!should_probe_reshade(
        false,
        100,
        100 + RESHADE_CHECK_INTERVAL_MS - 1
    ));
    assert!(should_probe_reshade(
        false,
        100,
        100 + RESHADE_CHECK_INTERVAL_MS
    ));
    assert!(!should_probe_reshade(false, 500, 100));
}
