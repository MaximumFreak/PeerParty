use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use peerparty_core::fwd::Forwarder;
use peerparty_core::sync::{Condvar, RwLock, traced::Mutex};

/// Consolidated runtime state for the typed-IP forwarder and per-socket local port cache.
///
/// Lock discipline:
/// - `local_ports` is a leaf `RwLock`; never acquire it while holding `PendingState` locks,
///   and never call into WinSock while holding it.
/// - `ready_lock` / `ready_cv` is an independent leaf wait pair used only by `forwarder_soon`,
///   `set_fwd`, and `set_starting` so waiters wake immediately without sleep polling.
/// - `fwd` is write-once (`OnceLock`) after the starter thread finishes; `starting` is an
///   atomic flag paired with `ready_cv` notifications.
pub(super) struct IpfwdState {
    fwd: OnceLock<Arc<Forwarder>>,
    /// The forwarder's start is under way (its thread is running).
    starting: AtomicBool,
    ready_lock: Mutex<()>,
    ready_cv: Condvar,
    /// Cached `socket -> local_port` map so `local_port()` avoids calling `getsockname()`
    /// on every outbound UDP packet. Only non-zero ports are cached, and entries are removed
    /// on `closesocket` (either via `detour_closesocket` here or `vlan::hooks::detour_closesocket`).
    local_ports: LazyLock<RwLock<HashMap<usize, u16>>>,
    /// Cached `socket -> is_datagram` map so `is_datagram()` avoids repeated
    /// `getsockopt(SO_TYPE)` syscalls on connect/send hot paths.
    is_datagram: LazyLock<RwLock<HashMap<usize, bool>>>,
}

impl IpfwdState {
    pub(super) const fn new() -> Self {
        Self {
            fwd: OnceLock::new(),
            starting: AtomicBool::new(false),
            ready_lock: Mutex::new("net.ipfwd.ready", ()),
            ready_cv: Condvar::new(),
            local_ports: LazyLock::new(RwLock::default),
            is_datagram: LazyLock::new(RwLock::default),
        }
    }

    pub(super) fn fwd(&'static self) -> Option<&'static Arc<Forwarder>> {
        self.fwd.get()
    }

    pub(super) fn set_fwd(&self, f: Arc<Forwarder>) -> Result<(), Arc<Forwarder>> {
        let res = self.fwd.set(f);
        if res.is_ok() {
            let _g = self.ready_lock.lock();
            self.ready_cv.notify_all();
        }
        res
    }

    pub(super) fn set_starting(&self, v: bool) {
        let _g = self.ready_lock.lock();
        self.starting.store(v, Ordering::Release);
        if !v {
            self.ready_cv.notify_all();
        }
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
        if !self.starting.load(Ordering::Acquire) {
            return None;
        }
        let deadline = std::time::Instant::now() + FWD_WAIT;
        let mut guard = self.ready_lock.lock();
        loop {
            if let Some(f) = self.fwd.get() {
                return Some(f);
            }
            if !self.starting.load(Ordering::Acquire) {
                return None;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return self.fwd.get();
            }
            let (g, timed_out) = guard.wait_timeout_while(&self.ready_cv, remaining, |_| {
                self.fwd.get().is_none() && self.starting.load(Ordering::Acquire)
            });
            guard = g;
            if let Some(f) = self.fwd.get() {
                return Some(f);
            }
            if timed_out.timed_out() || !self.starting.load(Ordering::Acquire) {
                return None;
            }
        }
    }

    pub(super) fn note_local_port(&self, s: usize, port: u16) {
        if port != 0 {
            let mut m = self.local_ports.write();
            if m.len() >= 4096 && !m.contains_key(&s) {
                // Evict one existing entry instead of wiping all cached socket ports.
                if let Some(&victim) = m.keys().next() {
                    m.remove(&victim);
                }
            }
            m.insert(s, port);
        }
    }

    pub(super) fn forget_local_port(&self, s: usize) {
        self.local_ports.write().remove(&s);
        self.is_datagram.write().remove(&s);
    }

    pub(super) fn cached_local_port(&self, s: usize) -> Option<u16> {
        self.local_ports.read().get(&s).copied()
    }

    pub(super) fn note_is_datagram(&self, s: usize, udp: bool) {
        let mut m = self.is_datagram.write();
        if m.len() >= 4096
            && !m.contains_key(&s)
            && let Some(&victim) = m.keys().next()
        {
            m.remove(&victim);
        }
        m.insert(s, udp);
    }

    pub(super) fn cached_is_datagram(&self, s: usize) -> Option<bool> {
        self.is_datagram.read().get(&s).copied()
    }

    #[cfg(test)]
    pub(super) fn reset(&self) {
        self.set_starting(false);
        self.local_ports.write().clear();
        self.is_datagram.write().clear();
    }
}

pub(super) static STATE: IpfwdState = IpfwdState::new();

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn forwarder_soon_wakes_immediately_when_starting_clears() {
        static LOCAL: IpfwdState = IpfwdState::new();
        LOCAL.reset();
        LOCAL.set_starting(true);
        let started = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(20));
                LOCAL.set_starting(false);
            });
            assert!(LOCAL.forwarder_soon().is_none());
        });
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "forwarder_soon should wake on condvar instead of waiting full timeout"
        );
        LOCAL.note_local_port(0x1234, 7777);
        assert_eq!(LOCAL.cached_local_port(0x1234), Some(7777));
        LOCAL.reset();
        assert_eq!(LOCAL.cached_local_port(0x1234), None);
    }

    #[test]
    fn note_local_port_evicts_single_entry_at_capacity() {
        static LOCAL: IpfwdState = IpfwdState::new();
        LOCAL.reset();
        for s in 1..=4096usize {
            LOCAL.note_local_port(s, 1000 + (s as u16 % 50000));
        }
        assert_eq!(LOCAL.local_ports.read().len(), 4096);
        LOCAL.note_local_port(9999, 7777);
        let len = LOCAL.local_ports.read().len();
        assert_eq!(len, 4096, "capacity should remain capped at 4096");
        assert_eq!(LOCAL.cached_local_port(9999), Some(7777));
        LOCAL.reset();
    }
}
