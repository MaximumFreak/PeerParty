use peerparty_base::sync::Mutex;
use std::ffi::c_long;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use peerparty_protocol::input_shm::MOUSE_LEFT;

use peerparty_launcher_gfx::vkblit::OverlayPixels;
use peerparty_launcher_rt::display::MonitorBounds;

use super::ffi::{
    NOTIFY_GRAB, NOTIFY_POINTER, NOTIFY_UNGRAB, Window, XButtonEvent, XClientMessageEvent,
    XConfigureEvent, XFocusChangeEvent, XMotionEvent, XWindowAttributes, match_xinerama_monitor,
};
use super::focus::{
    FOCUS_TEST_LOCK, IDLE_CURSOR_HIDE, PeerXidGuard, WaylandWindowGuard, is_peer_xid,
    is_session_pid, parse_proc_ppid, pid_in_session_tree, set_session_pids, should_hide_x11_cursor,
    should_ignore_focus_in, should_ignore_focus_out_mode,
};
use super::gamescope::{
    GAMESCOPE_NON_STEAM_GAME_ID, gamescope_launcher_steam_game_cardinal, gamescope_steam_game_id,
    gamescope_steam_overlay_state, pane_became_live, parse_launcher_pid,
    resolve_gamescope_steam_game_id, should_demote_gamescope_window, should_reclaim_stacking,
};
use super::input::{ForwardedInput, drain_input, keysym_to_vk, push_forwarded};
use super::swapchain::{
    VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR, VK_PRESENT_MODE_MAILBOX_KHR,
    choose_present_mode, choose_present_mode_for, vsync_divisor_interval,
    vsync_divisor_interval_for,
};
use super::{
    Shared, apply_pending_bounds_update, effective_egui_layer, effective_overlay, lock,
    pending_bounds_moves_window, set_shared_toast_pixels, set_shared_toast_ui,
    should_detach_old_ring, sync_swap_extent, update_bounds_origin,
};

#[test]
fn xlib_event_structs_fit_xevent_buffer() {
    let cap = std::mem::size_of::<[c_long; 24]>();
    assert!(std::mem::size_of::<XConfigureEvent>() <= cap);
    assert!(std::mem::size_of::<XButtonEvent>() <= cap);
    assert!(std::mem::size_of::<XMotionEvent>() <= cap);
    assert!(std::mem::size_of::<XClientMessageEvent>() <= cap);
    assert!(std::mem::size_of::<XFocusChangeEvent>() <= cap);
}

#[test]
fn focus_out_ignores_transient_wm_grabs() {
    assert!(!should_ignore_focus_out_mode(0)); // NotifyNormal
    assert!(should_ignore_focus_out_mode(NOTIFY_GRAB));
    assert!(should_ignore_focus_out_mode(NOTIFY_UNGRAB));
    assert!(!should_ignore_focus_out_mode(3)); // NotifyWhileGrabbed
}

#[test]
fn focus_in_ignores_transient_grabs_and_pointer_detail() {
    assert!(!should_ignore_focus_in(0, 0)); // NotifyNormal + NotifyAncestor
    assert!(!should_ignore_focus_in(0, 3)); // NotifyNormal + NotifyNonlinear
    assert!(should_ignore_focus_in(NOTIFY_GRAB, 0));
    assert!(should_ignore_focus_in(NOTIFY_UNGRAB, 0));
    assert!(should_ignore_focus_in(0, NOTIFY_POINTER));
}

#[test]
fn peer_xid_guard_registers_and_unregisters() {
    let _test_guard = lock(&FOCUS_TEST_LOCK);
    let id: Window = 0xDEAD_BEEF;
    assert!(!is_peer_xid(id));
    {
        let _g = PeerXidGuard::register(id);
        assert!(is_peer_xid(id));
        assert!(!is_peer_xid(0));
    }
    assert!(!is_peer_xid(id));

    // Dropping the last X11 PeerXidGuard while a native Wayland window is still active
    // must not wipe SESSION_PIDS; clearing happens only once both backends have closed.
    let fake_pid = u32::MAX - 7;
    let wl = WaylandWindowGuard::register(0);
    let x11 = PeerXidGuard::register(0xCAFE_BABE);
    set_session_pids(&[fake_pid]);
    assert!(is_session_pid(fake_pid));
    drop(x11);
    assert!(
        is_session_pid(fake_pid),
        "SESSION_PIDS must survive while WaylandWindowGuard is active"
    );
    drop(wl);
    assert!(
        !is_session_pid(fake_pid),
        "SESSION_PIDS must clear once all compositor windows close"
    );
}

