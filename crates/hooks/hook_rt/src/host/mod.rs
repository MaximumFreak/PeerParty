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

pub use facade::{
    child, https, hub, invite, ipc, modes, net, overlay, saves, screen_prefs, swap, watch,
};
#[cfg(any(test, feature = "test-util"))]
pub use noop::NoopHost;
pub use traits::{
    BridgeHost, ConfigHost, Host, HostServices, HttpsHost, HubHost, InviteHost, IpcHost, NetHost,
    NetIpfwdHost, NetVlanHost, OverlayHost, ProcessHost, SavesHost, TlsConn,
};
pub use types::{HostRpcError, InviteDecision, Request, Waits};

static HOST: OnceLock<&'static dyn Host> = OnceLock::new();

#[cfg(any(test, feature = "test-util"))]
std::thread_local! {
    static TEST_HOST: std::cell::Cell<Option<Option<&'static dyn Host>>> =
        const { std::cell::Cell::new(None) };
}

/// Registers the host `hook` crate's capability implementation. Safe to call more than once.
pub fn set_host(host: &'static dyn Host) {
    let _ = HOST.set(host);
}

/// Looks up a typed cross-SDK bridge extension registered by the active host.
///
/// Consumer crates define their own narrow bridge struct and look it up here so
/// `hook_rt` stays free of individual SDK names and types.
#[inline]
pub fn bridge<T: Send + Sync + 'static>() -> Option<&'static T> {
    let h = host()?;
    let type_id = std::any::TypeId::of::<T>();
    match h.bridge(type_id) {
        Some(ext) => ext.downcast_ref::<T>(),
        None => {
            #[cfg(not(test))]
            if !h.is_noop() {
                warn_missing_bridge::<T>(type_id);
            }
            None
        }
    }
}

#[cfg(not(test))]
#[cold]
fn warn_missing_bridge<T: 'static>(type_id: std::any::TypeId) {
    use std::any::TypeId;
    use std::collections::HashSet;
    use std::sync::Mutex;

    static SEEN: OnceLock<Mutex<HashSet<TypeId>>> = OnceLock::new();
    let first = SEEN
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .is_ok_and(|mut set| set.insert(type_id));
    if first {
        crate::log!(
            "warn: host bridge missing for {} (check BridgeHost impl)",
            std::any::type_name::<T>()
        );
    }
}

/// RAII guard that overrides the active host on the current thread for the duration
/// of a test, restoring the previous override (or global `OnceLock` fallback) on drop,
/// including across panics.
#[cfg(any(test, feature = "test-util"))]
pub struct TestHostGuard {
    prev: Option<Option<&'static dyn Host>>,
    _not_send: std::marker::PhantomData<*const ()>,
}

#[cfg(any(test, feature = "test-util"))]
impl Drop for TestHostGuard {
    fn drop(&mut self) {
        let _ = TEST_HOST.try_with(|slot| slot.set(self.prev));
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
    TestHostGuard {
        prev,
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
    TestHostGuard {
        prev,
        _not_send: std::marker::PhantomData,
    }
}

#[inline]
pub(crate) fn host() -> Option<&'static dyn Host> {
    #[cfg(any(test, feature = "test-util"))]
    if let Some(override_host) = TEST_HOST.try_with(std::cell::Cell::get).ok().flatten() {
        return override_host;
    }
    HOST.get().copied()
}
