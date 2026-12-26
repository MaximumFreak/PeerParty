//! Matches a player was invited to. The invite itself carries the match, so the game can ask for
//! it at once, whether or not the host's presence has come.

use peerparty_core::PeerId;

use super::super::super::shared_matches::host_ip;
use super::*;

/// The most kept; the oldest goes first. A game asks for one right after its invite.
const MAX_KEPT: usize = 16;

/// Who invited, and the match as that player shared it, without its addresses.
static INVITED: Mutex<Vec<(PeerId, Session)>> = Mutex::new("ubisoft.agora.invited", Vec::new());

/// This copy's match `id`, to send with an invite.
pub(in crate::ubisoft) fn share(id: Id) -> Option<String> {
    MINE.lock().get(&id).map(Session::encode)
}

/// Keeps the match `from` invited to, and gives its id. `None` if `text` is not one.
pub(in crate::ubisoft) fn keep(from: PeerId, text: &str) -> Option<Id> {
    let session = Session::decode(text)?;
    let id = session.id;
    let mut kept = INVITED.lock();
    kept.retain(|(_, s)| s.id != id);
    if kept.len() >= MAX_KEPT {
        kept.remove(0);
    }
    kept.push((from, session));
    Some(id)
}

/// The match `id`, at the address its host is reached at now.
pub(super) fn by_id(id: Id) -> Option<Session> {
    let (from, session) = INVITED.lock().iter().find(|(_, s)| s.id == id)?.clone();
    let lan = crate::net::lan_if_started()?;
    Some(session.at(host_ip(lan, from)?.octets()))
}

#[cfg(test)]
mod tests;