#[test]
fn choose_present_mode_prefers_immediate_then_mailbox_then_fifo() {
    assert_eq!(choose_present_mode(1, &[0, 1, 2]), VK_PRESENT_MODE_FIFO_KHR);
    assert_eq!(choose_present_mode(2, &[0, 1, 2]), VK_PRESENT_MODE_FIFO_KHR);
    assert_eq!(
        choose_present_mode(0, &[2, 1, 0]),
        VK_PRESENT_MODE_IMMEDIATE_KHR
    );
    assert_eq!(choose_present_mode(0, &[2, 1]), VK_PRESENT_MODE_MAILBOX_KHR);
    assert_eq!(choose_present_mode(0, &[2]), VK_PRESENT_MODE_FIFO_KHR);
    assert_eq!(choose_present_mode(0, &[]), VK_PRESENT_MODE_FIFO_KHR);
    // Native Wayland VSync always prefers MAILBOX (tear-free, zero FIFO backlog, and
    // avoids KWin/Mesa FIFO `wl_surface.frame` present deadlocks), even for fractional divisors.
    assert_eq!(
        choose_present_mode_for(1, &[0, 1, 2], true),
        VK_PRESENT_MODE_MAILBOX_KHR
    );
    assert_eq!(
        choose_present_mode_for(1, &[0, 2], true),
        VK_PRESENT_MODE_FIFO_KHR
    );
    assert_eq!(
        choose_present_mode_for(2, &[0, 1, 2], true),
        VK_PRESENT_MODE_MAILBOX_KHR
    );
    assert_eq!(
        choose_present_mode_for(2, &[0, 2], true),
        VK_PRESENT_MODE_FIFO_KHR
    );
    assert_eq!(
        choose_present_mode_for(0, &[0, 1, 2], true),
        VK_PRESENT_MODE_IMMEDIATE_KHR
    );
}

#[test]
fn vsync_divisor_interval_paces_half_and_third_refresh_rates() {
    assert_eq!(vsync_divisor_interval(0, 60), None);
    assert_eq!(vsync_divisor_interval(1, 60), None);
    // 60 Hz: 1/2 VSync targets 1.5 vblanks (25 ms) so FIFO locks onto vblank 2 (30 FPS).
    assert_eq!(
        vsync_divisor_interval(2, 60),
        Some(Duration::from_micros(25_000))
    );
    // 60 Hz: 1/3 VSync targets 2.5 vblanks (~41.67 ms) so FIFO locks onto vblank 3 (20 FPS).
    assert_eq!(
        vsync_divisor_interval(3, 60),
        Some(Duration::from_micros(41_666))
    );
    // 90 Hz (Steam Deck OLED): 1/2 VSync targets 1.5 vblanks (~16.67 ms -> 45 FPS).
    assert_eq!(
        vsync_divisor_interval(2, 90),
        Some(Duration::from_micros(16_666))
    );
    // 90 Hz: 1/3 VSync targets 2.5 vblanks (~27.78 ms -> 30 FPS).
    assert_eq!(
        vsync_divisor_interval(3, 90),
        Some(Duration::from_micros(27_777))
    );
    // Native Wayland MAILBOX paces exact n/hz periods for all VSync intervals (1..=4)
    // without FIFO vblank stalls, while unsynced (0) and FIFO 1x remain unpaced.
    assert_eq!(vsync_divisor_interval_for(0, 60, true), None);
    assert_eq!(vsync_divisor_interval_for(0, 60, false), None);
    assert_eq!(vsync_divisor_interval_for(1, 60, false), None);
    assert_eq!(
        vsync_divisor_interval_for(1, 60, true),
        Some(Duration::from_micros(16_666))
    );
    assert_eq!(
        vsync_divisor_interval_for(1, 90, true),
        Some(Duration::from_micros(11_111))
    );
    assert_eq!(
        vsync_divisor_interval_for(1, 120, true),
        Some(Duration::from_micros(8_333))
    );
    assert_eq!(
        vsync_divisor_interval_for(2, 60, true),
        Some(Duration::from_micros(33_333))
    );
    assert_eq!(
        vsync_divisor_interval_for(2, 90, true),
        Some(Duration::from_micros(22_222))
    );
    assert_eq!(
        vsync_divisor_interval_for(3, 90, true),
        Some(Duration::from_micros(33_333))
    );
    // Clamps out-of-range refresh rates safely.
    assert_eq!(vsync_divisor_interval(2, 0), vsync_divisor_interval(2, 30));
}

#[test]
fn should_hide_x11_cursor_respects_explicit_and_idle_hide() {
    assert!(should_hide_x11_cursor(true, false, Duration::ZERO));
    assert!(!should_hide_x11_cursor(
        false,
        false,
        Duration::from_secs(10)
    ));
    assert!(!should_hide_x11_cursor(
        false,
        true,
        Duration::from_millis(1499)
    ));
    assert!(should_hide_x11_cursor(false, true, IDLE_CURSOR_HIDE));
}

