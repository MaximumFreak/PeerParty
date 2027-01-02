//! Non-poisoning wrappers around `std::sync::{Mutex, RwLock, Condvar}`.

use std::fmt;
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{OnceLock, PoisonError, TryLockError};
use std::time::Duration;

pub use std::sync::{MutexGuard, RwLockReadGuard, RwLockWriteGuard, WaitTimeoutResult};

static POISON_RECOVERY_COUNT: AtomicUsize = AtomicUsize::new(0);
static REPORTER: OnceLock<fn(&str)> = OnceLock::new();

pub(super) fn set_reporter(f: fn(&str)) {
    let _ = REPORTER.set(f);
}

pub(super) fn emit(text: &str) {
    match REPORTER.get() {
        Some(f) => f(text),
        None => {
            let _ = writeln!(std::io::stderr(), "{text}");
        }
    }
}

/// Returns how many poisoned locks have been recovered since process start.
pub fn poison_recovery_count() -> usize {
    POISON_RECOVERY_COUNT.load(Ordering::Relaxed)
}

#[inline]
pub(super) fn bump_poison_recovery_count() -> usize {
    POISON_RECOVERY_COUNT.fetch_add(1, Ordering::Relaxed) + 1
}

/// Returns `Some(count)` when a poison recovery should emit a diagnostic report
/// (first recovery and subsequent powers of two: 1, 2, 4, 8, ...).
#[inline]
pub(super) fn record_poison_report_count() -> Option<usize> {
    let count = bump_poison_recovery_count();
    #[cfg(not(loom))]
    {
        count.is_power_of_two().then_some(count)
    }
    #[cfg(loom)]
    {
        let _ = count;
        None
    }
}

#[inline]
pub(super) fn emit_poison_recovery(context: Option<&str>, count: usize) {
    let msg = match context {
        Some(name) => {
            format!("lock: recovered from poisoned lock \"{name}\" (total recoveries: {count})")
        }
        None => format!("lock: recovered from poisoned lock (total recoveries: {count})"),
    };
    emit(&msg);
}

/// Records a poisoned-lock recovery and emits a rate-limited diagnostic report.
///
/// Emits on the first recovery and on subsequent power-of-two counts (1, 2, 4, 8, ...)
/// via the registered reporter (falling back to stderr when none is registered).
/// Callers holding a lock guard should use [`record_poison_report_count`] and drop the
/// guard before calling [`emit_poison_recovery`].
#[inline]
pub(super) fn record_poison_recovery(context: Option<&str>) {
    if let Some(count) = record_poison_report_count() {
        emit_poison_recovery(context, count);
    }
}

#[inline]
fn recover_poison<T>(err: PoisonError<T>) -> T {
    record_poison_recovery(None);
    err.into_inner()
}

/// A mutual exclusion primitive that never poisons.
pub struct Mutex<T: ?Sized>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    /// Creates a new unlocked mutex containing `v`.
    pub const fn new(v: T) -> Self {
        Self(std::sync::Mutex::new(v))
    }

    /// Consumes the mutex and returns the inner value, ignoring poisoning.
    pub fn into_inner(self) -> T {
        self.0.into_inner().unwrap_or_else(recover_poison)
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Acquires the mutex, unwrapping any poisoned guard.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        match self.0.lock() {
            Ok(g) => g,
            Err(e) => {
                // Release the guard before invoking `emit` so a reporter that re-enters
                // this mutex (e.g. synchronous logging) cannot self-deadlock.
                if let Some(count) = record_poison_report_count() {
                    drop(e);
                    emit_poison_recovery(None, count);
                    return self.0.lock().unwrap_or_else(PoisonError::into_inner);
                }
                e.into_inner()
            }
        }
    }

    /// Attempts to acquire the mutex without blocking, returning `None` if contended.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        match self.0.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => {
                if let Some(count) = record_poison_report_count() {
                    drop(e);
                    emit_poison_recovery(None, count);
                    return match self.0.try_lock() {
                        Ok(g) => Some(g),
                        Err(TryLockError::Poisoned(e2)) => Some(e2.into_inner()),
                        Err(TryLockError::WouldBlock) => None,
                    };
                }
                Some(e.into_inner())
            }
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Returns a mutable reference to the inner value without locking.
    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut().unwrap_or_else(recover_poison)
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
        self.0.into_inner().unwrap_or_else(recover_poison)
    }
}

impl<T: ?Sized> RwLock<T> {
    /// Acquires shared read access, unwrapping any poisoned guard.
    pub fn read(&self) -> RwLockReadGuard<'_, T> {
        match self.0.read() {
            Ok(g) => g,
            Err(e) => {
                if let Some(count) = record_poison_report_count() {
                    drop(e);
                    emit_poison_recovery(None, count);
                    return self.0.read().unwrap_or_else(PoisonError::into_inner);
                }
                e.into_inner()
            }
        }
    }

    /// Acquires exclusive write access, unwrapping any poisoned guard.
    pub fn write(&self) -> RwLockWriteGuard<'_, T> {
        match self.0.write() {
            Ok(g) => g,
            Err(e) => {
                if let Some(count) = record_poison_report_count() {
                    drop(e);
                    emit_poison_recovery(None, count);
                    return self.0.write().unwrap_or_else(PoisonError::into_inner);
                }
                e.into_inner()
            }
        }
    }

    /// Attempts to acquire shared read access without blocking.
    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, T>> {
        match self.0.try_read() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => {
                if let Some(count) = record_poison_report_count() {
                    drop(e);
                    emit_poison_recovery(None, count);
                    return match self.0.try_read() {
                        Ok(g) => Some(g),
                        Err(TryLockError::Poisoned(e2)) => Some(e2.into_inner()),
                        Err(TryLockError::WouldBlock) => None,
                    };
                }
                Some(e.into_inner())
            }
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Attempts to acquire exclusive write access without blocking.
    pub fn try_write(&self) -> Option<RwLockWriteGuard<'_, T>> {
        match self.0.try_write() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => {
                if let Some(count) = record_poison_report_count() {
                    drop(e);
                    emit_poison_recovery(None, count);
                    return match self.0.try_write() {
                        Ok(g) => Some(g),
                        Err(TryLockError::Poisoned(e2)) => Some(e2.into_inner()),
                        Err(TryLockError::WouldBlock) => None,
                    };
                }
                Some(e.into_inner())
            }
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Returns a mutable reference to the inner value without locking.
    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut().unwrap_or_else(recover_poison)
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
        self.0.wait(guard).unwrap_or_else(recover_poison)
    }

    /// Blocks until notified or `dur` elapses, recovering any poisoned guard.
    pub fn wait_timeout<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        dur: Duration,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
        self.0
            .wait_timeout(guard, dur)
            .unwrap_or_else(recover_poison)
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
            .unwrap_or_else(recover_poison)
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
    use super::*;
    use std::sync::Arc;

    #[test]
    fn poison_recovery_increments_counter() {
        let mutex = Arc::new(Mutex::new(10u32));
        let m2 = Arc::clone(&mutex);
        let res = std::thread::spawn(move || {
            let mut g = m2.lock();
            *g = 20;
            panic!("intentional poison");
        })
        .join();
        assert!(res.is_err());

        let before = poison_recovery_count();
        let guard = mutex.lock();
        assert_eq!(*guard, 20);
        assert!(poison_recovery_count() > before);
    }
}
