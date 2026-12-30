//! Deterministic `loom` model-checking tests for the `owner` / `HAS_SLEEPERS` / `gate`
//! wakeup protocol used by `peerparty_base::sync::traced::Mutex`.
//!
//! Run with:
//! `RUSTFLAGS="--cfg loom" cargo test --locked -p peerparty_base --test loom_traced_mutex`

#![cfg(loom)]

use loom::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;

const HAS_SLEEPERS: u64 = 1u64 << 63;
const OWNER_MASK: u64 = !HAS_SLEEPERS;

struct ModelMutex {
    owner: AtomicU64,
    locked: AtomicBool,
    gate: Mutex<()>,
    released: Condvar,
}

enum WaitOutcome {
    Acquired,
    Slept,
    Yielded,
}

impl ModelMutex {
    fn new() -> Self {
        Self {
            owner: AtomicU64::new(0),
            locked: AtomicBool::new(false),
            gate: Mutex::new(()),
            released: Condvar::new(),
        }
    }

    fn try_acquire(&self, tid: u64) -> bool {
        if self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            self.owner.store(tid, Ordering::Release);
            true
        } else {
            false
        }
    }

    fn unlock(&self) {
        let had_sleepers = self.owner.swap(0, Ordering::AcqRel) & HAS_SLEEPERS != 0;
        self.locked.store(false, Ordering::Release);
        if had_sleepers {
            let _g = self.gate.lock();
            self.released.notify_all();
        }
    }

    /// Mirrors `traced::Mutex::sleep`: publishes `HAS_SLEEPERS` under `gate`, re-checks
    /// lock ownership, and never misses an unlock notification.
    fn sleep_or_acquire(&self, tid: u64) -> WaitOutcome {
        let g = match self.gate.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        self.owner.fetch_or(HAS_SLEEPERS, Ordering::AcqRel);
        if self.try_acquire(tid) {
            return WaitOutcome::Acquired;
        }
        let cur = self.owner.load(Ordering::Acquire);
        if (cur & OWNER_MASK) == 0 || (cur & HAS_SLEEPERS) == 0 {
            drop(g);
            thread::yield_now();
            return if self.try_acquire(tid) {
                WaitOutcome::Acquired
            } else {
                WaitOutcome::Yielded
            };
        }
        let _ = self.released.wait(g);
        WaitOutcome::Slept
    }
}

#[test]
fn traced_mutex_has_sleepers_protocol_never_loses_wakeup() {
    loom::model(|| {
        let m = Arc::new(ModelMutex::new());
        assert!(m.try_acquire(1));

        let m_waiter = Arc::clone(&m);
        let waiter = thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut acquired = match m_waiter.sleep_or_acquire(2) {
                    WaitOutcome::Acquired => true,
                    WaitOutcome::Slept => m_waiter.try_acquire(2),
                    WaitOutcome::Yielded => {
                        // Holder may be between `owner.swap(0)` and `locked.store(false)`;
                        // mirror `traced::Mutex::wait` by yielding and retrying.
                        let mut got = false;
                        for _ in 0..8 {
                            if m_waiter.try_acquire(2) {
                                got = true;
                                break;
                            }
                            thread::yield_now();
                        }
                        got
                    }
                };
                if !acquired {
                    acquired = m_waiter.try_acquire(2);
                }
                assert!(acquired, "waiter must acquire lock after unlock wakeup");
                m_waiter.unlock();
            })
            .expect("spawn waiter");

        let m_holder = Arc::clone(&m);
        let holder = thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                m_holder.unlock();
            })
            .expect("spawn holder");

        let _ = holder.join();
        let _ = waiter.join();
        assert_eq!(m.owner.load(Ordering::Acquire) & OWNER_MASK, 0);
    });
}