#[test]
fn keysym_to_vk_maps_punctuation_and_navigation() {
    assert_eq!(keysym_to_vk(0xFE20), Some(0x09)); // ISO_Left_Tab
    assert_eq!(keysym_to_vk(0xFF50), Some(0x24)); // Home
    assert_eq!(keysym_to_vk(0xFF57), Some(0x23)); // End
    assert_eq!(keysym_to_vk(0x002D), Some(0xBD)); // '-'
    assert_eq!(keysym_to_vk(0x002E), Some(0xBE)); // '.'
    assert_eq!(keysym_to_vk(0x002F), Some(0xBF)); // '/'
    assert_eq!(keysym_to_vk(0x002C), Some(0xBC)); // ','
}

#[test]
fn match_xinerama_monitor_exact_overlap_and_single_screen() {
    let screens = [(0, 0, 1280, 800), (1280, 0, 1920, 1080)];
    let deck = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let tv = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    assert_eq!(match_xinerama_monitor(&screens, deck), Some(0));
    assert_eq!(match_xinerama_monitor(&screens, tv), Some(1));
    // Slight fractional rounding mismatch still matches by largest overlap area.
    let tv_scaled = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1922,
        height: 1080,
        dpi: 192,
    };
    assert_eq!(match_xinerama_monitor(&screens, tv_scaled), Some(1));
    // Single-screen setups skip _NET_WM_FULLSCREEN_MONITORS.
    assert_eq!(match_xinerama_monitor(&screens[..1], deck), None);
    // Non-overlapping target returns None rather than binding the wrong monitor.
    let far = MonitorBounds {
        x: 5000,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    assert_eq!(match_xinerama_monitor(&screens, far), None);
}

#[test]
fn sync_swap_extent_updates_bounds_and_flags_resize_only_on_change() {
    let shared = Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        overlay: Mutex::new((0, None)),
        egui_overlay: Mutex::new(super::EguiOverlayState::default()),
        egui_toast: Mutex::new(super::EguiOverlayState::default()),
        supports_gpu_egui: AtomicBool::new(false),
        host_dmabuf_caps: Mutex::new(None),
        toast: Mutex::new((0, None)),
        stage: Mutex::new((0, None)),
        bounds: Mutex::new(MonitorBounds {
            x: 1280,
            y: 40,
            width: 1920,
            height: 1080,
            dpi: 144,
        }),
        pending_bounds: Mutex::new(None),
        pending_warp: Mutex::new(None),
        xid: AtomicU64::new(0),
        live_scale_120: AtomicU32::new(0),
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
    assert!(!sync_swap_extent(&shared, (1920, 1080)));
    assert!(!shared.resized.load(Ordering::Acquire));
    assert!(sync_swap_extent(&shared, (1280, 800)));
    assert!(shared.resized.load(Ordering::Acquire));
    let bnd = *lock(&shared.bounds);
    assert_eq!(
        bnd,
        MonitorBounds {
            x: 1280,
            y: 40,
            width: 1280,
            height: 800,
            dpi: 144
        }
    );
}

#[test]
fn update_bounds_origin_updates_position_and_flags_resize_only_on_change() {
    let shared = Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        overlay: Mutex::new((0, None)),
        egui_overlay: Mutex::new(super::EguiOverlayState::default()),
        egui_toast: Mutex::new(super::EguiOverlayState::default()),
        supports_gpu_egui: AtomicBool::new(false),
        host_dmabuf_caps: Mutex::new(None),
        toast: Mutex::new((0, None)),
        stage: Mutex::new((0, None)),
        bounds: Mutex::new(MonitorBounds {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            dpi: 96,
        }),
        pending_bounds: Mutex::new(None),
        pending_warp: Mutex::new(None),
        xid: AtomicU64::new(0),
        live_scale_120: AtomicU32::new(0),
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
    assert!(!update_bounds_origin(&shared, 0, 0));
    assert!(!shared.resized.load(Ordering::Acquire));
    assert!(update_bounds_origin(&shared, 1280, 40));
    assert!(shared.resized.load(Ordering::Acquire));
    let bnd = *lock(&shared.bounds);
    assert_eq!(
        bnd,
        MonitorBounds {
            x: 1280,
            y: 40,
            width: 1280,
            height: 800,
            dpi: 96
        }
    );
}

#[test]
fn should_detach_old_ring_preserves_host_rings_during_preview() {
    // Real detach of an owned pane clears ring flags and stops reading.
    assert!(should_detach_old_ring(false, false, false, false));
    // Entering or clearing cross-monitor Live Stage preview must NOT detach host rings.
    assert!(!should_detach_old_ring(false, true, false, false));
    assert!(!should_detach_old_ring(false, true, false, true));
    assert!(!should_detach_old_ring(false, true, true, true));
    // Exiting preview never touches the previewed monitor's rings.
    assert!(!should_detach_old_ring(true, false, false, false));
    assert!(!should_detach_old_ring(true, false, false, true));
    assert!(!should_detach_old_ring(true, true, false, false));
    // Replacing an owned pane with live frames keeps the ring active.
    assert!(!should_detach_old_ring(false, false, false, true));
    assert!(!should_detach_old_ring(false, false, true, true));
}

