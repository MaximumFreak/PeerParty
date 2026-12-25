//! Encapsulated per-instance runtime state for the Demonware layer.
//!
//! All process-wide Demonware runtime state lives in [`DemonwareState`], with a
//! single top-level [`state`] adapter at the FFI/service boundary so unit tests
//! can construct isolated instances via [`DemonwareState::new`] without colliding
//! on process-global statics.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};

use super::auth::AuthState;
use super::lobby::LobbyState;
use super::mm::MmState;
#[cfg(windows)]
use super::schannel::SchannelState;
use super::storage::StorageState;

/// Consolidated state for one Demonware stand-in instance.
pub struct DemonwareState {
    pub(crate) active: AtomicBool,
    pub(crate) started: OnceLock<()>,
    pub(crate) lan_addr: OnceLock<Ipv4Addr>,
    pub(crate) auth: AuthState,
    pub(crate) lobby: LobbyState,
    pub(crate) mm: MmState,
    pub(crate) storage: StorageState,
    #[cfg(windows)]
    pub(crate) schannel: SchannelState,
}

impl DemonwareState {
    /// Creates an isolated Demonware runtime state with all sub-states reset.
    pub fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            started: OnceLock::new(),
            lan_addr: OnceLock::new(),
            auth: AuthState::new(),
            lobby: LobbyState::new(),
            mm: MmState::new(),
            storage: StorageState::new(),
            #[cfg(windows)]
            schannel: SchannelState::new(),
        }
    }

    /// Returns whether Demonware redirection is currently active.
    pub fn active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// Marks Demonware redirection as active.
    pub fn set_active(&self) {
        self.active.store(true, Ordering::Relaxed);
    }
}

impl Default for DemonwareState {
    fn default() -> Self {
        Self::new()
    }
}

static STATE: LazyLock<DemonwareState> = LazyLock::new(DemonwareState::new);

/// Process-global Demonware state adapter used by the FFI/service entry points.
pub fn state() -> &'static DemonwareState {
    &STATE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demonware::lobby::typed;

    fn sample_session_info(a: u64, b: u64) -> Vec<u8> {
        let mut info = Vec::new();
        crate::demonware::mm::blob(&mut info, &[1, 2, 3, 4, 5, 6]);
        typed::u32(&mut info, 0x0f);
        typed::u32(&mut info, 8);
        typed::u64(&mut info, a);
        typed::u64(&mut info, b);
        typed::u64(&mut info, 0);
        info
    }

    #[test]
    fn isolated_states_do_not_collide_across_subsystems() {
        let a = DemonwareState::new();
        let b = DemonwareState::new();

        // Activation and auth identity are isolated per instance.
        a.set_active();
        a.auth.record_sign_in(5830, 0x0110_0001_0000_0001);
        b.auth.record_sign_in(9999, 0x0110_0001_0000_0002);
        assert!(a.active());
        assert!(!b.active());
        assert_eq!(
            (a.auth.title(), a.auth.signed_in()),
            (5830, 0x0110_0001_0000_0001)
        );
        assert_eq!(
            (b.auth.title(), b.auth.signed_in()),
            (9999, 0x0110_0001_0000_0002)
        );

        // Lobby session keys and transaction counters are isolated per instance.
        a.lobby.remember_session_key([0xAA; 24]);
        b.lobby.remember_session_key([0xBB; 24]);
        assert_eq!(a.lobby.last_session_key(), Some([0xAA; 24]));
        assert_eq!(b.lobby.last_session_key(), Some([0xBB; 24]));
        let reply_a1 = a.lobby.task_reply(1, &[]);
        let reply_a2 = a.lobby.task_reply(1, &[]);
        let reply_b1 = b.lobby.task_reply(1, &[]);
        // Both instances start their transaction counter at 1 independently.
        assert_eq!(reply_a1, reply_b1);
        assert_ne!(reply_a1, reply_a2);

        // Matchmaking sessions are isolated per instance.
        let info_a = sample_session_info(0x0110_0001_0000_0a01, 0x0110_0001_0000_0a02);
        assert!(a.mm.answer(1, &info_a, a.auth.title()).is_some());
        assert!(a.mm.together(
            a.active(),
            a.auth.title(),
            0x0110_0001_0000_0a01,
            0x0110_0001_0000_0a02
        ));
        b.set_active();
        assert!(!b.mm.together(
            b.active(),
            b.auth.title(),
            0x0110_0001_0000_0a01,
            0x0110_0001_0000_0a02
        ));

        #[cfg(windows)]
        {
            // SChannel handle tracking is isolated per instance.
            let twin = windows_sys::Win32::Security::Credentials::SecHandle {
                dwLower: 10,
                dwUpper: 20,
            };
            a.schannel.remember_twin((1, 2), twin);
            a.schannel.note_context((3, 4));
            assert!(a.schannel.get_twin((1, 2)).is_some());
            assert!(a.schannel.is_ours((3, 4)));
            assert!(b.schannel.get_twin((1, 2)).is_none());
            assert!(!b.schannel.is_ours((3, 4)));
        }
    }
}
