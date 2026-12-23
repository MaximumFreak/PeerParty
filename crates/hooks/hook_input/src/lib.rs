//! Virtual and blocked input layer for the game process (XInput, DirectInput, Raw Input,
//! Win32 KBM, Windows.Gaming.Input, GameInput, direct HID, cursor, and audio filtering).

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use peerparty_hook_rt::host::{net, saves};
pub(crate) use peerparty_hook_rt::{log, log_gap, log_throttled, sys};

/// Cross-crate bridge wired by `peerparty_hook` for input callbacks not covered by
/// the shared `peerparty_hook_rt::host` traits.
#[derive(Clone, Copy)]
pub struct InputBridge {
    /// Sends an IPC message from the hook to the PeerParty host process.
    pub ipc_send: fn(peerparty_protocol::ipc::HookMsg),
    /// Installs overlapped I/O hooks and returns the count/result handle.
    pub overlapped_install: fn() -> usize,
    /// Returns whether recent HID input reports from the overlay are still fresh.
    pub overlay_hid_reports_fresh: fn() -> bool,
    /// Returns whether virtual controller input is temporarily held back by the overlay.
    pub overlay_pads_held_back: fn() -> bool,
    /// Returns whether the caller is currently executing inside the OS loader lock.
    pub watch_in_loader: fn() -> bool,
    /// Returns whether window focus is currently spoofed for the game.
    pub window_focus_spoofed: fn() -> bool,
    /// Returns the current game window handle (`HWND`), or `0` if none is tracked.
    pub window_game_window: fn() -> usize,
    /// Returns whether the game is currently running inside a split-screen pane.
    pub window_in_pane: fn() -> bool,
    /// Returns the virtualized viewport size `(width, height)` for split-screen mode, if set.
    pub window_virtual_size: fn() -> Option<(u32, u32)>,
}

pub(crate) mod ipc {
    pub(crate) use peerparty_hook_rt::host::ipc::enabled;
    use peerparty_protocol::ipc::HookMsg;

    pub(crate) fn send(msg: HookMsg) {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::InputBridge>() {
            (b.ipc_send)(msg);
        }
    }
}

pub(crate) mod overlapped {
    pub(crate) use peerparty_hook_rt::sys::win::Overlapped;

    pub(crate) fn install() -> usize {
        peerparty_hook_rt::host::bridge::<super::InputBridge>()
            .map_or(0, |b| (b.overlapped_install)())
    }
}

pub(crate) mod overlay {
    #[cfg(test)]
    use std::sync::atomic::{AtomicBool, Ordering};

    #[cfg(test)]
    static TEST_VISIBLE: AtomicBool = AtomicBool::new(false);

    pub(crate) fn hid_reports_fresh() -> bool {
        peerparty_hook_rt::host::bridge::<super::InputBridge>()
            .is_some_and(|b| (b.overlay_hid_reports_fresh)())
    }

    pub(crate) fn pads_held_back() -> bool {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::InputBridge>() {
            (b.overlay_pads_held_back)()
        } else {
            #[cfg(test)]
            {
                TEST_VISIBLE.load(Ordering::Relaxed)
            }
            #[cfg(not(test))]
            {
                false
            }
        }
    }

    pub(crate) fn visible() -> bool {
        #[cfg(test)]
        if peerparty_hook_rt::host::bridge::<super::InputBridge>().is_none() {
            return TEST_VISIBLE.load(Ordering::Relaxed);
        }
        peerparty_hook_rt::host::overlay::visible()
    }

    #[cfg(test)]
    pub(crate) fn test_turn() -> std::sync::MutexGuard<'static, ()> {
        static TURN: peerparty_base::sync::Mutex<()> = peerparty_base::sync::Mutex::new(());
        crate::sys::lock(&TURN)
    }

    #[cfg(test)]
    pub(crate) fn set_visible_for_test(on: bool) {
        TEST_VISIBLE.store(on, Ordering::Relaxed);
    }
}

pub(crate) mod watch {
    pub(crate) fn in_loader() -> bool {
        peerparty_hook_rt::host::bridge::<super::InputBridge>()
            .is_some_and(|b| (b.watch_in_loader)())
    }
}

pub(crate) mod window {
    pub(crate) fn focus_spoofed() -> bool {
        peerparty_hook_rt::host::bridge::<super::InputBridge>()
            .is_some_and(|b| (b.window_focus_spoofed)())
    }
    pub(crate) fn game_window() -> usize {
        peerparty_hook_rt::host::bridge::<super::InputBridge>()
            .map_or(0, |b| (b.window_game_window)())
    }
    pub(crate) fn in_pane() -> bool {
        peerparty_hook_rt::host::bridge::<super::InputBridge>()
            .is_some_and(|b| (b.window_in_pane)())
    }
    pub(crate) fn virtual_size() -> Option<(u32, u32)> {
        peerparty_hook_rt::host::bridge::<super::InputBridge>()
            .and_then(|b| (b.window_virtual_size)())
    }
}

mod input;

pub use input::{
    DeviceChange, FocusGainGuard, attach_shm, audio_loaded, audio_unfiltered,
    begin_synth_setcursor, compositor_hwnd, cursor_suppressed, devices_changed,
    end_synth_setcursor, hidden, init_from_env, install, log_summary, module_loaded,
    observe_thread_cursor, on_forwarded_mouse_move, opened_a, opened_w, refuse_open_a,
    refuse_open_w, reset_transient_state, set_overlay_hotkeys, should_suppress_key_msg,
    steam_input_held, steam_input_visible, suppress_focus_click_buttons,
};
pub use peerparty_hook_rt::host::{HostServices as InputHost, set_host};

pub mod hid {
    /// # Safety
    /// If non-null, `ol` and `n` must be valid pointers for the overlapped result.
    pub unsafe fn on_overlapped_result(
        h: usize,
        ol: *mut peerparty_hook_rt::sys::win::Overlapped,
        n: *mut u32,
        ok: bool,
    ) {
        // SAFETY: Caller guarantees `ol` and `n` are valid pointers (or null) for the overlapped result.
        unsafe { crate::input::hid::on_overlapped_result(h, ol, n, ok) };
    }
}

#[cfg(test)]
pub(crate) fn skip(why: &str) {
    if std::env::var("PPTEST_REQUIRE").is_ok_and(|v| v == "1") {
        panic!("required but skipped: {why}");
    }
    eprintln!("skipped: {why}");
}
