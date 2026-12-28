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
        self.locked.store(false, Ordering::Release);
        let had_sleepers = self.owner.swap(0, Ordering::AcqRel) & HAS_SLEEPERS != 0;
        if had_sleepers {
            let _g = self.gate.lock();
            self.released.notify_all();
        }
    }

    /// Mirrors `traced::Mutex::sleep`: publishes `HAS_SLEEPERS` under `gate`, re-checks
    /// lock ownership, and never misses an unlock notification.
    fn sleep_or_acquire(&self, tid: u64) -> bool {
        let g = match self.gate.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        self.owner.fetch_or(HAS_SLEEPERS, Ordering::AcqRel);
        if self.try_acquire(tid) {
            return true;
        }
        let cur = self.owner.load(Ordering::Acquire);
        if (cur & OWNER_MASK) == 0 || (cur & HAS_SLEEPERS) == 0 {
            drop(g);
            return self.try_acquire(tid);
        }
        let _ = self.released.wait(g);
        false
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
                let mut acquired = m_waiter.sleep_or_acquire(2);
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
