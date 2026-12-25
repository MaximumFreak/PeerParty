//! Outgoing invite delivery and connect-string selection.

use peerparty_core::{Lobby, PeerId};

use super::learned::learned_connect;
use super::types::{CODE_PREFIX, carriers, current_lobby, here, pick_connect, room_lobby};
use crate::log;
use crate::net;

/// Where a friend joining us through an SDK's presence or learned invite should go
/// (never a Photon room code).
pub(super) fn real_connect() -> Option<String> {
    if let Some(c) = carriers()
        .iter()
        .find_map(|c| (c.my_connect)().filter(|c| !c.is_empty()))
    {
        return Some(c);
    }
    learned_connect()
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
pub(super) fn deliver(to: Option<PeerId>, connect: &str, lobby: Option<Lobby>) -> usize {
    deliver_to(to, connect, lobby).len()
}

/// `deliver`, saying who it reached.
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