#[test]
fn effective_overlay_prefers_full_overlay_over_toast_fallback() {
    let ov = OverlayPixels {
        width: 2,
        height: 1,
        rgba: vec![1; 8],
    };
    let toast = OverlayPixels {
        width: 1,
        height: 1,
        rgba: vec![2; 4],
    };
    assert!(effective_overlay(None, None).is_none());
    assert_eq!(
        effective_overlay(None, Some(&toast)).map(|p| p.width),
        Some(1)
    );
    assert_eq!(
        effective_overlay(Some(&ov), Some(&toast)).map(|p| p.width),
        Some(2)
    );
    assert_eq!(effective_overlay(Some(&ov), None).map(|p| p.width), Some(2));
}

#[test]
fn set_shared_toast_pixels_skips_redundant_clear_and_bumps_generation() {
    let shared = Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        overlay: Mutex::new((0, None)),
        egui_overlay: Mutex::new(super::EguiOverlayState::default()),
        egui_toast: Mutex::new(super::EguiOverlayState::default()),
        supports_gpu_egui: AtomicBool::new(false),
        host_dmabuf_caps: Mutex::new(None),
        toast: Mutex::new((0, None)),
        stage: Mutex::new((0, None)),
        bounds: Mutex::new(MonitorBounds {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            dpi: 96,
        }),
        pending_bounds: Mutex::new(None),
        pending_warp: Mutex::new(None),
        xid: AtomicU64::new(0),
        live_scale_120: AtomicU32::new(0),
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
    assert!(!set_shared_toast_pixels(&shared, None));
    assert_eq!(lock(&shared.toast).0, 0);
    let toast = Arc::new(OverlayPixels {
        width: 2,
        height: 2,
        rgba: vec![255; 16],
    });
    assert!(set_shared_toast_pixels(&shared, Some(toast)));
    assert_eq!(lock(&shared.toast).0, 1);
    assert!(lock(&shared.toast).1.is_some());
    assert!(set_shared_toast_pixels(&shared, None));
    assert_eq!(lock(&shared.toast).0, 2);
    assert!(lock(&shared.toast).1.is_none());
    assert!(!set_shared_toast_pixels(&shared, None));
    assert_eq!(lock(&shared.toast).0, 2);
}

#[test]
fn set_shared_toast_ui_and_pixels_switch_cleanly_without_touching_main_overlay() {
    use peerparty_launcher_gfx::gpu_egui::{EguiLayer, EguiTextureCache, TexturesDelta};

    let shared = Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        overlay: Mutex::new((0, None)),
        egui_overlay: Mutex::new(super::EguiOverlayState::default()),
        egui_toast: Mutex::new(super::EguiOverlayState::default()),
        supports_gpu_egui: AtomicBool::new(true),
        host_dmabuf_caps: Mutex::new(None),
        toast: Mutex::new((0, None)),
        stage: Mutex::new((0, None)),
        bounds: Mutex::new(MonitorBounds {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            dpi: 96,
        }),
        pending_bounds: Mutex::new(None),
        pending_warp: Mutex::new(None),
        xid: AtomicU64::new(0),
        live_scale_120: AtomicU32::new(0),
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

    // Seed a main overlay so we verify toast transitions never disturb it.
    let main_layer = Arc::new(EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.5,
    });
    {
        let mut eg = lock(&shared.egui_overlay);
        eg.rev = 7;
        eg.layer = Some(Arc::clone(&main_layer));
    }

    // Redundant clear when both toast layers are empty is a no-op.
    assert!(!set_shared_toast_ui(
        &shared,
        None,
        TexturesDelta::default()
    ));
    assert_eq!(lock(&shared.egui_toast).rev, 0);

    // Pushing CPU toast pixels then switching to GPU egui toast clears CPU pixels.
    let cpu_toast = Arc::new(OverlayPixels {
        width: 2,
        height: 2,
        rgba: vec![255; 16],
    });
    assert!(set_shared_toast_pixels(&shared, Some(cpu_toast.clone())));
    assert!(lock(&shared.toast).1.is_some());

    let gpu_toast = EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.0,
    };
    assert!(set_shared_toast_ui(
        &shared,
        Some(gpu_toast.clone()),
        TexturesDelta::default()
    ));
    assert!(
        lock(&shared.toast).1.is_none(),
        "GPU egui toast clears stale CPU toast fallback"
    );
    assert!(lock(&shared.egui_toast).layer.is_some());
    assert_eq!(lock(&shared.egui_toast).rev, 1);

    // Falling back to CPU toast pixels clears stale GPU egui toast layer.
    assert!(set_shared_toast_pixels(&shared, Some(cpu_toast)));
    assert!(
        lock(&shared.egui_toast).layer.is_none(),
        "CPU fallback clears stale GPU egui toast"
    );
    assert!(lock(&shared.toast).1.is_some());
    assert_eq!(lock(&shared.egui_toast).rev, 2);

    // Main overlay state is completely untouched.
    assert_eq!(lock(&shared.egui_overlay).rev, 7);
    assert!(lock(&shared.egui_overlay).layer.is_some());

    // Precedence: main GPU overlay > main CPU overlay > GPU toast.
    let ov_cache = EguiTextureCache::default();
    let toast_cache = EguiTextureCache::default();
    assert_ne!(ov_cache.id(), toast_cache.id());

    let chosen_main = effective_egui_layer(
        Some((main_layer.as_ref(), 7, &ov_cache)),
        false,
        Some((&gpu_toast, 1, &toast_cache)),
    );
    assert_eq!(
        chosen_main.map(|(_, rev, c)| (rev, c.id())),
        Some((7, ov_cache.id()))
    );

    let suppressed_by_cpu_ov =
        effective_egui_layer(None, true, Some((&gpu_toast, 1, &toast_cache)));
    assert!(
        suppressed_by_cpu_ov.is_none(),
        "full CPU overlay suppresses GPU toast"
    );

    let chosen_toast = effective_egui_layer(None, false, Some((&gpu_toast, 1, &toast_cache)));
    assert_eq!(
        chosen_toast.map(|(_, rev, c)| (rev, c.id())),
        Some((1, toast_cache.id()))
    );
}

