//! Non-poisoning wrappers around `std::sync::{Mutex, RwLock, Condvar}`.
//!
//! PeerParty's hook runs on game threads where a panic cannot safely unwind, and its
//! launcher and core prefer recovering state over cascading `PoisonError` panics. Every
//! lock acquisition here unwraps poisoned guards via `into_inner()`, eliminating
//! `.lock().unwrap()` and `.unwrap_or_else(|e| e.into_inner())` boilerplate.
//!
//! [`traced`] holds a named mutex that also reports who holds it when a wait is long or a deadlock.

mod primitives;
pub mod traced;

pub use primitives::{
    Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard, WaitTimeoutResult,
    poison_recovery_count,
};
pub use traced::set_reporter;

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::{Condvar, Mutex, RwLock};

    #[test]
    fn mutex_recovers_after_panic() {
        let m = Arc::new(Mutex::new(1u32));
        let m2 = Arc::clone(&m);
        let _ = std::thread::spawn(move || {
            let mut g = m2.lock();
            *g = 2;
            panic!("intentional poison");
        })
        .join();

        assert_eq!(*m.lock(), 2);
        {
            let mut g = m
                .try_lock()
                .expect("uncontended try_lock succeeds after poison");
            *g = 3;
        }
        let mut owned = Arc::try_unwrap(m).unwrap();
        assert_eq!(*owned.get_mut(), 3);
        assert_eq!(owned.into_inner(), 3);
    }

    #[test]
    fn rwlock_recovers_after_write_panic() {
        let rw = Arc::new(RwLock::new(10u32));
        let rw2 = Arc::clone(&rw);
        let _ = std::thread::spawn(move || {
            let mut g = rw2.write();
            *g = 20;
            panic!("intentional write poison");
        })
        .join();

        assert_eq!(*rw.read(), 20);
        assert_eq!(*rw.try_read().expect("try_read after poison"), 20);
        {
            let mut g = rw.try_write().expect("try_write after poison");
            *g = 30;
        }
        *rw.write() = 40;
        let mut owned = Arc::try_unwrap(rw).unwrap();
        assert_eq!(*owned.get_mut(), 40);
        assert_eq!(owned.into_inner(), 40);
    }

    #[test]
    fn condvar_recovers_after_poison() {
        let pair = Arc::new((Mutex::new(false), Condvar::new()));
        let p2 = Arc::clone(&pair);
        let _ = std::thread::spawn(move || {
            let _g = p2.0.lock();
            panic!("poison before condvar wait");
        })
        .join();

        // Timeout wait recovers without panicking.
        let (g, res) = pair.1.wait_timeout(pair.0.lock(), Duration::from_millis(5));
        assert!(res.timed_out());
        drop(g);

        // wait_timeout_while recovers and returns immediately when condition is false.
        let (g, _) =
            pair.1
                .wait_timeout_while(pair.0.lock(), Duration::from_millis(5), |&mut ready| ready);
        assert!(!*g);
        drop(g);

        // wait + notify_one recovers after poison.
        let p3 = Arc::clone(&pair);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            *p3.0.lock() = true;
            p3.1.notify_one();
        });
        let mut g = pair.0.lock();
        while !*g {
            g = pair.1.wait(g);
        }
        assert!(*g);
        drop(g);
        t.join().unwrap();
    }
}
