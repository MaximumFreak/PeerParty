//! Debug/test-checked lock-hierarchy and reentrancy tracker for the injected hook.
//!
//! Every tracked lock belongs to a strict [`LockLevel`] rank. Acquiring a lock whose
//! rank is less than or equal to any lock already held by the current thread panics in
//! debug and test builds (`#[cfg(any(debug_assertions, test))]`), catching both
//! lock-order inversions and non-reentrant self-deadlocks before the underlying mutex
//! blocks. [`assert_no_locks_held`] enforces that detour arming, OS/loader calls, and
//! COM callouts never run while holding internal hook locks.
//!
//! In release builds (`#[cfg(not(any(debug_assertions, test)))]`), every type and check
//! in this module compiles down to a zero-sized no-op.

use std::ops::{Deref, DerefMut};

use crate::sys::Lockable;

/// Strict lock acquisition hierarchy for injected hook subsystems.
///
/// Locks must be acquired in strictly ascending rank order (`a < b`). Re-acquiring
/// the same rank on the same thread is also rejected as reentrancy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LockLevel {
    /// Process-wide detour/IAT patching and thread-freeze lock (`hook::hook_lock`).
    DetourRegistry = 1,
    /// Executable stub allocation arena (`hook::STATE.arena`).
    HookArena = 2,
    /// Swap-logged export stub table (`hook::STATE.swapped`).
    SwappedTable = 3,
    /// Video and input subsystem locks (`hook_video`, `hook_input`).
    VideoInput = 4,
    /// SDK stand-in and networking state locks.
    SdkState = 5,
}

impl LockLevel {
    /// Numeric rank in the lock hierarchy (smaller locks are acquired first).
    #[inline]
    pub const fn rank(self) -> u8 {
        self as u8
    }

    /// Human-readable level name for diagnostics.
    #[inline]
    pub const fn name(self) -> &'static str {
        match self {
            Self::DetourRegistry => "DetourRegistry",
            Self::HookArena => "HookArena",
            Self::SwappedTable => "SwappedTable",
            Self::VideoInput => "VideoInput",
            Self::SdkState => "SdkState",
        }
    }
}

#[cfg(any(debug_assertions, test))]
mod imp {
    use std::cell::RefCell;

    use super::LockLevel;

