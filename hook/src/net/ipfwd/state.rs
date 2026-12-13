use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use peerparty_core::fwd::Forwarder;
use peerparty_core::sync::traced::Mutex;

fn init_local_ports() -> Mutex<HashMap<usize, u16>> {
    Mutex::new("net.ipfwd.local_ports", HashMap::new())
}

/// Consolidated runtime state for the typed-IP forwarder and per-socket local port cache.
///
/// Lock discipline:
/// - `local_ports` is a leaf mutex (`net.ipfwd.local_ports`); never acquire it while holding
///   `PendingState` locks, and never call into WinSock while holding it.
/// - `fwd` is write-once (`OnceLock`) after the starter thread finishes; `starting` is a
///   relaxed flag used only by `forwarder_soon` to bound wait time for early stand-in traffic.
pub(super) struct IpfwdState {
    fwd: OnceLock<Arc<Forwarder>>,
    /// The forwarder's start is under way (its thread is running).
    starting: AtomicBool,
    /// Cached `socket -> local_port` map so `local_port()` avoids calling `getsockname()`
    /// on every outbound UDP packet. Only non-zero ports are cached, and entries are removed
    /// on `closesocket` (either via `detour_closesocket` here or `vlan::hooks::detour_closesocket`).
    local_ports: LazyLock<Mutex<HashMap<usize, u16>>>,
}

impl IpfwdState {
    pub(super) const fn new() -> Self {
        Self {
            fwd: OnceLock::new(),
            starting: AtomicBool::new(false),
            local_ports: LazyLock::new(init_local_ports),
        }
    }

    pub(super) fn fwd(&'static self) -> Option<&'static Arc<Forwarder>> {
        self.fwd.get()
    }

    pub(super) fn set_fwd(&self, f: Arc<Forwarder>) -> Result<(), Arc<Forwarder>> {
        self.fwd.set(f)
    }

    pub(super) fn set_starting(&self, v: bool) {
        self.starting.store(v, Ordering::Relaxed);
    }

    /// The forwarder, for traffic to a stand-in address. It starts on a thread of its own
    /// once the hooks are in (never inside a hooked call), so a game quick enough to reach a
    /// stand-in first waits for it a moment (up to FWD_WAIT) instead of sending into
    /// nowhere. Only traffic to a stand-in waits, and only once the hooks are armed.
    pub(super) fn forwarder_soon(&'static self) -> Option<&'static Arc<Forwarder>> {
        const FWD_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
        if let Some(f) = self.fwd.get() {
            return Some(f);
        }
        if !self.starting.load(Ordering::Relaxed) {
            return None;
        }
        let until = std::time::Instant::now() + FWD_WAIT;
        while std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
            if let Some(f) = self.fwd.get() {
                return Some(f);
            }
        }
        None
    }

    pub(super) fn note_local_port(&self, s: usize, port: u16) {
        if port != 0 {
            let mut m = crate::sys::lock(&self.local_ports);
            if m.len() >= 4096 && !m.contains_key(&s) {
                m.clear();
            }
            m.insert(s, port);
        }
    }

    pub(super) fn forget_local_port(&self, s: usize) {
        crate::sys::lock(&self.local_ports).remove(&s);
    }

    pub(super) fn cached_local_port(&self, s: usize) -> Option<u16> {
        crate::sys::lock(&self.local_ports).get(&s).copied()
    }

    #[cfg(test)]
    pub(super) fn reset(&self) {
        self.starting.store(false, Ordering::Relaxed);
        crate::sys::lock(&self.local_ports).clear();
    }
}

pub(super) static STATE: IpfwdState = IpfwdState::new();
