//! Virtual and blocked input layer for the game process (XInput, DirectInput, Raw Input,
//! Win32 KBM, Windows.Gaming.Input, GameInput, direct HID, cursor, and audio filtering).

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::host::{net, saves};
pub(crate) use peerparty_hook_rt::{log, log_gap, log_throttled, sys};

pub(crate) mod ipc {
    pub(crate) use peerparty_hook_rt::host::ipc::{enabled, send};
}

pub(crate) mod overlapped {
    pub(crate) use peerparty_hook_rt::host::overlapped::install;
    pub(crate) use peerparty_hook_rt::sys::win::Overlapped;
}

pub(crate) mod overlay {
    #[cfg(test)]
    use std::sync::atomic::{AtomicBool, Ordering};

    #[cfg(test)]
    static TEST_VISIBLE: AtomicBool = AtomicBool::new(false);

    pub(crate) use peerparty_hook_rt::host::overlay::hid_reports_fresh;

    pub(crate) fn pads_held_back() -> bool {
        if peerparty_hook_rt::host::has_host() {
            peerparty_hook_rt::host::overlay::pads_held_back()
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
        if !peerparty_hook_rt::host::has_host() {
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
    pub(crate) use peerparty_hook_rt::host::watch::in_loader;
}

pub(crate) mod window {
    pub(crate) use peerparty_hook_rt::host::window::{
        focus_spoofed, game_window, in_pane, virtual_size,
    };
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

/// Direct HID overlapped I/O callback bridge.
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
pub(crate) use peerparty_hook_rt::skip_test as skip;
