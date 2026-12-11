//! Host callbacks wired by `peerparty_hook` so `peerparty_hook_video` has no upward
//! dependency on `window`, `ipc`, `net`, `input`, or `saves`.

use std::sync::OnceLock;

use peerparty_protocol::ipc::HookMsg;

/// Callbacks supplied by the host `hook` crate during `watch::init`.
pub struct VideoHost {
    pub compositor_capture: fn() -> bool,
    pub game_window: fn() -> usize,
    pub in_pane: fn() -> bool,
    pub log_mouse: fn(),
    pub modes_for_caller: fn() -> Option<(u32, u32)>,
    pub monitor_device_name: fn(isize) -> Option<[u8; 32]>,
    pub note_game_window: fn(usize),
    pub pane_monitor: fn() -> Option<isize>,
    pub screen_for_caller: fn() -> Option<(u32, u32)>,
    pub sync_window_size: fn(),
    pub virtual_size: fn() -> Option<(u32, u32)>,
    pub wants_hooks: fn() -> bool,
    pub ipc_connected: fn() -> bool,
    pub ipc_enabled: fn() -> bool,
    pub ipc_send: fn(HookMsg),
    pub net_skip: fn(&str) -> bool,
    pub input_log_summary: fn(),
    pub saves_note_frames: fn(u32, u32),
}

static HOST: OnceLock<VideoHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks.
pub fn set_host(host: VideoHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static VideoHost> {
    HOST.get()
}

pub(crate) mod window {
    use super::host;

    pub(crate) fn compositor_capture() -> bool {
        host().is_some_and(|h| (h.compositor_capture)())
    }
    pub(crate) fn game_window() -> usize {
        host().map_or(0, |h| (h.game_window)())
    }
    pub(crate) fn in_pane() -> bool {
        host().is_some_and(|h| (h.in_pane)())
    }
    pub(crate) fn log_mouse() {
        if let Some(h) = host() {
            (h.log_mouse)();
        }
    }
    pub(crate) fn modes_for_caller() -> Option<(u32, u32)> {
        host().and_then(|h| (h.modes_for_caller)())
    }
    pub(crate) fn monitor_device_name(mon: isize) -> Option<[u8; 32]> {
        host().and_then(|h| (h.monitor_device_name)(mon))
    }
    pub(crate) fn note_game_window(hwnd: usize) {
        if let Some(h) = host() {
            (h.note_game_window)(hwnd);
        }
    }
    pub(crate) fn pane_monitor() -> Option<isize> {
        host().and_then(|h| (h.pane_monitor)())
    }
    pub(crate) fn screen_for_caller() -> Option<(u32, u32)> {
        host().and_then(|h| (h.screen_for_caller)())
    }
    pub(crate) fn sync_window_size() {
        if let Some(h) = host() {
            (h.sync_window_size)();
        }
    }
    pub(crate) fn virtual_size() -> Option<(u32, u32)> {
        host().and_then(|h| (h.virtual_size)())
    }
    pub(crate) fn wants_hooks() -> bool {
        host().is_some_and(|h| (h.wants_hooks)())
    }
}

pub(crate) mod ipc {
    use super::host;
    use peerparty_protocol::ipc::HookMsg;

    pub(crate) fn connected() -> bool {
        host().is_some_and(|h| (h.ipc_connected)())
    }
    pub(crate) fn enabled() -> bool {
        host().is_some_and(|h| (h.ipc_enabled)())
    }
    pub(crate) fn send(msg: HookMsg) {
        if let Some(h) = host() {
            (h.ipc_send)(msg);
        }
    }
}

pub(crate) mod net {
    use super::host;

    pub(crate) fn skip(layer: &str) -> bool {
        host().is_some_and(|h| (h.net_skip)(layer))
    }
}

pub(crate) mod input {
    use super::host;

    pub(crate) fn log_summary() {
        if let Some(h) = host() {
            (h.input_log_summary)();
        }
    }
}

pub(crate) mod saves {
    pub(crate) mod screen_learn {
        use super::super::host;

        pub(crate) fn note_frames(w: u32, h: u32) {
            if let Some(h_cb) = host() {
                (h_cb.saves_note_frames)(w, h);
            }
        }
    }
}
