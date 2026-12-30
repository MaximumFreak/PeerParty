//! Downward-only leaf types, constants, and pure helpers shared across `invite`.

use std::time::Duration;

pub use crate::service_types::{
    CODE_PREFIX, Claim, InviteCarrier, JOIN_NOWHERE, JOIN_REQUEST, JOIN_TOGETHER, JoinRequests,
};

/// Four bytes shared by every hooked game: the process id of the one last in front.
pub(super) const FRONT_MAP: &str = "Local\\peerparty.front";

/// Players we asked to invite us, and when: their invite is accepted without asking.
pub(super) const JOIN_WAIT: Duration = Duration::from_secs(20);

/// Picks what `connect` string an invite carries: a real SDK connect string first; when
/// we're in an invite-carrier lobby (`has_lobby`) leave it empty so the real lobby
/// invite goes through; only fall back to a Photon room code when no carrier lobby or
/// connect string exists.
pub(super) fn pick_connect(
    real: Option<String>,
    has_lobby: bool,
    room_code: Option<String>,
) -> String {
    if let Some(c) = real.filter(|c| !c.is_empty()) {
        return c;
    }
    if has_lobby {
        return String::new();
    }
    room_code
        .map(|code| format!("{CODE_PREFIX}{code}"))
        .unwrap_or_default()
}
