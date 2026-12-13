//! Zero-overhead revision-tracked wrapper for UI-visible `SessionHost` state.
//!
//! Read-only access via `Deref` never increments the revision counter, preserving the
//! zero-clone idle-tick fast path in `launcher_shell_ui`. Every write goes through `set`,
//! `edit_if`, `get_mut`, or `Option::take` so UI-visible host state cannot be mutated
//! without invalidating `SessionHost::view_gen()`.

use std::ops::Deref;

/// Wraps a UI-visible host field with a monotonic per-field revision counter.
#[derive(Debug, Default)]
pub(super) struct Tracked<T> {
    value: T,
    rev: u64,
}

impl<T> Tracked<T> {
    pub(super) const fn new(value: T) -> Self {
        Self { value, rev: 0 }
    }

    #[inline]
    pub(super) const fn rev(&self) -> u64 {
        self.rev
    }

    /// Replaces the inner value and bumps `rev` only when `value != self.value`.
    /// Returns `true` if the value changed.
    #[inline]
    pub(super) fn set(&mut self, value: T) -> bool
    where
        T: PartialEq,
    {
        if self.value == value {
            return false;
        }
        self.value = value;
        self.rev = self.rev.wrapping_add(1);
        true
    }

    /// Returns a mutable reference to the inner value and bumps `rev`.
    #[inline]
    pub(super) fn get_mut(&mut self) -> &mut T {
        self.rev = self.rev.wrapping_add(1);
        &mut self.value
    }

    /// Runs `f` on `&mut T` and bumps `rev` only if `f` reports a change (`true`).
    #[inline]
    pub(super) fn edit_if(&mut self, f: impl FnOnce(&mut T) -> bool) -> bool {
        let changed = f(&mut self.value);
        if changed {
            self.rev = self.rev.wrapping_add(1);
        }
        changed
    }
}

impl<T> Tracked<Option<T>> {
    /// Takes the inner `Option`, bumping `rev` only when it was `Some`.
    #[inline]
    pub(super) fn take(&mut self) -> Option<T> {
        let taken = self.value.take();
        if taken.is_some() {
            self.rev = self.rev.wrapping_add(1);
        }
        taken
    }
}

impl<T> Deref for Tracked<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.value
    }
}
