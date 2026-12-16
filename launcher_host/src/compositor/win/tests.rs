use std::sync::atomic::AtomicU64;

use windows_sys::Win32::Foundation::RECT;

use super::dwm::ThumbnailProperties;
use super::input::{pack, pressed, released, unpack};
use super::*;

#[test]
fn a_mouse_move_that_doesnt_move_is_left_out() {
    let last = AtomicU64::new(NO_CLICK);
    assert!(moved(&last, 1146, 816), "the first move moves");
    assert!(!moved(&last, 1146, 816), "Windows' move to where it is");
    assert!(moved(&last, 1147, 816));
    assert!(moved(&last, -3, 816), "a move left of the window");
    assert!(!moved(&last, -3, 816));
}

#[test]
fn the_thumbnail_properties_are_dwms() {
    assert_eq!(std::mem::size_of::<ThumbnailProperties>(), 45);
    assert_eq!(std::mem::offset_of!(ThumbnailProperties, opacity), 36);
    assert_eq!(std::mem::offset_of!(ThumbnailProperties, visible), 37);
    assert_eq!(
        std::mem::offset_of!(ThumbnailProperties, client_area_only),
        41
    );
    assert!(
        dwm().is_some(),
        "dwmapi.dll's thumbnail calls, from System32"
    );
}

#[test]
fn compositor_style_has_zero_border() {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: 3440,
        bottom: 1440,
    };
    assert_ne!(
        unsafe { AdjustWindowRectEx(&mut r, COMPOSITOR_STYLE, 0, WS_EX_APPWINDOW) },
        0
    );
    assert_eq!((r.left, r.top, r.right, r.bottom), (0, 0, 3440, 1440));
}

#[test]
fn clicks_pack_with_their_sign() {
    for (x, y) in [(0, 0), (1919, 1079), (-5, 7), (32767, -32768)] {
        assert_eq!(unpack(pack(x, y)), Some((x, y)));
    }
    assert_eq!(unpack(NO_CLICK), None);
}

/// A release is paired with its press: the same key, the same mouse button.
#[test]
fn presses_and_releases_pair_up() {
    let key = |msg, w| ForwardedInput::Key { msg, w, l: 0 };
    let mouse = |msg, w, down| ForwardedInput::Mouse {
        monitor: 0,
        msg,
        w,
        cx: 0,
        cy: 0,
        is_wheel: false,
        is_button_down: down,
    };
    assert_eq!(pressed(&key(WM_KEYDOWN, 0x57)), Some(Held::Key(0x57)));
    assert_eq!(released(&key(WM_KEYUP, 0x57)), Some(Held::Key(0x57)));
    assert_eq!(
        pressed(&key(WM_SYSKEYDOWN, 0x12)),
        released(&key(WM_SYSKEYUP, 0x12))
    );
    assert_eq!(pressed(&key(WM_CHAR, 0x61)), None);
    assert_eq!(released(&key(WM_KEYDOWN, 0x57)), None);
    assert_eq!(
        pressed(&mouse(WM_LBUTTONDOWN, 0, true)),
        released(&mouse(WM_LBUTTONUP, 0, false))
    );
    assert_eq!(
        pressed(&mouse(WM_RBUTTONDBLCLK, 0, false)),
        released(&mouse(WM_RBUTTONUP, 0, false)),
        "a double click presses too"
    );
    assert_ne!(
        pressed(&mouse(WM_XBUTTONDOWN, 1 << 16, true)),
        released(&mouse(WM_XBUTTONUP, 2 << 16, false)),
        "X1 isn't X2"
    );
    assert_eq!(pressed(&mouse(WM_MOUSEMOVE, 0, false)), None);
    assert_eq!(released(&mouse(WM_MOUSEMOVE, 0, false)), None);
}

#[test]
fn shell_cursor_is_isolated_per_window_data() {
    let mon0 = WindowData::new(0);
    let mon1 = WindowData::new(1);
    mon0.shell_cursor.store(2, Ordering::Relaxed); // Hand on Monitor 0
    assert_eq!(mon0.shell_cursor.load(Ordering::Relaxed), 2);
    assert_eq!(
        mon1.shell_cursor.load(Ordering::Relaxed),
        0,
        "Monitor 1 must not inherit Monitor 0's ShellUi cursor"
    );
}

