//! Crate-internal non-poisoning [`Mutex`] matching `peerparty_base::sync::Mutex`.
//!
//! `peerparty_shell_ui` does not depend directly on `peerparty_base`, and this keeps
//! the crate free of `.unwrap_or_else(|e| e.into_inner())` boilerplate without modifying
//! `Cargo.toml` or `Cargo.lock`.

use std::fmt;
use std::sync::MutexGuard;

/// A mutual exclusion primitive that never poisons.
pub(crate) struct Mutex<T: ?Sized>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    /// Creates a new unlocked mutex containing `v`.
    pub(crate) const fn new(v: T) -> Self {
        Self(std::sync::Mutex::new(v))
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Acquires the mutex, unwrapping any poisoned guard.
    pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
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