#[test]
fn gamescope_steam_game_id_decodes_steam_and_shortcut_game_ids() {
    // Normal 32-bit Steam AppID wins when non-zero.
    assert_eq!(gamescope_steam_game_id(Some("480"), Some("480")), Some(480));
    assert_eq!(gamescope_steam_game_id(Some(" 730 "), None), Some(730));
    // Non-Steam shortcut: SteamAppId=0, SteamGameId = (shortcut_appid << 32) | 0x0200_0000.
    let shortcut_appid: u32 = 0x8123_4567;
    let game_id = (u64::from(shortcut_appid) << 32) | 0x0200_0000;
    assert_eq!(
        gamescope_steam_game_id(Some("0"), Some(&game_id.to_string())),
        Some(shortcut_appid),
        "Non-Steam shortcut must extract upper 32-bit shortcut appid, not 0x0200_0000"
    );
    // Shortcut with zero upper 32 bits falls back to Gamescope's canonical non-Steam ID (769).
    assert_eq!(
        gamescope_steam_game_id(Some("0"), Some(&0x0200_0000u64.to_string())),
        Some(GAMESCOPE_NON_STEAM_GAME_ID)
    );
    // GameMod (type 1) keeps the 24-bit base AppID.
    let mod_id = (1u64 << 32) | (1u64 << 24) | 480u64;
    assert_eq!(
        gamescope_steam_game_id(None, Some(&mod_id.to_string())),
        Some(480)
    );
    // Unset or zero returns None.
    assert_eq!(gamescope_steam_game_id(None, None), None);
    assert_eq!(gamescope_steam_game_id(Some("0"), Some("0")), None);

    // Under Gamescope, live GAMESCOPE_FOCUSED_APP takes priority over env vars, with
    // fallback to decoded SteamAppId/SteamGameId and finally 769 (non-Steam).
    assert_eq!(
        resolve_gamescope_steam_game_id(Some(0x9000_0001), Some("480"), None, true),
        Some(0x9000_0001)
    );
    assert_eq!(
        resolve_gamescope_steam_game_id(Some(0), Some("480"), None, true),
        Some(480)
    );
    assert_eq!(
        resolve_gamescope_steam_game_id(None, None, None, true),
        Some(GAMESCOPE_NON_STEAM_GAME_ID)
    );
    assert_eq!(
        resolve_gamescope_steam_game_id(Some(0x9000_0001), None, None, false),
        None
    );
    assert_eq!(
        resolve_gamescope_steam_game_id(None, Some("480"), None, false),
        Some(480)
    );

    // Yielding launcher focus stamps STEAM_GAME=0; restoring prefers cached app ID over transient focused_app.
    assert_eq!(
        gamescope_launcher_steam_game_cardinal(
            false,
            0x9000_0001,
            Some(0x9000_0001),
            Some("480"),
            None
        ),
        0
    );
    assert_eq!(
        gamescope_launcher_steam_game_cardinal(true, 0x9000_0001, Some(769), Some("480"), None),
        0x9000_0001
    );
    assert_eq!(
        gamescope_launcher_steam_game_cardinal(true, 0, Some(0x9000_0001), Some("480"), None),
        0x9000_0001
    );
    assert_eq!(
        gamescope_launcher_steam_game_cardinal(true, 0, None, Some("480"), None),
        480
    );
    assert_eq!(
        gamescope_launcher_steam_game_cardinal(true, 0, None, None, None),
        GAMESCOPE_NON_STEAM_GAME_ID
    );

    assert_eq!(parse_launcher_pid(Some("42728")), Some(42728));
    assert_eq!(parse_launcher_pid(Some("1")), None);
    assert_eq!(parse_launcher_pid(Some("0")), None);
    assert_eq!(parse_launcher_pid(Some("bad")), None);
    assert_eq!(parse_launcher_pid(None), None);
}