#[test]
fn overlay_and_idle_pointer_hide_are_isolated_per_window_data() {
    let mon0 = WindowData::new(0);
    let mon1 = WindowData::new(1);
    mon0.overlay_owns_pointer.store(true, Ordering::Relaxed);
    mon0.idle_hide_pointer.store(true, Ordering::Relaxed);
    assert!(
        desired_cursor_at(std::ptr::null_mut(), Some(&mon0)).is_null(),
        "Monitor 0 hides cursor when its overlay owns pointer"
    );
    assert!(
        !desired_cursor_at(std::ptr::null_mut(), Some(&mon1)).is_null(),
        "Monitor 1 must keep its cursor visible"
    );
}

#[test]
fn compositor_registry_tracks_hwnd_monitor_pairs() {
    let h0 = 0xDEAD_0001usize;
    let h1 = 0xDEAD_0002usize;
    {
        let mut list = compositor_hwnds().lock();
        list.push((h0, 0));
        list.push((h1, 1));
    }
    assert!(is_peer_compositor(h0));
    assert!(is_peer_compositor(h1));
    assert!(!is_peer_compositor(0));
    assert_eq!(compositor_monitor(h0), Some(0));
    assert_eq!(compositor_monitor(h1), Some(1));
    assert_eq!(compositor_monitor(0), None);
    assert_eq!(compositor_monitor(0xDEAD_0003usize), None);
    {
        let mut list = compositor_hwnds().lock();
        list.retain(|&(h, _)| h != h0 && h != h1);
    }
    assert!(!is_peer_compositor(h0));
    assert_eq!(compositor_monitor(h0), None);
}

fn cursor_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[test]
fn deferred_cursor_queue_retains_active_and_drains_replaced() {
    let _guard = cursor_test_lock();
    let mut dropped = Vec::new();
    // 0 handles are ignored; active handle 0x1001 is retained while 0x1002 is destroyed.
    cursor::defer_and_drain_test_access(0, 0, |h| dropped.push(h));
    assert!(dropped.is_empty());

    cursor::defer_drop_game_cursor(0x1001);
    cursor::defer_and_drain_test_access(0x1002, 0x1001, |h| dropped.push(h));
    assert_eq!(dropped, vec![0x1002]);

    // Once the active cursor changes to 0x1003 (or 0), 0x1001 is drained cleanly.
    dropped.clear();
    cursor::defer_and_drain_test_access(0, 0x1003, |h| dropped.push(h));
    assert_eq!(dropped, vec![0x1001]);

    dropped.clear();
    cursor::defer_and_drain_test_access(0, 0, |h| dropped.push(h));
    assert!(dropped.is_empty());
}

#[test]
fn borrowed_window_defers_cursor_drop_on_reset_and_restores_direct_drop_after_unregister() {
    let _guard = cursor_test_lock();
    let fake_hwnd = 0xDEAD_BEEFusize as HWND;
    cursor::register_borrowed_window(fake_hwnd);
    assert!(cursor::has_borrowed_window());

    cursor::set_test_game_cursor(0x2001, 0x9001, 1);
    let mut destroyed = Vec::new();
    let mut posted = 0usize;
    cursor::reset_session_pointer_statics_with(|h| destroyed.push(h), || posted += 1);
    assert!(
        destroyed.is_empty(),
        "borrowed window active: must defer cursor drop to UI thread"
    );
    assert_eq!(
        posted, 1,
        "must notify borrowed HWND to drain deferred cursor"
    );

    let mut drained = Vec::new();
    cursor::defer_and_drain_test_access(0, 0, |h| drained.push(h));
    assert_eq!(drained, vec![0x2001]);

    cursor::unregister_borrowed_window(fake_hwnd);
    assert!(!cursor::has_borrowed_window());

    cursor::set_test_game_cursor(0x2002, 0x9002, 2);
    destroyed.clear();
    cursor::reset_session_pointer_statics_with(|h| destroyed.push(h), || posted += 1);
    assert_eq!(
        destroyed,
        vec![0x2002],
        "no borrowed window: drops directly"
    );
    assert_eq!(posted, 1);
}
