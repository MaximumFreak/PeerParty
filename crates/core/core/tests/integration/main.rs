//! core's integration tests, one binary: its tests run side by side (seven binaries ran
//! one after another, and linked seven times). Each module claims its own block of ports
//! (crates/core/core/src/test_ports.rs) and uses game keys of its own, so they don't meet.
//!
//! One module: `cargo test -p peerparty_core --test integration public::`.
//!
//! Each test takes one of this PC's turns for heavy tests before its engines start
//! (`take_turn`, crates/core/core/src/test_ports.rs), so two runs side by side, or cargo test beside
//! nextest, don't crowd each other into missed deadlines.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test harness"
)]

use std::time::{Duration, Instant};

#[macro_use]
mod common;
mod fwd;
mod internet;
mod internet_switch;
mod link_drop;
mod migrate;
mod public;
mod replay;
mod two_peers;

/// Default polling interval for [`wait_until`] and [`wait_for`].
const POLL_STEP: Duration = Duration::from_millis(5);

thread_local! {
    static TURN: std::cell::OnceCell<peerparty_core::test_ports::Turn> = const { std::cell::OnceCell::new() };
}

/// This test's turn (`test_ports::turn`), taken once per test thread and given back when
/// the thread ends with the test. The modules' `start` helpers take it.
pub fn take_turn() {
    TURN.with(|t| {
        t.get_or_init(peerparty_core::test_ports::turn);
    });
}

/// Polls `check` every [`POLL_STEP`] until it returns `true` or `timeout` elapses.
pub fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL_STEP);
    }
}

/// Polls `check` every [`POLL_STEP`] until it returns `Some(v)` or `timeout` elapses.
pub fn wait_for<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = check() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(POLL_STEP);
    }
}
