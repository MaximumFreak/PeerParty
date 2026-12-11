//! Host callbacks wired by `peerparty_hook` so `peerparty_hook_input` has no upward
//! dependency on `window`, `ipc`, `net`, `overlay`, `overlapped`, `saves`, or `watch`.

use std::sync::OnceLock;

use peerparty_protocol::ipc::HookMsg;

/// Callbacks supplied by the host `hook` crate during `watch::init`.
pub struct InputHost {
    pub ipc_enabled: fn() -> bool,
    pub ipc_send: fn(HookMsg),
    pub net_skip: fn(&str) -> bool,
    pub overlapped_install: fn() -> usize,
    pub overlay_hid_reports_fresh: fn() -> bool,
    pub overlay_pads_held_back: fn() -> bool,
    pub overlay_visible: fn() -> bool,
    pub saves_arm_now: fn(),
    pub watch_in_loader: fn() -> bool,
    pub window_focus_spoofed: fn() -> bool,
    pub window_game_window: fn() -> usize,
    pub window_in_pane: fn() -> bool,
    pub window_virtual_size: fn() -> Option<(u32, u32)>,
}

static HOST: OnceLock<InputHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks.
pub fn set_host(host: InputHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static InputHost> {
    HOST.get()
}

pub(crate) mod ipc {
    use super::host;
    use peerparty_protocol::ipc::HookMsg;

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

pub(crate) mod overlapped {
    use super::host;
    pub(crate) use peerparty_hook_rt::sys::win::Overlapped;

    pub(crate) fn install() -> usize {
        host().map_or(0, |h| (h.overlapped_install)())
    }
}

pub(crate) mod overlay {
    use super::host;
    #[cfg(test)]
    use std::sync::atomic::{AtomicBool, Ordering};

    #[cfg(test)]
    static TEST_VISIBLE: AtomicBool = AtomicBool::new(false);

    pub(crate) fn hid_reports_fresh() -> bool {
        host().is_some_and(|h| (h.overlay_hid_reports_fresh)())
    }

    pub(crate) fn pads_held_back() -> bool {
        if let Some(h) = host() {
            (h.overlay_pads_held_back)()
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
        if let Some(h) = host() {
            (h.overlay_visible)()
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

    #[cfg(test)]
    pub(crate) fn test_turn() -> std::sync::MutexGuard<'static, ()> {
        static TURN: peerparty_core::sync::Mutex<()> = peerparty_core::sync::Mutex::new(());
        crate::sys::lock(&TURN)
    }

    #[cfg(test)]
    pub(crate) fn set_visible_for_test(on: bool) {
        TEST_VISIBLE.store(on, Ordering::Relaxed);
    }
}

pub(crate) mod saves {
    use super::host;

    pub(crate) fn arm_now() {
        if let Some(h) = host() {
            (h.saves_arm_now)();
        }
    }
}

pub(crate) mod watch {
    use super::host;

    pub(crate) fn in_loader() -> bool {
        host().is_some_and(|h| (h.watch_in_loader)())
    }
}

pub(crate) mod window {
    use super::host;

    pub(crate) fn focus_spoofed() -> bool {
        host().is_some_and(|h| (h.window_focus_spoofed)())
    }
    pub(crate) fn game_window() -> usize {
        host().map_or(0, |h| (h.window_game_window)())
    }
    pub(crate) fn in_pane() -> bool {
        host().is_some_and(|h| (h.window_in_pane)())
    }
    pub(crate) fn virtual_size() -> Option<(u32, u32)> {
        host().and_then(|h| (h.window_virtual_size)())
    }
}
