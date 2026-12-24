//! LAN invites, for games with an invite button and for games without one.
//!
//! An invite carries where to go: the game's Steam rich presence `connect` string (what
//! a Steam friend joining us would get) or its EOS presence join info, and/or the EOS
//! lobby or session or Steam lobby we're in. The receiving
//! copy accepts it through whichever SDK the game listens on (see net.rs).
//!
//! Without an in-game invite button, any of these invites every other player of this game
//! to where we are:
//! - the overlay's "Invite everyone" button (a command over ipc.rs).
//! - `peerparty --invite` (for a keyboard hotkey, e.g. from AutoHotkey), which sets the
//!   named event `Local\peerparty.invite`.
//! - the launcher's "Invite local players" button, for the game that was in front.
//!
//! A game that never publishes where to join (no Steam rich presence `connect`, no SDK
//! lobby PeerParty can hand over) but sends invites of its own (its friends list, through
//! Steam's InviteUserToGame) shows PeerParty what an invite looks like: when that invite
//! names the lobby the game is in (a Unity lobby's id, say), it's kept for this game
//! (`%LOCALAPPDATA%\peerparty\invite-templates`) with the lobby id as a placeholder, and
//! from then on PeerParty's own invites and Join requests send it with the current
//! lobby's id. Until the game has sent one, the overlay says so.
//!
//! Invites that arrive are accepted at once only when the player turned that on
//! (`PEERPARTY_INVITES=auto`, or the setting; see settings.rs). Otherwise each front end
//! tells the game one arrived, where its SDK has such an event, and the invite waits here
//! until the player accepts or declines it in the overlay. Accepting delivers it again,
//! and the front ends then send the SDK's "accepted" event (`decision` says which).

mod join;
mod learned;
mod queue;
mod triggers;
pub(crate) mod typing;

use peerparty_core::{Lobby, PeerId};
use peerparty_protocol::ipc::Notice;

use crate::log;
use crate::net::{self, Front};

pub use join::{
    JOIN_NOWHERE, JOIN_REQUEST, JOIN_TOGETHER, can_invite, in_our_session, join_answered,
    join_requested, request_join, why_not,
};
pub use peerparty_protocol::ipc::{
    INVITE_ACK_EVENT as EVENT_ACK, INVITE_EVENT as EVENT_NAME, INVITE_LAST_EVENT as EVENT_LAST,
};
pub use queue::{accept, arrived, code_arrived, decision, decline, pending, type_clipboard};
pub(crate) use triggers::start;

use learned::{learn, learned_connect};
use triggers::beep;

#[cfg(test)]
use join::why_not_for;
#[cfg(test)]
use learned::{fill, template_of};
#[cfg(test)]
use peerparty_core::Event;
#[cfg(test)]
use peerparty_protocol::ipc::InviteBlock;
#[cfg(test)]
use queue::{
    Accepted, Decision, FORCED_FOR, FORCED_PENDING_FOR, ForcedEntry, PENDING_MAX, Pending, STATE,
    accept_pending, auto_rule, key, push_pending,
};
#[cfg(test)]
use std::time::Instant;

/// Four bytes shared by every hooked game: the process id of the one last in front.
const FRONT_MAP: &str = "Local\\peerparty.front";

/// What an invite to a game that joins by room code (Photon) carries: the code, for the
/// other player to type into their game (the overlay does it for them).
pub const CODE_PREFIX: &str = "peerparty:code:";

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

/// The carrier whose join request `connect` is.
fn join_request(connect: &str) -> Option<&'static JoinRequests> {
    carriers()
        .iter()
        .filter_map(|c| c.join_requests.as_ref())
        .find(|j| (j.is_request)(connect))
}

/// Whether `connect` is a reply to a join request of ours (it waits for no answer).
fn is_reply(connect: &str) -> bool {
    carriers()
        .iter()
        .filter_map(|c| c.join_requests.as_ref())
        .any(|j| (j.is_reply)(connect))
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
}

fn carriers() -> &'static [&'static InviteCarrier] {
    crate::hub::INVITES
}

