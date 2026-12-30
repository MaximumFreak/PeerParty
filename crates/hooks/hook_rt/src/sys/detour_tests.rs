//! Additional unit tests for `sys::detour`.

use super::{Armed, DetourSlot};

#[test]
fn try_arm_at_batched_zero_addr_returns_untouched() {
    type ZeroFn = extern "C" fn();
    extern "C" fn noop() {}
    static SLOT: DetourSlot<ZeroFn> = DetourSlot::new();
    assert_eq!(
        SLOT.try_arm_at_batched(0, noop, "test", "zero", true),
        Armed::Untouched
    );
    assert!(!SLOT.is_armed());
}
