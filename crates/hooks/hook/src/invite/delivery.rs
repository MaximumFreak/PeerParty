//! Outgoing invite delivery, carrier lookup, lobby queries, chime, and connect-string selection.

use peerparty_core::{Lobby, PeerId};

use super::learned::learned_connect;
use super::types::{CODE_PREFIX, InviteCarrier, JoinRequests, pick_connect};
use crate::log;
use crate::net;

static CARRIERS: std::sync::OnceLock<&'static [&'static InviteCarrier]> =
    std::sync::OnceLock::new();
static OTHER_LOBBIES: std::sync::OnceLock<&'static [&'static str]> = std::sync::OnceLock::new();

/// Registers the static invite carrier and non-invite lobby namespace tables once from
/// `hub::init_tables`.
pub(crate) fn register_carriers(
    carriers: &'static [&'static InviteCarrier],
    other_lobbies: &'static [&'static str],
) {
    if CARRIERS.set(carriers).is_err() {
        crate::log!(
            "warning: invite::register_carriers (CARRIERS) called more than once; ignoring duplicate"
        );
    }
    if OTHER_LOBBIES.set(other_lobbies).is_err() {
        crate::log!(
            "warning: invite::register_carriers (OTHER_LOBBIES) called more than once; ignoring duplicate"
        );
    }
}

pub(super) fn carriers() -> &'static [&'static InviteCarrier] {
    CARRIERS.get().copied().unwrap_or(&[])
}

fn other_lobbies() -> &'static [&'static str] {
    OTHER_LOBBIES.get().copied().unwrap_or(&[])
}

/// The carrier whose join request `connect` is.
pub(super) fn join_request(connect: &str) -> Option<&'static JoinRequests> {
    carriers()
        .iter()
        .filter_map(|c| c.join_requests.as_ref())
        .find(|j| (j.is_request)(connect))
}

/// Whether `connect` is a reply to a join request of ours (it waits for no answer).
pub(super) fn is_reply(connect: &str) -> bool {
    carriers()
        .iter()
        .filter_map(|c| c.join_requests.as_ref())
        .any(|j| (j.is_reply)(connect))
}

/// The lobby we're in, by an SDK's own account of it (EOS's, Steam's).
pub(super) fn here() -> Option<Lobby> {
    carriers().iter().find_map(|c| (c.current_lobby)())
}

/// The Photon room we're in, as a lobby for the overlay (its code is the lobby's id).
pub(super) fn room_lobby() -> Option<Lobby> {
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
        .chain(other_lobbies())
        .find_map(|ns| lan.my_lobbies(ns).into_iter().next())
        .or_else(room_lobby)
}

/// A peer's name for the overlay's notes.
pub(super) fn name_of(peer: PeerId) -> String {
    net::lan_if_started()
        .and_then(|l| l.peer_name(peer))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "That player".into())
}

pub(super) fn beep(ok: bool) {
    use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONASTERISK, MB_ICONHAND};
    // SAFETY: `MessageBeep` takes a standard icon flag constant and has no pointer preconditions.
    unsafe { MessageBeep(if ok { MB_ICONASTERISK } else { MB_ICONHAND }) };
}

/// Where a friend joining us through an SDK's presence or learned invite should go
/// (never a Photon room code).
pub(super) fn real_connect() -> Option<String> {
    if let Some(c) = carriers()
        .iter()
        .find_map(|c| (c.my_connect)().filter(|c| !c.is_empty()))
    {
        return Some(c);
    }
    let lobby = current_lobby();
    learned_connect(lobby.as_ref().map(|l| l.id.as_str()))
}

/// Where a friend joining us should go: the first carrier's presence (Steam's `connect`,
/// EOS's join info, PlayFab, Galaxy) or a learned invite; otherwise, when we aren't in
/// any carrier's lobby, the Photon room code to type.
pub(super) fn my_connect() -> String {
    let real = real_connect();
    let has_lobby = here().is_some();
    let room = if real.is_none() && !has_lobby {
        crate::photon::room_view().map(|r| r.code)
    } else {
        None
    };
    pick_connect(real, has_lobby, room)
}

/// Invites each target that isn't already in the lobby. A game asked to join the
/// lobby it's in may leave and rejoin it, which drops a connection
/// that was working. Everyone (`to` None) means the players on this network only: a
/// room's friends and public players get an invite only when picked by name.
pub(super) fn deliver_to(to: Option<PeerId>, connect: &str, lobby: Option<Lobby>) -> Vec<PeerId> {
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