    thread_local! {
        static HELD: RefCell<Vec<(LockLevel, &'static str)>> = const { RefCell::new(Vec::new()) };
    }

    fn format_held(stack: &[(LockLevel, &'static str)]) -> String {
        let mut out = String::new();
        for (i, (lvl, name)) in stack.iter().enumerate() {
            if i > 0 {
                out.push_str(" -> ");
            }
            out.push_str(&format!("{name}({}:{})", lvl.name(), lvl.rank()));
        }
        out
    }

    /// RAII token tracking a held lock level on the current thread.
    #[must_use = "OrderGuard releases the tracked lock level immediately if dropped"]
    pub struct OrderGuard {
        level: LockLevel,
        name: &'static str,
    }

    impl Drop for OrderGuard {
        fn drop(&mut self) {
            let _ = HELD.try_with(|cell| {
                let mut stack = cell.borrow_mut();
                if let Some(pos) = stack
                    .iter()
                    .rposition(|&(lvl, name)| lvl == self.level && name == self.name)
                {
                    stack.remove(pos);
                }
            });
        }
    }

    #[track_caller]
    #[inline]
    pub fn enter(level: LockLevel, name: &'static str) -> OrderGuard {
        HELD.with(|cell| {
            let mut stack = cell.borrow_mut();
            if let Some(&(held_lvl, held_name)) =
                stack.iter().rev().find(|&&(lvl, _)| lvl >= level)
            {
                let kind = if held_lvl == level {
                    "lock reentrancy"
                } else {
                    "lock-order inversion"
                };
                panic!(
                    "{kind}: attempted to acquire {name}({}:{}) while holding {held_name}({}:{}) [held: {}]",
                    level.name(),
                    level.rank(),
                    held_lvl.name(),
                    held_lvl.rank(),
                    format_held(&stack),
                );
            }
            stack.push((level, name));
        });
        OrderGuard { level, name }
    }

    #[track_caller]
    #[inline]
    pub fn assert_no_locks_held(callout: &str) {
        HELD.with(|cell| {
            let stack = cell.borrow();
            if !stack.is_empty() {
                panic!(
                    "callout under lock: {callout} invoked while holding [{}]",
                    format_held(&stack),
                );
            }
        });
    }

    #[inline]
    pub fn held_depth() -> usize {
        HELD.with(|cell| cell.borrow().len())
    }

    #[inline]
    pub fn is_held(level: LockLevel) -> bool {
        HELD.with(|cell| cell.borrow().iter().any(|&(lvl, _)| lvl == level))
    }
}

#[cfg(not(any(debug_assertions, test)))]
mod imp {
    use super::LockLevel;

    /// Zero-sized no-op token in release builds.
    #[must_use]
    pub struct OrderGuard;

    #[inline(always)]
    pub fn enter(_level: LockLevel, _name: &'static str) -> OrderGuard {
        OrderGuard
    }

    #[inline(always)]
    pub fn assert_no_locks_held(_callout: &str) {}

    #[inline(always)]
    pub fn held_depth() -> usize {
        0
    }

    #[inline(always)]
    pub fn is_held(_level: LockLevel) -> bool {
        false
    }
}

pub use imp::{OrderGuard, assert_no_locks_held, enter, held_depth, is_held};

/// Mutex guard paired with an [`OrderGuard`].
///
/// Field declaration order guarantees the underlying mutex guard drops (releasing the
/// lock) before the [`OrderGuard`] removes the rank from the thread-local stack.
pub struct OrderedGuard<G> {
    guard: G,
    _order: OrderGuard,
}

impl<G: Deref> Deref for OrderedGuard<G> {
    type Target = G::Target;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<G: DerefMut> DerefMut for OrderedGuard<G> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

/// Acquires `m` (non-poisoning) after verifying `level` strictly follows any lock
/// already held by the current thread.
#[track_caller]
#[inline]
pub fn lock_ordered<'a, L: Lockable + ?Sized>(
    m: &'a L,
    level: LockLevel,
    name: &'static str,
) -> OrderedGuard<L::Guard<'a>> {
    let order = enter(level, name);
    let guard = crate::sys::lock(m);
    OrderedGuard {
        guard,
        _order: order,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_core::sync::Mutex;

    #[test]
    fn ascending_lock_acquisition_and_hand_over_hand_drop_succeed() {
        assert_eq!(held_depth(), 0);
        let g1 = enter(LockLevel::DetourRegistry, "detour");
        assert_eq!(held_depth(), 1);
        assert!(is_held(LockLevel::DetourRegistry));

        let g2 = enter(LockLevel::HookArena, "arena");
        let g3 = enter(LockLevel::SwappedTable, "swapped");
        assert_eq!(held_depth(), 3);

        // Hand-over-hand drop (non-LIFO) removes only the matching entry.
        drop(g2);
        assert_eq!(held_depth(), 2);
        assert!(!is_held(LockLevel::HookArena));
        assert!(is_held(LockLevel::DetourRegistry));
        assert!(is_held(LockLevel::SwappedTable));

        drop(g3);
        drop(g1);
        assert_eq!(held_depth(), 0);
        assert_no_locks_held("clean_callout");
    }

    #[test]
    #[should_panic(expected = "lock-order inversion")]
    fn out_of_order_acquisition_panics() {
        let _arena = enter(LockLevel::HookArena, "hook.arena");
        let _detour = enter(LockLevel::DetourRegistry, "hook.hook_lock");
    }

    #[test]
    #[should_panic(expected = "lock reentrancy")]
    fn same_level_reentrancy_panics() {
        let _first = enter(LockLevel::VideoInput, "video.a");
        let _second = enter(LockLevel::VideoInput, "video.b");
    }

    #[test]
    #[should_panic(expected = "callout under lock")]
    fn callout_under_lock_panics() {
        let _g = enter(LockLevel::SdkState, "sdk.state");
        assert_no_locks_held("os_or_com_callout");
    }

    #[test]
    fn lock_ordered_tracks_mutex_and_cleans_up_after_panic() {
        let m1 = Mutex::new(10u32);
        let m2 = Mutex::new(20u32);
        {
            let mut g1 = lock_ordered(&m1, LockLevel::DetourRegistry, "test.m1");
            let mut g2 = lock_ordered(&m2, LockLevel::HookArena, "test.m2");
            *g1 += 1;
            *g2 += 2;
            assert_eq!(held_depth(), 2);
        }
        assert_eq!(held_depth(), 0);
        assert_eq!(*m1.lock(), 11);
        assert_eq!(*m2.lock(), 22);

        // Panic while holding an ordered guard unwinds and restores the thread-local stack.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = lock_ordered(&m2, LockLevel::HookArena, "test.m2");
            let _bad = lock_ordered(&m1, LockLevel::DetourRegistry, "test.m1");
        }));
        assert!(res.is_err());
        assert_eq!(held_depth(), 0);
        assert_no_locks_held("after_caught_inversion");
    }
}
