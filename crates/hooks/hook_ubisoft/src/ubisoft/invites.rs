//! Invites of the first Quazal games: a text message to a friend, whose body is the match's
//! number. The game sends it to the Secure server (MessageDelivery), which hands it to the
//! friend's game; that one then asks for the match by its number.
//!
//! Here it goes to the friend's copy as a PeerParty invite, with the match itself (see
//! `agora/sessions/invited.rs`), and that copy's own Secure server hands it over.

use std::collections::VecDeque;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use super::agora::invited;
use super::rmc::{self, DdlReader, DdlWriter};

/// Derives a stable Quazal PID from a PeerParty `PeerId`. It is 24 bits long: some games' menus
/// pass a friend's through a float, which rounds any more, and an invite then names nobody.
pub fn pid_from_peer(peer: PeerId) -> u32 {
    let raw = u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]);
    (raw & 0x00FF_FFFF).max(1000)
}

/// Returns the local player's stable Quazal PID.
pub fn local_pid() -> u32 {
    crate::net::lan_if_started()
        .map(|lan| pid_from_peer(lan.me()))
        .unwrap_or(1001)
}

/// MessageDelivery, and its one method, DeliverMessage.
pub(super) const PROTO_MESSAGE_DELIVERY: u16 = 0x1B;
pub(super) const DELIVER_MESSAGE: u32 = 1;

/// What a PeerParty invite of ours starts with; the match follows.
pub const CONNECT_PREFIX: &str = "ubisoft-match:";

const TEXT_MESSAGE: &str = "TextMessage";
/// As the game itself words it.
const SUBJECT: &str = "Join this match!";
/// The recipient is a player (and not a group of them).
const TO_PLAYER: u32 = 1;
/// The most that wait for a game that is not signed in yet.
const MAX_WAITING: usize = 8;

/// The messages for this copy's game, which its Secure server hands over.
static WAITING: Mutex<VecDeque<Vec<u8>>> = Mutex::new("ubisoft.invites", VecDeque::new());

/// Whom a message is for, and the match it names.
fn read(params: &[u8]) -> Option<(u32, [u8; 8])> {
    let mut r = DdlReader::new(params);
    if r.read_string()? != TEXT_MESSAGE {
        return None;
    }
    // The size of what follows, with and without its own size.
    let (_, _) = (r.read_u32()?, r.read_u32()?);
    let (_id, recipient) = (r.read_u32()?, r.read_u32()?);
    let (_recipient_type, _parent, _sender) = (r.read_u32()?, r.read_u32()?, r.read_u32()?);
    let (_received, _lifetime, _flags) = (r.read_u64()?, r.read_u32()?, r.read_u32()?);
    let (_subject, _sender_name) = (r.read_string()?, r.read_string()?);
    let number: i64 = r.read_string()?.trim().parse().ok()?;
    Some((recipient, number.to_le_bytes()))
}

/// The message `sender` sent, as the server hands it to the recipient's game.
fn write(sender: u32, name: &str, id: [u8; 8]) -> Vec<u8> {
    let mut m = DdlWriter::new();
    m.write_u32(1); // the message's own number
    m.write_u32(local_pid());
    m.write_u32(TO_PLAYER);
    m.write_u32(0); // the message it answers
    m.write_u32(sender);
    m.write_u64(0); // when it was received
    m.write_u32(0); // how long it is kept
    m.write_u32(0); // flags
    m.write_string(SUBJECT);
    m.write_string(name);
    m.write_string(&i64::from_le_bytes(id).to_string());
    let message = m.into_bytes();
    let mut w = DdlWriter::new();
    w.write_string(TEXT_MESSAGE);
    w.write_u32(message.len() as u32 + 4);
    w.write_buffer(&message);
    w.into_bytes()
}

/// The game invites a friend. `None`, an error to the game, for any other message, a match that
/// is not this copy's, and a friend who is not there.
pub(super) fn send(params: &[u8]) -> Option<()> {
    let refused = |why: &str| crate::log!("ubisoft: an invite the game sent is refused: {why}");
    let Some((recipient, id)) = read(params) else {
        refused("not a message that names a match");
        return None;
    };
    let Some(shared) = invited::share(id) else {
        refused("not a match of this copy's");
        return None;
    };
    let lan = crate::net::lan_if_started()?;
    let peers = lan.peers();
    let Some((to, _)) = peers.iter().find(|(p, _)| pid_from_peer(*p) == recipient) else {
        refused("its player is not here");
        return None;
    };
    let sent = lan.invite(Some(*to), &format!("{CONNECT_PREFIX}{shared}"), None) > 0;
    crate::log!("ubisoft: the game invites {to} to its match (sent: {sent})");
    sent.then_some(())
}

/// An invite from another player's copy, for this one's game to show.
pub(super) fn arrived(from: PeerId, connect: &str) {
    let Some(id) = connect
        .strip_prefix(CONNECT_PREFIX)
        .and_then(|text| invited::keep(from, text))
    else {
        return;
    };
    let name = crate::net::lan_if_started()
        .filter(|lan| lan.me() != from)
        .and_then(|lan| lan.peer_name(from))
        .unwrap_or_default();
    crate::log!("ubisoft: {from} invites this player to a match");
    let mut waiting = WAITING.lock();
    if waiting.len() >= MAX_WAITING {
        waiting.pop_front();
    }
    waiting.push_back(write(pid_from_peer(from), &name, id));
}

/// The next message for the game, as a request of the server's.
pub(super) fn next_request(call_id: u32) -> Option<Vec<u8>> {
    let params = WAITING.lock().pop_front()?;
    Some(rmc::encode_rmc_request(
        PROTO_MESSAGE_DELIVERY,
        call_id,
        DELIVER_MESSAGE,
        &params,
    ))
}

#[cfg(test)]
pub(super) mod tests;