/// The front end that accepts an invite: one only, or the game would join twice. The
/// strongest claim among the SDKs the game uses (`fronts`) wins, the first in the table
/// on a tie; a `Sole` claim wins whether or not the game uses that SDK.
pub fn taker(connect: &str, ns: Option<&str>, fronts: &[Front]) -> Option<Front> {
    let mut best: Option<(Claim, Front)> = None;
    for c in carriers() {
        let claim = (c.accept_invite)(connect, ns);
        if claim == Claim::No || (claim != Claim::Sole && !fronts.contains(&c.front)) {
            continue;
        }
        if best.is_none_or(|(b, _)| claim > b) {
            best = Some((claim, c.front));
        }
    }
    best.map(|(_, f)| f)
}

/// The lobbies the carriers keep on the LAN that we're in.
pub fn my_carrier_lobbies(lan: &peerparty_core::Lan) -> Vec<Lobby> {
    carriers()
        .iter()
        .flat_map(|c| c.namespaces.iter())
        .flat_map(|ns| lan.my_lobbies(ns))
        .collect()
}

/// Whether `connect` is where one of the carriers' presence already points.
pub fn is_my_connect(connect: &str) -> bool {
    !connect.is_empty()
        && carriers()
            .iter()
            .any(|c| (c.my_connect)().is_some_and(|m| m == connect))
}

/// Where a friend joining us through `front`'s presence should go (empty: nowhere).
pub fn connect_of(front: Front) -> String {
    carriers()
        .iter()
        .find(|c| c.front == front)
        .and_then(|c| (c.my_connect)())
        .unwrap_or_default()
}

/// The lobby we're in, by an SDK's own account of it (EOS's, Steam's).
fn here() -> Option<Lobby> {
    carriers().iter().find_map(|c| (c.current_lobby)())
}

/// Sends an invite with an explicit connect string (the game's own invite button).
/// The lobby we're in rides along. Returns how many peers it reached.
pub fn send(to: Option<PeerId>, connect: &str) -> usize {
    learn(connect);
    deliver(to, connect, here())
}

/// Invites to a Steam lobby (the game's "invite to lobby"), with our `connect` presence
/// for games that join through that instead.
pub fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
    deliver(to, &real_connect().unwrap_or_default(), Some(lobby))
}

/// Where a friend joining us through an SDK's presence or learned invite should go
/// (never a Photon room code).
fn real_connect() -> Option<String> {
    if let Some(c) = carriers()
        .iter()
        .find_map(|c| (c.my_connect)().filter(|c| !c.is_empty()))
    {
        return Some(c);
    }
    learned_connect()
}

/// Picks what `connect` string an invite carries: a real SDK connect string first; when
/// we're in an invite-carrier lobby (`has_lobby`) leave it empty so the real lobby
/// invite goes through; only fall back to a Photon room code when no carrier lobby or
/// connect string exists.
fn pick_connect(real: Option<String>, has_lobby: bool, room_code: Option<String>) -> String {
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

/// Where a friend joining us should go: the first carrier's presence (Steam's `connect`,
/// EOS's join info, PlayFab, Galaxy) or a learned invite; otherwise, when we aren't in
/// any carrier's lobby, the Photon room code to type.
fn my_connect() -> String {
    let real = real_connect();
    let has_lobby = here().is_some();
    let room = if real.is_none() && !has_lobby {
        crate::photon::room_view().map(|r| r.code)
    } else {
        None
    };
    pick_connect(real, has_lobby, room)
}

/// The Photon room we're in, as a lobby for the overlay (its code is the lobby's id).
fn room_lobby() -> Option<Lobby> {
    let r = crate::photon::room_view()?;
    let mut l = Lobby::new("photon.room");
    l.id = r.code;
    l.owner = r.host;
    l.max_members = r.max;
    l.members = r
        .members
        .into_iter()
        .map(|id| peerparty_core::Member {
            id,
            attrs: Vec::new(),
        })
        .collect();
    Some(l)
}

/// The lobby we're in, through any SDK, for the overlay. Never starts the LAN (the
/// overlay asks from every process it talks to, a game's starter program too).
pub fn current_lobby() -> Option<Lobby> {
    let lan = net::lan_if_started()?;
    if let Some(l) = here() {
        return Some(l);
    }
    carriers()
        .iter()
        .flat_map(|c| c.namespaces.iter())
        .chain(crate::hub::OTHER_LOBBIES)
        .find_map(|ns| lan.my_lobbies(ns).into_iter().next())
        .or_else(room_lobby)
}

/// A peer's name for the overlay's notes.
fn name_of(peer: PeerId) -> String {
    net::lan_if_started()
        .and_then(|l| l.peer_name(peer))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "That player".into())
}

