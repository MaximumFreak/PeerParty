use super::handover::{run_once_after_wait, should_signal_parent_on_child_handover};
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

#[test]
fn run_once_after_wait_blocks_concurrent_callers_until_first_finishes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
    use std::time::Duration;

    let done = Arc::new(AtomicU8::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let second_returned_early = Arc::new(AtomicBool::new(false));

    let d1 = Arc::clone(&done);
    let c1 = Arc::clone(&calls);
    let e1 = Arc::clone(&entered);
    let f1 = Arc::clone(&finished);
    let t1 = std::thread::spawn(move || {
        run_once_after_wait(&d1, || {
            c1.fetch_add(1, Ordering::SeqCst);
            e1.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(80));
            f1.store(true, Ordering::Release);
            true
        });
    });

    while !entered.load(Ordering::Acquire) {
        std::thread::yield_now();
    }

    let d2 = Arc::clone(&done);
    let c2 = Arc::clone(&calls);
    let f2 = Arc::clone(&finished);
    let early = Arc::clone(&second_returned_early);
    let t2 = std::thread::spawn(move || {
        run_once_after_wait(&d2, || {
            c2.fetch_add(1, Ordering::SeqCst);
            true
        });
        if !f2.load(Ordering::Acquire) {
            early.store(true, Ordering::Release);
        }
    });

    let _ = t1.join();
    let _ = t2.join();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!second_returned_early.load(Ordering::Acquire));

    // A failed attempt resets to idle so a later attempt can retry.
    let retry = AtomicU8::new(0);
    let mut attempts = 0usize;
    run_once_after_wait(&retry, || {
        attempts += 1;
        false
    });
    run_once_after_wait(&retry, || {
        attempts += 1;
        true
    });
    run_once_after_wait(&retry, || {
        attempts += 1;
        true
    });
    assert_eq!(attempts, 2);
}
