//! The Windows and hooking plumbing every layer shares: no SDK knowledge here.
//!
//! - detour.rs: arming one retour detour into its slot (`arm`, `arm_at`, `hook_one`, `DetourSlot`).
//! - hook.rs: the generic logging hooks on every export, and the process-wide hook lock.
//! - lock_order.rs: debug/test-checked lock-hierarchy and reentrancy tracker.
//! - pe.rs: a module's export table, read from memory.
//! - read.rs: safe reads of pointers a game hands over (strings, bytes).
//! - scan.rs: finding a function in a module by its bytes (a pattern with wildcards).
//! - win.rs: wide strings, module and export lookups, memory queries, `LastErrorGuard`.
//! - com.rs: GUIDs and calls through a COM vtable.
//! - vtable.rs: C++ stand-in objects: `vmethod!` and the slot-forwarding stubs.
//! - wine.rs: whether the game runs under Wine / Proton.

pub mod com;
pub mod detour;
pub mod ffi;
pub mod hook;
#[cfg(target_os = "linux")]
pub(crate) mod linux_mem;
pub mod lock_order;
pub mod pe;
pub mod read;
pub mod scan;
pub mod vtable;
pub mod win;
pub mod wine;

use peerparty_core::sync::{Mutex, MutexGuard, traced};
#[cfg(windows)]
use std::sync::OnceLock;

#[cfg(windows)]
struct LoaderHooks {
    starting: fn() -> bool,
    in_loader: fn() -> bool,
}

#[cfg(windows)]
static LOADER_HOOKS: OnceLock<LoaderHooks> = OnceLock::new();

/// Registers callbacks from the host `hook` crate for loader-lock state checks.
///
/// Only the first registration takes effect; subsequent calls are ignored with a warning log.
pub fn set_loader_hooks(starting: fn() -> bool, in_loader: fn() -> bool) {
    #[cfg(windows)]
    {
        if LOADER_HOOKS
            .set(LoaderHooks {
                starting,
                in_loader,
            })
            .is_err()
        {
            crate::log!(
                "warning: hook_rt::sys::set_loader_hooks called more than once; ignoring duplicate"
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (starting, in_loader);
    }
}

#[cfg(windows)]
pub(crate) fn watch_starting() -> bool {
    LOADER_HOOKS.get().is_some_and(|h| (h.starting)())
}

#[cfg(windows)]
pub(crate) fn watch_in_loader() -> bool {
    LOADER_HOOKS.get().is_some_and(|h| (h.in_loader)())
}

/// Non-poisoning mutexes accepted by [`lock`].
pub trait Lockable {
    /// Guard type returned when the lock is acquired.
    type Guard<'a>
    where
        Self: 'a;

    /// Acquires the lock without propagating mutex poisoning.
    #[track_caller]
    fn lock_nonpoison(&self) -> Self::Guard<'_>;
}

impl<T: ?Sized> Lockable for Mutex<T> {
    type Guard<'a>
        = MutexGuard<'a, T>
    where
        T: 'a;

    #[track_caller]
    fn lock_nonpoison(&self) -> Self::Guard<'_> {
        self.lock()
    }
}

impl<T> Lockable for traced::Mutex<T> {
    type Guard<'a>
        = traced::MutexGuard<'a, T>
    where
        T: 'a;

    #[track_caller]
    fn lock_nonpoison(&self) -> Self::Guard<'_> {
        self.lock()
    }
}

impl<L: Lockable> Lockable for std::sync::LazyLock<L> {
    type Guard<'a>
        = L::Guard<'a>
    where
        L: 'a;

    #[track_caller]
    fn lock_nonpoison(&self) -> Self::Guard<'_> {
        (**self).lock_nonpoison()
    }
}

impl<L: Lockable + ?Sized> Lockable for std::sync::Arc<L> {
    type Guard<'a>
        = L::Guard<'a>
    where
        L: 'a;

    #[track_caller]
    fn lock_nonpoison(&self) -> Self::Guard<'_> {
        (**self).lock_nonpoison()
    }
}

/// Locks `m`, whatever happened to the last holder. Detours and SDK callbacks run on
/// the game's threads, where a panic can't unwind (it would end the game): a lock some
/// other thread poisoned by panicking mid-update is taken as it is, rather than turning
/// every later call through that hook into another panic.
#[track_caller]
pub fn lock<L: Lockable + ?Sized>(m: &L) -> L::Guard<'_> {
    m.lock_nonpoison()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_poisoned_lock_is_still_taken() {
        static M: peerparty_core::sync::Mutex<u32> = peerparty_core::sync::Mutex::new(1);
        let _ = std::thread::spawn(|| {
            let _g = M.lock();
            panic!("poisons it");
        })
        .join();
        *super::lock(&M) += 1;
        assert_eq!(*super::lock(&M), 2);
    }
}
