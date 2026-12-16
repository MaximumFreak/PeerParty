//! Unified host-crate capability bridge wired once by `peerparty_hook` at initialization time.
//!
//! Keeps the extracted `peerparty_hook_*` SDK crates decoupled from `hook`'s internal
//! modules (networking, HTTPS server, hub, invites, IPC, overlay, saves, import-swap,
//! windowing, and cross-SDK bridges) via capability-scoped traits implemented by a
//! zero-sized host adapter in `peerparty_hook`, while exposing a flat free-function
//! facade so SDK crates stay concise and conflict-free.

mod facade;
#[cfg(any(test, feature = "test-util"))]
mod noop;
mod traits;
mod types;

#[cfg(test)]
mod tests;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub use facade::{
    child, curl, demonware, eos, gfwl, https, hub, invite, ipc, modes, net, overlay, playfab,
    saves, screen_prefs, steam, swap, ugs, watch, xboxlive,
};
#[cfg(any(test, feature = "test-util"))]
pub use noop::NoopHost;
pub use traits::{
    BridgeHost, ConfigHost, Host, HostServices, HttpsHost, HubHost, InviteHost, IpcHost, NetHost,
    NetIpfwdHost, NetVlanHost, OverlayHost, ProcessHost, SavesHost, TlsConn,
};
pub use types::{InviteDecision, Request, Waits};

static HOST: OnceLock<&'static dyn Host> = OnceLock::new();
static FALLBACK_XUID: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "test-util"))]
std::thread_local! {
    static TEST_HOST: std::cell::Cell<Option<Option<&'static dyn Host>>> =
        const { std::cell::Cell::new(None) };
    static TEST_FALLBACK_XUID: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// Registers the host `hook` crate's capability implementation. Safe to call more than once.
pub fn set_host(host: &'static dyn Host) {
    let _ = HOST.set(host);
}

/// RAII guard that overrides the active host on the current thread for the duration
/// of a test, restoring the previous override (or global `OnceLock` fallback) on drop,
/// including across panics.
#[cfg(any(test, feature = "test-util"))]
pub struct TestHostGuard {
    prev: Option<Option<&'static dyn Host>>,
    prev_fallback_xuid: Option<u64>,
    _not_send: std::marker::PhantomData<*const ()>,
}

#[cfg(any(test, feature = "test-util"))]
impl Drop for TestHostGuard {
    fn drop(&mut self) {
        let _ = TEST_HOST.try_with(|slot| slot.set(self.prev));
        let _ = TEST_FALLBACK_XUID.try_with(|slot| slot.set(self.prev_fallback_xuid));
    }
}

/// Scopes a temporary host implementation to the current thread without mutating
/// the process-wide `OnceLock`. Nested guards stack and restore in LIFO order.
#[cfg(any(test, feature = "test-util"))]
#[must_use = "dropping the guard immediately restores the previous host"]
pub fn with_test_host(host: &'static dyn Host) -> TestHostGuard {
    let prev = TEST_HOST
        .try_with(|slot| slot.replace(Some(Some(host))))
        .ok()
        .flatten();
    let prev_fallback_xuid = TEST_FALLBACK_XUID
        .try_with(|slot| slot.replace(Some(0)))
        .ok()
        .flatten();
    TestHostGuard {
        prev,
        prev_fallback_xuid,
        _not_send: std::marker::PhantomData,
    }
}

/// Scopes an explicitly unregistered (`None`) host to the current thread so fallback
/// paths can be tested even if `set_host` was called elsewhere in the process.
#[cfg(any(test, feature = "test-util"))]
#[must_use = "dropping the guard immediately restores the previous host"]
pub fn without_test_host() -> TestHostGuard {
    let prev = TEST_HOST
        .try_with(|slot| slot.replace(Some(None)))
        .ok()
        .flatten();
    let prev_fallback_xuid = TEST_FALLBACK_XUID
        .try_with(|slot| slot.replace(Some(0)))
        .ok()
        .flatten();
    TestHostGuard {
        prev,
        prev_fallback_xuid,
        _not_send: std::marker::PhantomData,
    }
}

#[inline]
pub(crate) fn fallback_xuid_learn(xuid: u64) {
    if xuid == 0 {
        return;
    }
    #[cfg(any(test, feature = "test-util"))]
    if TEST_FALLBACK_XUID
        .try_with(|slot| {
            if slot.get().is_some() {
                slot.set(Some(xuid));
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
    {
        return;
    }
    FALLBACK_XUID.store(xuid, Ordering::Relaxed);
}

#[inline]
pub(crate) fn fallback_xuid_get() -> Option<u64> {
    #[cfg(any(test, feature = "test-util"))]
    if let Some(v) = TEST_FALLBACK_XUID
        .try_with(std::cell::Cell::get)
        .ok()
        .flatten()
    {
        return (v != 0).then_some(v);
    }
    let v = FALLBACK_XUID.load(Ordering::Relaxed);
    (v != 0).then_some(v)
}

#[inline]
pub(crate) fn host() -> Option<&'static dyn Host> {
    #[cfg(any(test, feature = "test-util"))]
    if let Some(override_host) = TEST_HOST.try_with(std::cell::Cell::get).ok().flatten() {
        return override_host;
    }
    HOST.get().copied()
}
