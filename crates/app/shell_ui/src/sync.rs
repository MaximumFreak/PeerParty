//! Crate-internal non-poisoning [`Mutex`] matching `peerparty_base::sync::Mutex`.
//!
//! `peerparty_shell_ui` intentionally avoids a direct dependency on `peerparty_base`
//! (keeping its dependency graph scoped to UI/runtime crates and `peerparty_protocol`),
//! so this minimal wrapper stays local rather than pulling in `peerparty_base` or
//! repeating `.unwrap_or_else(|e| e.into_inner())` at each lock site.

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
