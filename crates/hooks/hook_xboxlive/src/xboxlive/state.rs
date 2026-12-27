//! Encapsulated per-instance runtime state for the Xbox Live layer.
//!
//! All process-wide Xbox Live runtime state lives in [`XboxLiveState`], with a
//! single top-level [`state`] adapter at the FFI/service boundary so unit tests
//! can construct isolated instances via [`XboxLiveState::new`] without colliding
//! on process-global statics.

use peerparty_core::sync::{Condvar, traced::Mutex};
use peerparty_core::{JoinResult, Lobby};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};

use super::mpa::MpaState;
use super::mpsd::MpsdState;
use super::real::RealPrivacyState;
use super::rta::RtaState;
use super::ui::UiState;
use super::winhttp::WinHttpState;

/// The title, from the package's MicrosoftGame.config.
#[derive(Clone, Debug, PartialEq)]
pub struct Title {
    /// Hex title ID from `MicrosoftGame.config`.
    pub id: u32,
    /// Display name from `DefaultDisplayName`, if non-resource.
    pub name: String,
}

/// Maximum number of completed searches or joins retained in `Waits`.
pub(super) const MAX_WAITS: usize = 64;

/// Results of LAN searches and joins, handed from the pump to waiting MPSD requests.
#[derive(Default)]
pub(crate) struct Waits {
    pub(super) searches: std::collections::HashMap<u64, Vec<Lobby>>,
    search_order: std::collections::VecDeque<u64>,
    pub(super) joins: std::collections::HashMap<String, JoinResult>,
    join_order: std::collections::VecDeque<String>,
}

impl Waits {
    pub(super) fn record_search(&mut self, search: u64, results: Vec<Lobby>) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.searches,
            &mut self.search_order,
            search,
            results,
            MAX_WAITS,
            true,
        );
    }

    pub(super) fn take_search(&mut self, search: u64) -> Option<Vec<Lobby>> {
        let val = self.searches.remove(&search)?;
        self.search_order.retain(|k| *k != search);
        Some(val)
    }

    pub(super) fn record_join(&mut self, lobby: String, result: JoinResult) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.joins,
            &mut self.join_order,
            lobby,
            result,
            MAX_WAITS,
            true,
        );
    }

    pub(super) fn take_join(&mut self, lobby: &str) -> Option<JoinResult> {
        let val = self.joins.remove(lobby)?;
        self.join_order.retain(|k| k != lobby);
        Some(val)
    }
}

/// Consolidated state for one Xbox Live stand-in instance.
pub struct XboxLiveState {
    pub(crate) title: OnceLock<Option<Title>>,
    pub(crate) me: AtomicU64,
    pub(crate) pump_started: OnceLock<()>,
    pub(crate) waits: (Mutex<Waits>, Condvar),
    pub(crate) real: RealPrivacyState,
    pub(crate) rta: RtaState,
    pub(crate) mpsd: MpsdState,
    pub(crate) mpa: MpaState,
    pub(crate) ui: UiState,
    pub(crate) winhttp: WinHttpState,
}

impl XboxLiveState {
    /// Creates an isolated Xbox Live runtime state with all sub-states reset.
    pub fn new() -> Self {
        Self {
            title: OnceLock::new(),
            me: AtomicU64::new(0),
            pump_started: OnceLock::new(),
            waits: (
                Mutex::new("xboxlive.waits", Waits::default()),
                Condvar::new(),
            ),
            real: RealPrivacyState::new(),
            rta: RtaState::new(),
            mpsd: MpsdState::new(),
            mpa: MpaState::new(),
            ui: UiState::new(),
            winhttp: WinHttpState::new(),
        }
    }

    /// Returns this instance's learned XUID, or `None` if not yet observed.
    pub fn my_xuid(&self) -> Option<u64> {
        Some(self.me.load(Ordering::Relaxed)).filter(|x| *x != 0)
    }

    /// Notes the first non-zero XUID seen for this instance; returns `true` if newly set.
    pub(crate) fn learn_xuid(&self, xuid: u64) -> bool {
        xuid != 0
            && self
                .me
                .compare_exchange(0, xuid, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    }
}

impl Default for XboxLiveState {
    fn default() -> Self {
        Self::new()
    }
}

static STATE: LazyLock<XboxLiveState> = LazyLock::new(XboxLiveState::new);

/// Process-global Xbox Live state adapter used by the FFI/service entry points.
pub fn state() -> &'static XboxLiveState {
    &STATE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::json::Json;

    #[test]
    fn isolated_states_do_not_collide_across_subsystems() {
        let a = XboxLiveState::new();
        let b = XboxLiveState::new();

        // Learned XUIDs are isolated per instance and first-write wins.
        assert!(a.learn_xuid(2533_2747_9039_5904));
        assert!(!a.learn_xuid(9999));
        assert!(b.learn_xuid(2533_2747_9039_5905));
        assert_eq!(a.my_xuid(), Some(2533_2747_9039_5904));
        assert_eq!(b.my_xuid(), Some(2533_2747_9039_5905));

        // Real privacy state, generation, and chat permissions are isolated per instance.
        a.real.learn(
            "GET",
            "/users/xuid(1)/people/avoid",
            &Json::Null,
            r#"{"users":[{"xuid":"777"}]}"#,
        );
        assert_eq!(a.real.generation(), 1);
        assert_eq!(b.real.generation(), 0);
        assert_eq!(a.real.chat_permission(777), (0, 3));
        assert_eq!(
            b.real.chat_permission(777),
            (crate::xboxlive::real::ALL_CHAT, 0)
        );

        // UI async-block tracking is isolated per instance.
        a.ui.mark_ours(0x1000);
        assert!(a.ui.is_ours(0x1000));
        assert!(!b.ui.is_ours(0x1000));
        assert!(!b.ui.take_ours(0x1000));
        assert!(a.ui.take_ours(0x1000));
        assert!(!a.ui.is_ours(0x1000));
        assert!(!a.ui.take_ours(0x1000));

        // WinHTTP handle tracking is isolated per instance.
        a.winhttp.note_host(10, Some("social.xboxlive.com".into()));
        assert_eq!(
            a.winhttp.host_for(10).as_deref(),
            Some("social.xboxlive.com")
        );
        assert_eq!(b.winhttp.host_for(10), None);
    }
}
