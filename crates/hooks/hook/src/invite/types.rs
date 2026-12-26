//! Downward-only leaf types, constants, and pure helpers shared across `invite`.

use std::time::Duration;

use peerparty_core::{Lobby, PeerId};

use crate::net::Front;

/// Four bytes shared by every hooked game: the process id of the one last in front.
pub(super) const FRONT_MAP: &str = "Local\\peerparty.front";

/// What an invite to a game that joins by room code (Photon) carries: the code, for the
/// other player to type into their game (the overlay does it for them).
pub const CODE_PREFIX: &str = "peerparty:code:";

/// The connect string of a "please invite me" message (the overlay's Join button). A
/// copy that gets one invites the sender to where it is.
pub const JOIN_REQUEST: &str = "peerparty:join-request";

/// Players we asked to invite us, and when: their invite is accepted without asking.
pub(super) const JOIN_WAIT: Duration = Duration::from_secs(20);

/// The answers to a Join request that sends no invite, back to the player who asked:
/// they're with us already, or we aren't anywhere to invite them to.
pub const JOIN_TOGETHER: &str = "peerparty:join-together";
pub const JOIN_NOWHERE: &str = "peerparty:join-nowhere";

/// An SDK whose lobbies and presence carry invites (the table: hub/mod.rs `INVITES`,
/// in the order their presence is offered).
pub struct InviteCarrier {
    pub front: Front,
    /// The LAN namespaces its lobbies are kept under.
    pub namespaces: &'static [&'static str],
    /// The lobby the game is in through this SDK, by the SDK's own account of it.
    pub current_lobby: fn() -> Option<Lobby>,
    /// Where a friend joining us through this SDK's presence should go.
    pub my_connect: fn() -> Option<String>,
    /// Whether `peer` plays with us in a session whose lobbies don't say so.
    pub in_our_session: fn(PeerId) -> bool,
    /// How strongly this SDK claims an invite that arrived, by its connect string and
    /// its lobby's namespace (`taker` picks one SDK).
    pub accept_invite: fn(&str, Option<&str>) -> Claim,
    /// The join requests its SDK sends as invites (EOS's custom invites), if it has any.
    pub join_requests: Option<JoinRequests>,
    /// Why the game may have nothing to invite to, for the log (when the game uses it).
    pub diagnosis: fn() -> Option<String>,
}

/// An SDK's "please let me join you", which travels as an invite.
pub struct JoinRequests {
    /// Whether a connect string is a request to join us.
    pub is_request: fn(&str) -> bool,
    /// Whether it's the answer to our own request: a reply, nothing to answer.
    pub is_reply: fn(&str) -> bool,
    /// The player said no to `from`'s request.
    pub decline: fn(PeerId),
}

/// How strongly a carrier claims an invite, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Claim {
    No,
    /// It can take it when no one else will.
    Fallback,
    /// It takes it (the first such carrier in the table wins).
    Takes,
    /// It's this SDK's alone, when the game uses that SDK.
    SoleWhenUsed,
    /// It's this SDK's alone, whatever the game uses (no other SDK can read it).
    Sole,
    /// The same, and only the game itself can accept it: it asks the player, not the overlay.
    InGame,
}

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