#[test]
fn gamescope_steam_overlay_state_detects_steam_menus_and_fails_open() {
    let peer_shortcut = Some(0x9000_0001u32);
    // Normal PeerParty focus (shortcut appid) -> not in Steam overlay.
    assert!(!gamescope_steam_overlay_state(
        peer_shortcut,
        peer_shortcut,
        peer_shortcut,
        false
    ));
    // Steam menu / Quick Access `...` menu over PeerParty: focused_app=769, gfx=PeerParty.
    assert!(gamescope_steam_overlay_state(
        Some(769),
        peer_shortcut,
        peer_shortcut,
        false
    ));
    // Steam Home / Library while PeerParty runs in background: focused_app=769, gfx=769.
    assert!(gamescope_steam_overlay_state(
        Some(769),
        Some(769),
        peer_shortcut,
        false
    ));
    // Solo Steam game (480) launched from PeerParty: focused_app=480 -> not Steam overlay.
    assert!(!gamescope_steam_overlay_state(
        Some(480),
        Some(480),
        peer_shortcut,
        false
    ));
    // Steam menu / QAM over solo Steam game (480): focused_app=769, gfx=480.
    assert!(gamescope_steam_overlay_state(
        Some(769),
        Some(480),
        peer_shortcut,
        false
    ));
    // Missing or zero focused_app fails open.
    assert!(!gamescope_steam_overlay_state(
        None,
        peer_shortcut,
        peer_shortcut,
        false
    ));
    assert!(!gamescope_steam_overlay_state(
        Some(0),
        peer_shortcut,
        peer_shortcut,
        false
    ));
    // Nested Gamescope without SteamGameId (our_app_id=None): PeerParty window itself
    // stays focused; only treat 769 as overlay when underlying gfx is a different app.
    assert!(!gamescope_steam_overlay_state(
        Some(769),
        Some(769),
        None,
        false
    ));
    assert!(!gamescope_steam_overlay_state(
        Some(769),
        Some(480),
        None,
        true
    ));
    assert!(gamescope_steam_overlay_state(
        Some(769),
        Some(480),
        None,
        false
    ));
}

#[test]
fn proc_ppid_and_session_tree_match_direct_and_proton_descendants() {
    // Process name with spaces and parentheses must still parse field 4 (ppid).
    assert_eq!(
        parse_proc_ppid("4200 (Game (x64) Win) S 3100 3100 1000"),
        Some(3100)
    );
    assert_eq!(
        parse_proc_ppid("99 (wine64-preloader) R 1234 99 99"),
        Some(1234)
    );
    assert_eq!(parse_proc_ppid("malformed"), None);

    let parents = |p: u32| match p {
        4200 => Some(3100), // game.exe -> wine64
        3100 => Some(2000), // wine64 -> proton launcher (tracked instance pid)
        2000 => Some(1),
        9000 => Some(8000), // unrelated browser
        8000 => Some(1),
        _ => None,
    };
    assert!(
        pid_in_session_tree(2000, &[2000, 2001], parents),
        "direct instance PID matches"
    );
    assert!(
        pid_in_session_tree(4200, &[2000, 2001], parents),
        "Proton/Wine descendant matches"
    );
    assert!(
        !pid_in_session_tree(9000, &[2000, 2001], parents),
        "unrelated process rejected"
    );
    assert!(!pid_in_session_tree(0, &[2000], parents));
    assert!(!pid_in_session_tree(4200, &[], parents));
}

