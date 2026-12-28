//! Consolidated per-instance runtime state for the UGS stand-in.
//!
//! All UGS subsystem state lives inside [`UgsState`] rather than scattered module-level
//! statics so unit tests can construct isolated [`UgsState::new`] instances in parallel
//! without colliding on process-global state. The HTTP/WebSocket entry points delegate to
//! the single process-wide [`state`] adapter.

use peerparty_core::sync::{Condvar, traced::Mutex};
use std::sync::{LazyLock, OnceLock};

use super::Waits;
use super::data::DataState;
use super::lobby::LobbyState;
use super::relay::RelayState;
use super::wire::WireState;

/// Complete runtime state for the UGS stand-in.
pub struct UgsState {
    pub(crate) found: OnceLock<bool>,
    pub(crate) pump_started: OnceLock<()>,
    pub(crate) waits: (Mutex<Waits>, Condvar),
    pub(crate) wire: WireState,
    pub(crate) lobby: LobbyState,
    pub(crate) relay: RelayState,
    pub(crate) data: DataState,
}

impl UgsState {
    /// Creates a fresh, empty UGS state suitable for isolated unit tests.
    pub fn new() -> Self {
        Self {
            found: OnceLock::new(),
            pump_started: OnceLock::new(),
            waits: (Mutex::new("ugs.waits", Waits::default()), Condvar::new()),
            wire: WireState::new(),
            lobby: LobbyState::new(),
            relay: RelayState::new(),
            data: DataState::new(),
        }
    }
}

impl Default for UgsState {
    fn default() -> Self {
        Self::new()
    }
}

static STATE: LazyLock<UgsState> = LazyLock::new(UgsState::new);

/// Process-global UGS state used by the HTTP/WebSocket entry points.
pub fn state() -> &'static UgsState {
    &STATE
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::ugs::wire::Out;

    #[test]
    fn isolated_states_do_not_collide_across_subsystems() {
        let a = UgsState::new();
        let b = UgsState::new();

        // Wire: connection IDs, subscriptions, offsets, and kicks stay isolated per instance.
        assert_eq!(a.wire.next_conn(), 1);
        assert_eq!(b.wire.next_conn(), 1);
        let (tx_a, rx_a) = mpsc::sync_channel(256);
        let (tx_b, rx_b) = mpsc::sync_channel(256);
        let closed_a = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed_b = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        a.wire.subscribe("lobby:room-1", 1, &tx_a, &closed_a);
        b.wire.subscribe("lobby:room-1", 1, &tx_b, &closed_b);

        a.wire.publish("lobby:room-1", r#"{"version":2}"#);
        assert_eq!(a.wire.offset_of("lobby:room-1"), 1);
        assert_eq!(b.wire.offset_of("lobby:room-1"), 0);
        assert!(matches!(rx_a.try_recv(), Ok(Out::Text(_))));
        assert!(rx_b.try_recv().is_err());

        a.wire.kick("lobby:room-1");
        assert!(matches!(rx_a.try_recv(), Ok(Out::Text(_))));
        assert!(rx_b.try_recv().is_err());

        // Waits: pending join results stay isolated per instance.
        crate::sys::lock(&a.waits.0)
            .joins
            .insert("room-1".into(), peerparty_core::JoinResult::Ok);
        assert!(crate::sys::lock(&a.waits.0).joins.contains_key("room-1"));
        assert!(!crate::sys::lock(&b.waits.0).joins.contains_key("room-1"));

        // Lobby: kicked markers stay isolated per instance.
        super::super::lock_sdk(&a.lobby.kicked, "ugs.lobby.kicked").insert("room-1".into());
        assert!(super::super::lock_sdk(&a.lobby.kicked, "ugs.lobby.kicked").contains("room-1"));
        assert!(!super::super::lock_sdk(&b.lobby.kicked, "ugs.lobby.kicked").contains("room-1"));
        a.lobby.forget("room-1");
        assert!(!super::super::lock_sdk(&a.lobby.kicked, "ugs.lobby.kicked").contains("room-1"));
    }
}
