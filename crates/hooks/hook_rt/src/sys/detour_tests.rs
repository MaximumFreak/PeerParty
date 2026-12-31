//! Additional unit tests for `sys::detour`.

use super::{Armed, DetourSlot};

#[test]
fn try_arm_at_batched_zero_addr_returns_untouched() {
    type ZeroFn = extern "C" fn();
    extern "C" fn noop() {}
    static SLOT: DetourSlot<ZeroFn> = DetourSlot::new();
    assert_eq!(
        // SAFETY: `addr == 0` returns `Armed::Untouched` without dereferencing any address.
        unsafe { SLOT.try_arm_at_batched(0, noop, "test", "zero", true) },
        Armed::Untouched
    );
    assert!(!SLOT.is_armed());
}

#[cfg(windows)]
mod rewrap_tests {
    use std::cell::Cell;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::{Armed, RewrapSlot, batch, try_arm, with_reentry_guard};
    use retour::GenericDetour;

    type F = extern "system" fn(u64, u64, u64) -> u64;

    #[inline(never)]
    extern "system" fn rewrap_target(a: u64, b: u64, c: u64) -> u64 {
        let (a, b, c) = (
            std::hint::black_box(a),
            std::hint::black_box(b),
            std::hint::black_box(c),
        );
        a.wrapping_mul(9_000_017).wrapping_add(b.rotate_left(5)) ^ c.wrapping_mul(19)
    }

    static REWRAP_SLOT: RewrapSlot<F> = RewrapSlot::new();
    static REWRAP_THIRD: OnceLock<GenericDetour<F>> = OnceLock::new();
    static REWRAP_INNER_HITS: AtomicUsize = AtomicUsize::new(0);
    static REWRAP_THIRD_HITS: AtomicUsize = AtomicUsize::new(0);

    thread_local! {
        static REWRAP_IN_OUTER: Cell<bool> = const { Cell::new(false) };
    }

    extern "system" fn rewrap_inner(a: u64, b: u64, c: u64) -> u64 {
        if REWRAP_IN_OUTER.with(|f| f.get()) {
            return REWRAP_SLOT.call_real(0, |h| h.call(a, b, c));
        }
        REWRAP_INNER_HITS.fetch_add(1, Ordering::Relaxed);
        REWRAP_SLOT
            .call_real(0, |h| h.call(a, b, c))
            .wrapping_add(10)
    }

    extern "system" fn rewrap_third_party(a: u64, b: u64, c: u64) -> u64 {
        REWRAP_THIRD_HITS.fetch_add(1, Ordering::Relaxed);
        if a == 0 {
            return 999;
        }
        REWRAP_THIRD
            .get()
            .map_or(0, |h| h.call(a, b, c))
            .wrapping_add(100)
    }

    extern "system" fn rewrap_outer(a: u64, b: u64, c: u64) -> u64 {
        if a == 0 {
            return REWRAP_SLOT
                .call_real(0, |h| h.call(a, b, c))
                .wrapping_add(10);
        }
        with_reentry_guard(&REWRAP_IN_OUTER, || {
            REWRAP_SLOT.call_chained(0, |h| h.call(a, b, c))
        })
    }

    #[test]
    fn rewrap_slot_bypasses_third_party_for_own_and_chains_for_other() {
        let f = rewrap_target as F;
        let base_local = rewrap_target(0, 2, 3);
        let base_ext = rewrap_target(7, 2, 3);
        if !REWRAP_SLOT.arm(f, rewrap_inner as F, "test", "rewrap_target") {
            return;
        }
        assert!(REWRAP_SLOT.is_armed());
        assert!(!REWRAP_SLOT.is_outer_armed());
        assert!(!REWRAP_SLOT.is_overwritten());
        assert_eq!(
            std::hint::black_box(f)(0, 2, 3),
            base_local.wrapping_add(10)
        );

        // Simulate a late-loaded third-party DLL overwriting our prologue.
        let third_armed = try_arm(
            &REWRAP_THIRD,
            f,
            rewrap_third_party as F,
            "test",
            "third_party",
            false,
        );
        if third_armed != Armed::Hooked {
            return;
        }
        assert!(REWRAP_SLOT.is_overwritten());
        assert_eq!(std::hint::black_box(f)(0, 2, 3), 999);

        // Cooperatively re-wrap on top of the third-party patch.
        let rewrapped =
            batch(|| REWRAP_SLOT.rewrap_if_overwritten(rewrap_outer as F, "test", "rewrap_target"));
        assert!(rewrapped);
        assert!(REWRAP_SLOT.is_outer_armed());
        assert!(!REWRAP_SLOT.is_overwritten());

        let inner_before = REWRAP_INNER_HITS.load(Ordering::Relaxed);
        let third_before = REWRAP_THIRD_HITS.load(Ordering::Relaxed);

        // Local/PeerParty traffic (`a == 0`) bypasses the third-party blocker.
        assert_eq!(
            std::hint::black_box(f)(0, 2, 3),
            base_local.wrapping_add(10)
        );
        assert_eq!(REWRAP_THIRD_HITS.load(Ordering::Relaxed), third_before);

        // External traffic (`a != 0`) chains through the third-party hook without
        // double-running PeerParty's inner detour.
        assert_eq!(std::hint::black_box(f)(7, 2, 3), base_ext.wrapping_add(100));
        assert_eq!(REWRAP_THIRD_HITS.load(Ordering::Relaxed), third_before + 1);
        assert_eq!(REWRAP_INNER_HITS.load(Ordering::Relaxed), inner_before);
    }
}
