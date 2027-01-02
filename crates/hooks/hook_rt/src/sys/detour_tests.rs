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

use std::sync::OnceLock;

use super::{BATCH, arm_at, batch, defer_enable, hook_one, try_arm};
use retour::GenericDetour;

type F = extern "system" fn(u64, u64, u64) -> u64;

/// Long enough a prologue for a detour, with no jump back into it.
#[inline(never)]
extern "system" fn target(a: u64, b: u64, c: u64) -> u64 {
    let (a, b, c) = (
        std::hint::black_box(a),
        std::hint::black_box(b),
        std::hint::black_box(c),
    );
    a.wrapping_mul(1_000_003).wrapping_add(b.rotate_left(7)) ^ c.wrapping_mul(31)
}

static SLOT: OnceLock<GenericDetour<F>> = OnceLock::new();

extern "system" fn doubled(a: u64, b: u64, c: u64) -> u64 {
    SLOT.get().unwrap().call(a, b, c).wrapping_mul(2)
}

#[inline(never)]
extern "system" fn other(a: u64, b: u64, c: u64) -> u64 {
    let (a, b, c) = (
        std::hint::black_box(a),
        std::hint::black_box(b),
        std::hint::black_box(c),
    );
    a.wrapping_mul(7_000_001).wrapping_sub(b.rotate_right(5)) ^ c.wrapping_mul(17)
}

static OTHER: OnceLock<GenericDetour<F>> = OnceLock::new();

extern "system" fn tripled(a: u64, b: u64, c: u64) -> u64 {
    OTHER.get().unwrap().call(a, b, c).wrapping_mul(3)
}

/// Inside `batch`, a frozen arm is enabled at the end, not before.
#[test]
fn a_batch_enables_at_its_end() {
    let f = other as F;
    let want = other(3, 4, 5);
    let armed = batch(|| {
        let a = try_arm(&OTHER, f, tripled as F, "test", "other", true);
        if a == Armed::Hooked {
            assert_eq!(std::hint::black_box(f)(3, 4, 5), want, "not enabled yet");
        }
        a
    });
    if armed == Armed::Hooked {
        assert_eq!(std::hint::black_box(f)(3, 4, 5), want.wrapping_mul(3));
    }
    assert!(BATCH.with(|b| b.borrow().is_none()));
}

#[test]
fn a_slot_is_armed_once() {
    let f = target as F;
    let want = target(3, 4, 5);
    let first = try_arm(&SLOT, f, doubled as F, "test", "target", false);
    assert_ne!(first, Armed::Failed);
    if first == Armed::Hooked {
        assert_eq!(std::hint::black_box(f)(3, 4, 5), want.wrapping_mul(2));
        assert_eq!(
            try_arm(&SLOT, f, doubled as F, "test", "target", true),
            Armed::Untouched,
            "taken"
        );
    }
    // SAFETY: `addr == 0` returns `false` without dereferencing any address.
    assert!(!unsafe { arm_at(&SLOT, 0, doubled as F, "test", "nothing") });
    assert_eq!(hook_one(&[], "test", "missing", |_| true), 0);
}

#[inline(never)]
extern "system" fn slot_target(a: u64, b: u64, c: u64) -> u64 {
    let (a, b, c) = (
        std::hint::black_box(a),
        std::hint::black_box(b),
        std::hint::black_box(c),
    );
    a.wrapping_mul(3_000_007).wrapping_add(b.rotate_left(3)) ^ c.wrapping_mul(13)
}

static DETOUR_SLOT: DetourSlot<F> = DetourSlot::new();

extern "system" fn quadrupled(a: u64, b: u64, c: u64) -> u64 {
    DETOUR_SLOT
        .call_or(0, |hook| hook.call(a, b, c))
        .wrapping_mul(4)
}

#[test]
fn detour_slot_handles_unarmed_fallback_and_armed_calls() {
    let empty: DetourSlot<F> = DetourSlot::new();
    assert!(!empty.is_armed());
    assert_eq!(empty.call_or(99, |h| h.call(1, 2, 3)), 99);
    assert_eq!(empty.call_or_default(|h| h.call(1, 2, 3)), 0);
    assert_eq!(
        // SAFETY: `addr == 0` returns `Armed::Untouched` without dereferencing any address.
        unsafe { empty.try_arm_at(0, quadrupled as F, "test", "null", false) },
        Armed::Untouched
    );

    let f = slot_target as F;
    let want = slot_target(2, 3, 4);
    let armed = DETOUR_SLOT.try_arm(f, quadrupled as F, "test", "slot_target", false);
    assert_ne!(armed, Armed::Failed);
    if armed == Armed::Hooked {
        assert!(DETOUR_SLOT.is_armed());
        assert_eq!(std::hint::black_box(f)(2, 3, 4), want.wrapping_mul(4));
    }
}

#[inline(never)]
extern "system" fn deferred_target(a: u64, b: u64, c: u64) -> u64 {
    let (a, b, c) = (
        std::hint::black_box(a),
        std::hint::black_box(b),
        std::hint::black_box(c),
    );
    a.wrapping_mul(5_000_011).wrapping_add(b.rotate_left(11)) ^ c.wrapping_mul(29)
}

static DEFERRED_SLOT: OnceLock<GenericDetour<F>> = OnceLock::new();

extern "system" fn quintupled(a: u64, b: u64, c: u64) -> u64 {
    DEFERRED_SLOT
        .get()
        .map_or(0, |h| h.call(a, b, c))
        .wrapping_mul(5)
}

#[test]
fn defer_enable_queues_inside_batch_and_returns_false_outside() {
    let f = deferred_target as F;
    let want = deferred_target(4, 5, 6);
    // SAFETY: `f` and `quintupled` are valid test functions with matching ABI.
    let Ok(detour) = (unsafe { GenericDetour::new(f, quintupled as F) }) else {
        return;
    };
    assert!(DEFERRED_SLOT.set(detour).is_ok());
    let Some(hook) = DEFERRED_SLOT.get() else {
        panic!("slot just populated");
    };
    let addr = f as *const () as usize;
    assert!(!defer_enable(addr, hook, "test", "deferred_target"));
    assert_eq!(std::hint::black_box(f)(4, 5, 6), want);

    batch(|| {
        assert!(defer_enable(addr, hook, "test", "deferred_target"));
        assert_eq!(
            std::hint::black_box(f)(4, 5, 6),
            want,
            "not enabled until batch finishes"
        );
    });
    assert_eq!(std::hint::black_box(f)(4, 5, 6), want.wrapping_mul(5));
    assert!(BATCH.with(|b| b.borrow().is_none()));
}

#[test]
#[should_panic(expected = "callout under lock")]
fn try_arm_rejects_callout_while_holding_lock() {
    static BLOCKED_SLOT: OnceLock<GenericDetour<F>> = OnceLock::new();
    let _held = crate::sys::lock_order::enter(
        crate::sys::lock_order::LockLevel::SwappedTable,
        "test.swapped",
    );
    let _ = try_arm(
        &BLOCKED_SLOT,
        target as F,
        doubled as F,
        "test",
        "blocked",
        false,
    );
}
