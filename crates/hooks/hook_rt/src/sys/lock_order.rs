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
    /// Graphics/video hook state (`hook_video`: DXGI, D3D9/11/12, OpenGL, Vulkan).
    Video = 4,
    /// Input hook state (`hook_input`, `pointer`, `msghook`).
    Input = 5,
    /// Windowing, display, and screen-preference state (`hook::window`, `screen_prefs`).
    Window = 6,
    /// BaaS storage persistence serialization lock (acquired strictly before `SdkState`).
    SdkPersist = 7,
    /// SDK stand-in, voice, saves, and process/instance state (`hook_steam`, `hook_eos`, etc.).
    SdkState = 8,
    /// Low-level networking, VLAN, IP-forwarding, and DNS leaf tables (`hook::net`).
    Net = 9,
    /// Leaf registry of targets whose detour enable failed (`detour::FAILED_TARGETS`).
    FailedTargets = 10,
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
            Self::Video => "Video",
            Self::Input => "Input",
            Self::Window => "Window",
            Self::SdkPersist => "SdkPersist",
            Self::SdkState => "SdkState",
            Self::Net => "Net",
            Self::FailedTargets => "FailedTargets",
        }
    }
}

#[cfg(any(debug_assertions, test))]
mod imp {
    use std::cell::RefCell;
    use std::fmt::Write;
    use std::marker::PhantomData;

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
            let _ = write!(out, "{name}({}:{})", lvl.name(), lvl.rank());
        }
        out
    }

    /// RAII token tracking a held lock level on the current thread (`!Send`, `!Sync`).
    #[must_use = "OrderGuard releases the tracked lock level immediately if dropped"]
    pub struct OrderGuard {
        level: LockLevel,
        name: &'static str,
        _not_send: PhantomData<*const ()>,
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

    /// Records acquisition of `level` on the current thread and panics on reentrancy
    /// or lock-order inversion.
    #[track_caller]
    #[inline]
    #[cfg_attr(
        not(test),
        expect(
            clippy::panic,
            reason = "debug-only lock-order violation check intentionally panics"
        )
    )]
    pub fn enter(level: LockLevel, name: &'static str) -> OrderGuard {
        let _ = HELD.try_with(|cell| {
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
        OrderGuard {
            level,
            name,
            _not_send: PhantomData,
        }
    }

    /// Panics if the current thread currently holds any tracked lock before `callout`.
    #[track_caller]
    #[inline]
    #[cfg_attr(
        not(test),
        expect(
            clippy::panic,
            reason = "debug-only callout-under-lock check intentionally panics"
        )
    )]
    pub fn assert_no_locks_held(callout: &str) {
        let _ = HELD.try_with(|cell| {
            let stack = cell.borrow();
            if !stack.is_empty() {
                panic!(
                    "callout under lock: {callout} invoked while holding [{}]",
                    format_held(&stack),
                );
            }
        });
    }

    /// Number of tracked locks currently held by this thread.
    #[inline]
    pub fn held_depth() -> usize {
        HELD.try_with(|cell| cell.borrow().len()).unwrap_or(0)
    }

    /// Whether the current thread currently holds a tracked lock at `level`.
    #[inline]
    pub fn is_held(level: LockLevel) -> bool {
        HELD.try_with(|cell| cell.borrow().iter().any(|&(lvl, _)| lvl == level))
            .unwrap_or(false)
    }
}

#[cfg(not(any(debug_assertions, test)))]
mod imp {
    use std::marker::PhantomData;

    use super::LockLevel;

    /// Zero-sized no-op token in release builds (`!Send`, `!Sync`).
    #[must_use]
    pub struct OrderGuard(PhantomData<*const ()>);

    /// No-op release stand-in for tracking acquisition of `_level`.
    #[inline(always)]
    pub fn enter(_level: LockLevel, _name: &'static str) -> OrderGuard {
        OrderGuard(PhantomData)
    }

    /// No-op release stand-in for asserting that no tracked locks are held.
    #[inline(always)]
    pub fn assert_no_locks_held(_callout: &str) {}