/// Invites everyone on this network to wherever we are: our presence `connect` and/or
/// lobby. Room and public players are only ever invited one at a time, by name.
pub fn everyone() -> usize {
    to(None)
}

/// Invites one player (or everyone) to wherever we are, with a chime: an error chime
/// when we aren't anywhere yet.
pub fn to(target: Option<PeerId>) -> usize {
    let (connect, lobby) =
        crate::overlay::dialog_target().unwrap_or_else(|| (my_connect(), here()));
    if connect.is_empty() && lobby.is_none() {
        let fronts = net::fronts();
        let why = join::why_not_with(&fronts);
        log!("invite: nothing to invite to: {}", why.english());
        for d in carriers()
            .iter()
            .filter(|c| fronts.contains(&c.front))
            .filter_map(|c| (c.diagnosis)())
        {
            log!("invite: {d}");
        }
        crate::ipc::note_notice(Notice::cant_invite(why));
        beep(false);
        return 0;
    }
    let reached = deliver_to(target, &connect, lobby);
    let n = reached.len();
    if n > 0 {
        let names: Vec<String> = reached.iter().map(|p| name_of(*p)).collect();
        crate::ipc::note_notice(Notice::invite_sent(&names));
    } else {
        crate::ipc::note_notice(Notice::nobody_to_invite());
    }
    beep(n > 0);
    n
}

/// Invites each target that isn't already in the lobby. A game asked to join the
/// lobby it's in may leave and rejoin it, which drops a connection
/// that was working. Everyone (`to` None) means the players on this network only: a
/// room's friends and public players get an invite only when picked by name.
fn deliver(to: Option<PeerId>, connect: &str, lobby: Option<Lobby>) -> usize {
    deliver_to(to, connect, lobby).len()
}

/// `deliver`, saying who it reached.
fn deliver_to(to: Option<PeerId>, connect: &str, lobby: Option<Lobby>) -> Vec<PeerId> {
    let Some(lan) = net::lan() else {
        return Vec::new();
    };
    let inside = if lobby.is_none() {
        current_lobby()
    } else {
        None
    };
    let targets: Vec<PeerId> = lan
        .peers()
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| match to {
            Some(t) => t == *p,
            None => {
                !net::has_live_host(*p)
                    && !matches!(
                        lan.peer_trust(*p),
                        Some(peerparty_core::Trust::Room | peerparty_core::Trust::Public)
                    )
            }
        })
        // Whoever is in the lobby we're in, through any SDK, is there already.
        .filter(|p| {
            lobby
                .as_ref()
                .or(inside.as_ref())
                .is_none_or(|l| l.member(*p).is_none())
        })
        .filter(|p| {
            !connect.starts_with(CODE_PREFIX) || room_lobby().is_none_or(|r| r.member(*p).is_none())
        })
        .collect();
    let reached: Vec<PeerId> = targets
        .into_iter()
        .filter(|p| lan.invite(Some(*p), connect, lobby.as_ref()) > 0)
        .collect();
    log!(
        "invite sent to {} player(s) not already in the lobby: connect={connect:?} lobby={:?}",
        reached.len(),
        lobby.as_ref().map(|l| l.id.as_str())
    );
    reached
}

#[cfg(test)]
mod tests;
