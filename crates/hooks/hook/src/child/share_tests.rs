use super::handover::should_signal_parent_on_child_handover;
use super::state::ChildState;

#[test]
fn share_grant_does_not_stall_starter_pending_and_remains_removable() {
    let state = ChildState::new();
    // A Follow::Share grant is tracked for handle cleanup, but must never stall
    // `has_pending_grants()`/`starter_pending()` for 30s (`STARTER_WAIT_MAX`) while the
    // wrapper keeps networking.
    state.push_grant(77, 0x9999, true);
    assert!(!state.has_pending_grants());
    state.push_grant(78, 0x8888, false);
    assert!(state.has_pending_grants());
    assert_eq!(state.remove_grant(78), Some(0x8888));
    assert!(!state.has_pending_grants());
    assert_eq!(state.remove_grant(77), Some(0x9999));
}

#[test]
fn should_signal_parent_on_child_handover_for_multihop_share() {
    // A Follow::Share child launching a Follow::HandOver grandchild must proactively
    // signal the wrapper so it transitions to IpcPhase::Shared before the grandchild connects.
    assert!(should_signal_parent_on_child_handover(false, true, false));
    assert!(should_signal_parent_on_child_handover(false, false, true));
    assert!(should_signal_parent_on_child_handover(false, true, true));
    // Normal HandOver chains without Follow::Share do not trigger early parent signaling.
    assert!(!should_signal_parent_on_child_handover(false, false, false));
    // A wrapper launching a direct Follow::Share child never signals its own parent.
    assert!(!should_signal_parent_on_child_handover(true, true, true));
    assert!(!should_signal_parent_on_child_handover(true, false, false));
}