    /// Always returns `0` in release builds where lock tracking is compiled out.
    #[inline(always)]
    pub fn held_depth() -> usize {
        0
    }

    /// Always returns `false` in release builds where lock tracking is compiled out.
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

/// Acquires `m` (non-poisoning) at [`LockLevel::SdkState`] after verifying lock order.
#[track_caller]
#[inline]
pub fn lock_sdk<'a, L: Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> OrderedGuard<L::Guard<'a>> {
    lock_ordered(m, LockLevel::SdkState, name)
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
        let _first = enter(LockLevel::Video, "video.a");
        let _second = enter(LockLevel::Video, "video.b");
    }

    #[test]
    fn refined_subsystem_ranks_ascend_strictly() {
        assert_eq!(LockLevel::Video.rank(), 4);
        assert_eq!(LockLevel::Video.name(), "Video");
        assert_eq!(LockLevel::Input.rank(), 5);
        assert_eq!(LockLevel::Input.name(), "Input");
        assert_eq!(LockLevel::Window.rank(), 6);
        assert_eq!(LockLevel::Window.name(), "Window");
        assert_eq!(LockLevel::SdkPersist.rank(), 7);
        assert_eq!(LockLevel::SdkPersist.name(), "SdkPersist");
        assert_eq!(LockLevel::SdkState.rank(), 8);
        assert_eq!(LockLevel::SdkState.name(), "SdkState");
        assert_eq!(LockLevel::Net.rank(), 9);
        assert_eq!(LockLevel::Net.name(), "Net");
        assert_eq!(LockLevel::FailedTargets.rank(), 10);
        assert_eq!(LockLevel::FailedTargets.name(), "FailedTargets");

        // Mirrors real nested paths: video -> window -> sdk_persist -> sdk -> net -> failed_targets, and input -> window.
        let _v = enter(LockLevel::Video, "video.dxgi.states");
        let _i = enter(LockLevel::Input, "input.seat.pads");
        let _w = enter(LockLevel::Window, "window.spec");
        let _p = enter(LockLevel::SdkPersist, "pragma.storage.persist");
        let _s = enter(LockLevel::SdkState, "steam.registered");
        let _n = enter(LockLevel::Net, "vlan.dns_ips");
        let _f = enter(LockLevel::FailedTargets, "rt.detour.failed_targets");
        assert_eq!(held_depth(), 7);
        assert!(is_held(LockLevel::Video));
        assert!(is_held(LockLevel::Input));
        assert!(is_held(LockLevel::Window));
        assert!(is_held(LockLevel::SdkPersist));
        assert!(is_held(LockLevel::SdkState));
        assert!(is_held(LockLevel::Net));
        assert!(is_held(LockLevel::FailedTargets));
    }

    #[test]
    #[should_panic(expected = "lock-order inversion")]
    fn window_before_video_panics() {
        let _w = enter(LockLevel::Window, "window.spec");
        let _v = enter(LockLevel::Video, "video.dxgi.states");
    }

    #[test]
    #[should_panic(expected = "lock-order inversion")]
    fn input_before_video_panics() {
        let _i = enter(LockLevel::Input, "input.seat.pads");
        let _v = enter(LockLevel::Video, "video.dxgi.states");
    }

    #[test]
    #[should_panic(expected = "lock-order inversion")]
    fn net_before_sdk_state_panics() {
        let _n = enter(LockLevel::Net, "vlan.dns_ips");
        let _s = enter(LockLevel::SdkState, "steam.registered");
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

    #[test]
    fn lock_order_queries_do_not_panic_during_tls_teardown() {
        struct Probe;
        impl Drop for Probe {
            fn drop(&mut self) {
                let _ = held_depth();
                let _ = is_held(LockLevel::Video);
                assert_no_locks_held("tls_teardown");
                let _g = enter(LockLevel::Video, "tls_teardown");
            }
        }
        thread_local! {
            static PROBE: Probe = const { Probe };
        }
        let handle = std::thread::spawn(|| {
            let _g = enter(LockLevel::Video, "init");
            drop(_g);
            PROBE.with(|_| {});
        });
        handle
            .join()
            .expect("thread exits cleanly during TLS teardown");
    }
}
