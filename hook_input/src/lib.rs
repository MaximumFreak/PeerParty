//! Virtual and blocked input layer for the game process (XInput, DirectInput, Raw Input,
//! Win32 KBM, Windows.Gaming.Input, GameInput, direct HID, cursor, and audio filtering).

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use peerparty_hook_rt::{log, log_gap, log_throttled, sys};

mod host;
pub(crate) use host::{ipc, net, overlapped, overlay, saves, watch, window};

mod input;

pub use host::{InputHost, set_host};
pub use input::{
    DeviceChange, FocusGainGuard, attach_shm, audio_loaded, audio_unfiltered,
    begin_synth_setcursor, compositor_hwnd, cursor_suppressed, devices_changed,
    end_synth_setcursor, hidden, init_from_env, install, log_summary, module_loaded,
    observe_thread_cursor, on_forwarded_mouse_move, opened_a, opened_w, refuse_open_a,
    refuse_open_w, reset_transient_state, set_overlay_hotkeys, should_suppress_key_msg,
    steam_input_held, steam_input_visible, suppress_focus_click_buttons,
};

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
