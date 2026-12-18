//! Scoped, non-generic session-thread handoff for sharing a live [`DesktopState`]
//! into one or more in-process `SessionHost` runs and collecting any queued
//! [`SwitchGameRequest`].

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use crate::shell_ui::SwitchGameRequest;
use crate::shell_ui::desktop::{DesktopSlot, DesktopState};

struct ThreadHandoff {
    slot: Arc<Mutex<Option<Box<DesktopState>>>>,
    pending_switch: Option<SwitchGameRequest>,
}

thread_local! {
    static ACTIVE_HANDOFF: RefCell<Option<ThreadHandoff>> = const { RefCell::new(None) };
}

/// Scoped session-thread handoff for sharing a live [`DesktopState`] into one or
/// more in-process `SessionHost` runs and collecting any queued [`SwitchGameRequest`].
pub struct SessionHandoff {
    slot: Arc<Mutex<Option<Box<DesktopState>>>>,
    prev: Option<ThreadHandoff>,
}

impl SessionHandoff {
    /// Binds `desktop` on the current thread until dropped.
    pub fn enter(desktop: Option<Box<DesktopState>>) -> Self {
        let slot = Arc::new(Mutex::new(desktop));
        let handoff = ThreadHandoff {
            slot: Arc::clone(&slot),
            pending_switch: None,
        };
        let prev = ACTIVE_HANDOFF.with(|cell| cell.borrow_mut().replace(handoff));
        Self { slot, prev }
    }

    /// Takes any "Switch Game" launch queued by the session that just finished.
    pub fn take_pending_switch(&self) -> Option<SwitchGameRequest> {
        peerparty_launcher_rt::shell_state::set_pending_split_switch(false);
        ACTIVE_HANDOFF.with(|cell| {
            cell.borrow_mut()
                .as_mut()
                .and_then(|h| h.pending_switch.take())
        })
    }

    /// Consumes the handoff guard and reclaims the `Box<DesktopState>`.
    pub fn into_desktop(self) -> Option<Box<DesktopState>> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl Drop for SessionHandoff {
    fn drop(&mut self) {
        let prev = self.prev.take();
        let is_outermost = prev.is_none();
        ACTIVE_HANDOFF.with(|cell| {
            *cell.borrow_mut() = prev;
        });
        if is_outermost {
            peerparty_launcher_rt::shell_state::set_pending_split_switch(false);
        }
    }
}

/// Borrows a [`DesktopSlot::Shared`] handle to the active session-thread [`DesktopState`],
/// if one was handed in.
pub(crate) fn take_handoff_slot() -> Option<DesktopSlot> {
    ACTIVE_HANDOFF.with(|cell| {
        let guard = cell.borrow();
        let h = guard.as_ref()?;
        let has_desktop = h.slot.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        has_desktop.then(|| DesktopSlot::Shared(Arc::clone(&h.slot)))
    })
}

/// Records a "Switch Game" request for the active session-thread handoff.
pub(crate) fn set_pending_switch_game(req: SwitchGameRequest) {
    ACTIVE_HANDOFF.with(|cell| {
        if let Some(h) = cell.borrow_mut().as_mut() {
            h.pending_switch = Some(req);
        }
    });
}

/// Clears any queued "Switch Game" request on the active session-thread handoff.
pub(crate) fn clear_pending_switch_game() {
    peerparty_launcher_rt::shell_state::set_pending_split_switch(false);
    ACTIVE_HANDOFF.with(|cell| {
        if let Some(h) = cell.borrow_mut().as_mut() {
            h.pending_switch = None;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_ui::backend::NoopLauncherBackend;
    use eframe::egui;

    #[test]
    fn session_handoff_shares_desktop_slot_and_collects_switch_request() {
        assert!(take_handoff_slot().is_none());

        let desktop =
            DesktopState::new_embedded(egui::Context::default(), Arc::new(NoopLauncherBackend));
        let handoff = SessionHandoff::enter(Some(Box::new(desktop)));

        let slot = take_handoff_slot().expect("handoff slot must be present");
        assert!(matches!(slot, DesktopSlot::Shared(_)));

        set_pending_switch_game(SwitchGameRequest {
            key: "game-2".into(),
            name: "Game Two".into(),
            args: vec!["--split".into()],
            split_players: 2,
            solo_slot: None,
        });
        let req = handoff
            .take_pending_switch()
            .expect("switch request should be collected");
        assert_eq!(req.key, "game-2");
        assert!(handoff.take_pending_switch().is_none());

        drop(slot);
        let reclaimed = handoff.into_desktop().expect("desktop should be reclaimed");
        drop(reclaimed);
        assert!(take_handoff_slot().is_none());
    }
}
