//! Non-poisoning wrappers around `std::sync::{Mutex, RwLock, Condvar}`.
//!
//! PeerParty's hook runs on game threads where a panic cannot safely unwind, and its
//! launcher and core prefer recovering state over cascading `PoisonError` panics. Every
//! lock acquisition here unwraps poisoned guards via `into_inner()`, eliminating
//! `.lock().unwrap()` and `.unwrap_or_else(|e| e.into_inner())` boilerplate.
//!
//! [`traced`] holds a named mutex that also reports who holds it when a wait is long or a deadlock.

use std::fmt;
use std::sync::TryLockError;
use std::time::Duration;

pub use std::sync::{MutexGuard, RwLockReadGuard, RwLockWriteGuard, WaitTimeoutResult};

pub mod traced;
pub use traced::set_reporter;

/// A mutual exclusion primitive that never poisons.
pub struct Mutex<T: ?Sized>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    /// Creates a new unlocked mutex containing `v`.
    pub const fn new(v: T) -> Self {
        Self(std::sync::Mutex::new(v))
    }

    /// Consumes the mutex and returns the inner value, ignoring poisoning.
    pub fn into_inner(self) -> T {
        self.0.into_inner().unwrap_or_else(|e| e.into_inner())
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Acquires the mutex, unwrapping any poisoned guard.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Attempts to acquire the mutex without blocking, returning `None` if contended.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        match self.0.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Returns a mutable reference to the inner value without locking.
    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut().unwrap_or_else(|e| e.into_inner())
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T> From<T> for Mutex<T> {
    fn from(v: T) -> Self {
        Self::new(v)
    }
}

/// A reader-writer lock that never poisons.
pub struct RwLock<T: ?Sized>(std::sync::RwLock<T>);

impl<T> RwLock<T> {
    /// Creates a new reader-writer lock containing `v`.
    pub const fn new(v: T) -> Self {
        Self(std::sync::RwLock::new(v))
    }

    /// Consumes the lock and returns the inner value, ignoring poisoning.
    pub fn into_inner(self) -> T {
        self.0.into_inner().unwrap_or_else(|e| e.into_inner())
    }
}

impl<T: ?Sized> RwLock<T> {
    /// Acquires shared read access, unwrapping any poisoned guard.
    pub fn read(&self) -> RwLockReadGuard<'_, T> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Acquires exclusive write access, unwrapping any poisoned guard.
    pub fn write(&self) -> RwLockWriteGuard<'_, T> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Attempts to acquire shared read access without blocking.
    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, T>> {
        match self.0.try_read() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Attempts to acquire exclusive write access without blocking.
    pub fn try_write(&self) -> Option<RwLockWriteGuard<'_, T>> {
        match self.0.try_write() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Returns a mutable reference to the inner value without locking.
    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut().unwrap_or_else(|e| e.into_inner())
    }
}

impl<T: Default> Default for RwLock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T> From<T> for RwLock<T> {
    fn from(v: T) -> Self {
        Self::new(v)
    }
}

/// A condition variable that recovers transparently from poisoned mutex guards.
pub struct Condvar(std::sync::Condvar);

impl Condvar {
    /// Creates a new condition variable.
    pub const fn new() -> Self {
        Self(std::sync::Condvar::new())
    }

    /// Blocks until notified, recovering any poisoned guard.
    pub fn wait<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        self.0.wait(guard).unwrap_or_else(|e| e.into_inner())
    }

    /// Blocks until notified or `dur` elapses, recovering any poisoned guard.
    pub fn wait_timeout<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        dur: Duration,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
        self.0
            .wait_timeout(guard, dur)
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Blocks while `condition` returns `true` or until `dur` elapses.
    pub fn wait_timeout_while<'a, T, F>(
        &self,
        guard: MutexGuard<'a, T>,
        dur: Duration,
        condition: F,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult)
    where
        F: FnMut(&mut T) -> bool,
    {
        self.0
            .wait_timeout_while(guard, dur, condition)
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Wakes one blocked waiter.
    pub fn notify_one(&self) {
        self.0.notify_one();
    }

    /// Wakes all blocked waiters.
    pub fn notify_all(&self) {
        self.0.notify_all();
    }
}

impl Default for Condvar {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Condvar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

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
