//! Non-poisoning synchronization wrappers for the Vulkan/OpenGL capture layer.
//!
//! A caught panic inside a hooked C FFI entry point must never permanently poison
//! layer state for the remainder of the game session.
//!
//! Intentionally decoupled from `peerparty_base::sync`: `peerparty_vk_layer` is a
//! minimal `cdylib` loaded into arbitrary game processes and depends only on
//! `peerparty_protocol`, `peerparty_vk_proto`, and (on Unix) `libc`. Keeping these
//! thin wrappers local avoids pulling `peerparty_base` and its crypto/OS dependencies
//! into the capture layer.

use std::sync::{MutexGuard, RwLockReadGuard, RwLockWriteGuard};

/// Non-poisoning mutex wrapper so a caught panic inside a Vulkan/OpenGL entry point
/// cannot permanently poison layer state for the rest of the game session.
pub(crate) struct Mutex<T>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    pub(crate) const fn new(v: T) -> Self {
        Self(std::sync::Mutex::new(v))
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Non-poisoning reader-writer lock wrapper for read-heavy lookup maps so a caught
/// panic inside a Vulkan entry point cannot permanently poison layer state.
pub(crate) struct RwLock<T>(std::sync::RwLock<T>);

impl<T> RwLock<T> {
    pub(crate) const fn new(v: T) -> Self {
        Self(std::sync::RwLock::new(v))
    }

    pub(crate) fn read(&self) -> RwLockReadGuard<'_, T> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn write(&self) -> RwLockWriteGuard<'_, T> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }
}
