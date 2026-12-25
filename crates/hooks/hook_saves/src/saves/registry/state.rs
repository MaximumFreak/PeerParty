//! Shared process-global state and constants for `saves::registry`.
//!
//! Leaf module: `registry` and `registry::seed` depend downward on `state` rather than
//! forming a circular dependency.

use peerparty_core::sync::traced::Mutex;
use std::collections::HashSet;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// `HKEY_CURRENT_USER`, as a handle value (sign-extended, as Windows defines it).
pub(super) const HKCU: isize = 0x8000_0001u32 as i32 as isize;

fn init_software() -> Mutex<HashSet<isize>> {
    Mutex::new("saves.registry.software", HashSet::new())
}

fn init_told_passthrough() -> Mutex<HashSet<String>> {
    Mutex::new("saves.registry.told", HashSet::new())
}

/// Process-global registry hook arming, `HKCU\Software` handle tracking, and log-once state.
///
/// # Lock ordering
/// `software` and `told_passthrough` are independent leaf locks, never nested with each
/// other or held across Win32 registry calls. `software_len` is a lock-free fast-path
/// counter paired with `software`; `told` and `armed` are lock-free atomics. TLS `BUSY`
/// guards re-entrancy on hooked registry APIs.
pub(super) struct RegistryState {
    /// Handles the game holds to `HKCU\Software` itself: a key opened under one is a path
    /// under `Software`.
    pub(super) software: LazyLock<Mutex<HashSet<isize>>>,
    /// How many: none nearly always, and then every RegCloseKey and every open under some
    /// other key passes without the lock.
    pub(super) software_len: AtomicUsize,
    pub(super) told: AtomicBool,
    pub(super) armed: AtomicBool,
    pub(super) told_passthrough: LazyLock<Mutex<HashSet<String>>>,
}

impl RegistryState {
    const fn new() -> Self {
        Self {
            software: LazyLock::new(init_software),
            software_len: AtomicUsize::new(0),
            told: AtomicBool::new(false),
            armed: AtomicBool::new(false),
            told_passthrough: LazyLock::new(init_told_passthrough),
        }
    }
}

pub(super) static STATE: RegistryState = RegistryState::new();

thread_local! {
    pub(super) static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