#[test]
fn pending_bounds_skips_x11_move_on_dpi_only_and_defers_extent_until_configure() {
    let cur = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    // DPI-only change must not trigger X11 fullscreen toggle / XMoveResizeWindow.
    let dpi_only = MonitorBounds { dpi: 192, ..cur };
    assert!(!pending_bounds_moves_window(cur, dpi_only));

    let shared = Shared {
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        overlay: Mutex::new((0, None)),
        egui_overlay: Mutex::new(super::EguiOverlayState::default()),
        egui_toast: Mutex::new(super::EguiOverlayState::default()),
        supports_gpu_egui: AtomicBool::new(false),
        host_dmabuf_caps: Mutex::new(None),
        toast: Mutex::new((0, None)),
        stage: Mutex::new((0, None)),
        bounds: Mutex::new(cur),
        pending_bounds: Mutex::new(None),
        pending_warp: Mutex::new(None),
        xid: AtomicU64::new(0),
        live_scale_120: AtomicU32::new(0),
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
    apply_pending_bounds_update(&shared, dpi_only, false);
    assert_eq!(*lock(&shared.bounds), dpi_only);
    assert!(!shared.resized.load(Ordering::Acquire));

    // Resolution change (docking to 1920x1080) moves window, but leaves extent at the
    // live swapchain size until ConfigureNotify / OUT_OF_DATE arrives.
    let docked = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 144,
    };
    assert!(pending_bounds_moves_window(dpi_only, docked));
    apply_pending_bounds_update(&shared, docked, true);
    let after = *lock(&shared.bounds);
    assert_eq!((after.width, after.height, after.dpi), (1280, 800, 144));
    assert!(!shared.resized.load(Ordering::Acquire));

    // Origin shift updates (x, y) and marks resized so pointer coordinates stay synced.
    let shifted = MonitorBounds {
        x: 1920,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    assert!(pending_bounds_moves_window(after, shifted));
    apply_pending_bounds_update(&shared, shifted, true);
    let after_shift = *lock(&shared.bounds);
    assert_eq!(
        (after_shift.x, after_shift.y, after_shift.dpi),
        (1920, 0, 96)
    );
    assert!(shared.resized.load(Ordering::Acquire));
}

#[test]
fn keysym_to_vk_covers_shifted_symbols_and_forwarded_input_coalesces_motion() {
    let _guard = crate::unix::input::TEST_LOCK.lock();
    assert_eq!(keysym_to_vk(0x0021), Some(0x31)); // '!' -> '1'
    assert_eq!(keysym_to_vk(0x003F), Some(0xBF)); // '?' -> VK_OEM_2
    assert_eq!(keysym_to_vk(0x007E), Some(0xC0)); // '~' -> VK_OEM_3
    assert_eq!(keysym_to_vk(0xFF63), Some(0x2D)); // Insert
    assert_eq!(keysym_to_vk(0xFFEB), Some(0x5B)); // Super_L

    let _ = drain_input();
    push_forwarded(ForwardedInput::MouseMove {
        monitor: 1,
        cx: 100,
        cy: 50,
        dx: 4,
        dy: -2,
    });
    push_forwarded(ForwardedInput::MouseMove {
        monitor: 1,
        cx: 110,
        cy: 45,
        dx: 10,
        dy: -5,
    });
    push_forwarded(ForwardedInput::MouseMove {
        monitor: 0,
        cx: 20,
        cy: 30,
        dx: 3,
        dy: 1,
    });
    let got = drain_input();
    assert_eq!(
        got,
        vec![
            ForwardedInput::MouseMove {
                monitor: 1,
                cx: 110,
                cy: 45,
                dx: 14,
                dy: -7
            },
            ForwardedInput::MouseMove {
                monitor: 0,
                cx: 20,
                cy: 30,
                dx: 3,
                dy: 1
            },
        ]
    );
}

#[test]
fn capture_scoping_preserves_unblocked_monitor_x11_fallback_forwarding() {
    let _guard = crate::unix::input::TEST_LOCK.lock();
    let _ = drain_input();
    crate::unix::input::capture(false);
    crate::unix::input::set_capture_monitor(Some(1));

    // Queue fallback events for both monitors before capture starts on Monitor 1.
    push_forwarded(ForwardedInput::Key {
        monitor: 0,
        vk: b'W',
        down: true,
    });
    push_forwarded(ForwardedInput::MouseMove {
        monitor: 0,
        cx: 50,
        cy: 40,
        dx: 5,
        dy: -2,
    });
    push_forwarded(ForwardedInput::Key {
        monitor: 1,
        vk: b'A',
        down: true,
    });
    push_forwarded(ForwardedInput::MouseButton {
        monitor: 1,
        cx: 10,
        cy: 20,
        bit: MOUSE_LEFT,
        down: true,
    });

    // Starting capture on Monitor 1 drops Monitor 1's queued events while keeping Monitor 0's.
    crate::unix::input::capture(true);
    assert_eq!(
        drain_input(),
        vec![
            ForwardedInput::Key {
                monitor: 0,
                vk: b'W',
                down: true
            },
            ForwardedInput::MouseMove {
                monitor: 0,
                cx: 50,
                cy: 40,
                dx: 5,
                dy: -2
            },
        ]
    );

    // Live routing decisions while Monitor 1 is captured: Monitor 0 forwards, Monitor 1 is captured.
    assert!(!crate::unix::input::is_captured_on(0));
    assert!(crate::unix::input::is_captured_on(1));
    assert!(!crate::unix::input::push_key_on(0, u32::from(b'D'), true));
    assert!(crate::unix::input::push_key_on(1, 0x1B, true));

    // Tearing down monitor-scoped capture must not discard unblocked Monitor 0's queued input.
    push_forwarded(ForwardedInput::Key {
        monitor: 0,
        vk: b'D',
        down: true,
    });
    crate::unix::input::capture(false);
    assert_eq!(
        drain_input(),
        vec![ForwardedInput::Key {
            monitor: 0,
            vk: b'D',
            down: true
        }]
    );
    let _ = crate::unix::input::take();
}

#[test]
fn reclaim_stacking_and_newly_live_pane_rules() {
    assert!(
        should_reclaim_stacking(true, false, false),
        "Gamescope always reclaims X11 stacking above child game windows"
    );
    assert!(
        should_reclaim_stacking(false, true, false),
        "Desktop Mode reclaims stacking when ShellUi/overlay is open"
    );
    assert!(
        should_reclaim_stacking(false, false, true),
        "Desktop Mode reclaims stacking while PeerParty is focused"
    );
    assert!(
        !should_reclaim_stacking(false, false, false),
        "Desktop Mode does not fight Alt-Tab to unrelated apps"
    );

    assert!(!pane_became_live(&[], &[]));
    assert!(!pane_became_live(&[false, false], &[false, false]));
    assert!(pane_became_live(&[false, false], &[true, false]));
    assert!(
        pane_became_live(&[true, false], &[true, true]),
        "second pane mapping later triggers raise"
    );
    assert!(
        pane_became_live(&[true], &[true, true]),
        "newly appended live pane triggers raise"
    );
    assert!(
        !pane_became_live(&[true, true], &[true, true]),
        "steady state does not re-raise"
    );
    assert!(
        !pane_became_live(&[true, true], &[true, false]),
        "pane going offline does not re-raise"
    );
}

#[test]
fn gamescope_child_demotion_rules_and_xwa_layout() {
    // Never demote PeerParty's own windows, Steam/Gamescope system UI, unmapped windows, or 1x1 helpers.
    assert!(!should_demote_gamescope_window(
        true,
        false,
        false,
        Some(769),
        false,
        true,
        true,
        1280,
        800,
        true
    ));
    assert!(!should_demote_gamescope_window(
        false,
        true,
        false,
        Some(769),
        false,
        false,
        true,
        1280,
        800,
        true
    ));
    assert!(!should_demote_gamescope_window(
        false, false, true, None, false, false, true, 1280, 800, true
    ));
    assert!(
        !should_demote_gamescope_window(
            false,
            false,
            false,
            Some(769),
            true,
            false,
            false,
            640,
            800,
            true
        ),
        "unmapped Wine windows must wait until mapped so PropertyNotify runs after Gamescope map_win"
    );
    assert!(
        !should_demote_gamescope_window(
            false,
            false,
            false,
            Some(480),
            true,
            false,
            true,
            1,
            1,
            true
        ),
        "1x1 Wine helper windows are ignored"
    );

    // Already-zeroed viewable windows are skipped on passive sweeps, but rewritten on
    // force_rewrite (MAP_NOTIFY / pane_live / shell_open) so PropertyNotify fires post-map.
    assert!(!should_demote_gamescope_window(
        false,
        false,
        false,
        Some(0),
        true,
        true,
        true,
        640,
        800,
        false
    ));
    assert!(should_demote_gamescope_window(
        false,
        false,
        false,
        Some(0),
        true,
        true,
        true,
        640,
        800,
        true
    ));
    assert!(should_demote_gamescope_window(
        false,
        false,
        false,
        Some(0),
        false,
        false,
        true,
        640,
        800,
        true
    ));

    // Demote viewable (>1x1) Wine/Proton windows, session child windows, or unlabelled non-Steam windows.
    assert!(should_demote_gamescope_window(
        false, false, false, None, true, false, true, 640, 800, false
    ));
    assert!(should_demote_gamescope_window(
        false,
        false,
        false,
        Some(480),
        true,
        false,
        true,
        640,
        800,
        false
    ));
    assert!(should_demote_gamescope_window(
        false,
        false,
        false,
        Some(480),
        false,
        true,
        true,
        640,
        800,
        false
    ));
    assert!(should_demote_gamescope_window(
        false, false, false, None, false, false, true, 640, 800, false
    ));
    assert!(!should_demote_gamescope_window(
        false, false, false, None, false, false, true, 1, 1, false
    ));
    assert!(!should_demote_gamescope_window(
        false,
        false,
        false,
        Some(769),
        false,
        false,
        true,
        1280,
        800,
        false
    ));

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<XWindowAttributes>(), 136);
        assert_eq!(std::mem::offset_of!(XWindowAttributes, map_state), 92);
        assert_eq!(
            std::mem::offset_of!(XWindowAttributes, override_redirect),
            120
        );
    }
}
