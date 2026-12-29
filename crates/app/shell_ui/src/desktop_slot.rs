//! Ownership slot for [`DesktopState`] extracted from `state.rs` so `state` does not
//! depend on `desktop` (breaking the `app -> state -> desktop -> chrome -> idle -> app` cycle).

use std::sync::{Arc, Mutex};

use eframe::egui;

use crate::backend::AppBackend;
use crate::desktop::DesktopState;

/// Ownership slot for [`DesktopState`] inside [`crate::ShellUi`].
///
/// Idle mode holds [`DesktopSlot::Owned`]; in-process Windows sessions temporarily borrow a
/// [`DesktopSlot::Shared`] handle so the live desktop state survives across session enter/exit;
/// out-of-process CLI sessions lazily construct [`DesktopSlot::Owned`] on demand.
#[derive(Default)]
pub enum DesktopSlot {
    /// No desktop state attached yet.
    #[default]
    Empty,
    /// Exclusively owned desktop state.
    Owned(Box<DesktopState>),
    /// Shared desktop state borrowed across an in-process session.
    Shared(Arc<Mutex<Option<Box<DesktopState>>>>),
}

impl DesktopSlot {
    pub(crate) fn with_ref<R>(&self, f: impl FnOnce(&DesktopState) -> R) -> Option<R> {
        match self {
            DesktopSlot::Empty => None,
            DesktopSlot::Owned(d) => Some(f(d)),
            DesktopSlot::Shared(slot) => slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref()
                .map(f),
        }
    }

    pub(crate) fn with_mut<R>(&mut self, f: impl FnOnce(&mut DesktopState) -> R) -> Option<R> {
        match self {
            DesktopSlot::Empty => None,
            DesktopSlot::Owned(d) => Some(f(d)),
            DesktopSlot::Shared(slot) => slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref_mut()
                .map(f),
        }
    }

    pub(crate) fn ensure_with<R>(
        &mut self,
        ctx: &egui::Context,
        backend: &Arc<dyn AppBackend>,
        f: impl FnOnce(&mut DesktopState) -> R,
    ) -> R {
        match self {
            DesktopSlot::Empty => {
                let mut d = Box::new(DesktopState::new_embedded(ctx.clone(), Arc::clone(backend)));
                let r = f(&mut d);
                *self = DesktopSlot::Owned(d);
                r
            }
            DesktopSlot::Owned(d) => f(d),
            DesktopSlot::Shared(slot) => {
                let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                let d = guard.get_or_insert_with(|| {
                    Box::new(DesktopState::new_embedded(ctx.clone(), Arc::clone(backend)))
                });
                f(d)
            }
        }
    }
}
