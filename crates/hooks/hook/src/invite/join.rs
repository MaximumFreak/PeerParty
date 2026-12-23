//! Join-request handling and invite-readiness diagnostics (`why_not`).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peerparty_core::PeerId;
use peerparty_protocol::ipc::{InviteBlock, Notice};

use super::queue::STATE;
use super::triggers::beep;
use super::{carriers, current_lobby, deliver, here, my_connect, name_of};
use crate::log;
use crate::net;

/// The connect string of a "please invite me" message (the overlay's Join button). A
/// copy that gets one invites the sender to where it is.
pub const JOIN_REQUEST: &str = "peerparty:join-request";

/// Players we asked to invite us, and when: their invite is accepted without asking.
pub(super) const JOIN_WAIT: Duration = Duration::from_secs(20);

/// The answers to a Join request that sends no invite, back to the player who asked:
/// they're with us already, or we aren't anywhere to invite them to.
pub const JOIN_TOGETHER: &str = "peerparty:join-together";
pub const JOIN_NOWHERE: &str = "peerparty:join-nowhere";
/// The first PeerParty that understands them.
const ANSWERS_SINCE: (u32, u32, u32) = (0, 4, 7);

/// Whether `peer` plays with us in a session whose lobbies don't say so (a carrier's
/// `in_our_session`, as Demonware's over Steam): such a game makes a fresh lobby for
/// each player who joins.
pub fn in_our_session(peer: PeerId) -> bool {
    carriers().iter().any(|c| (c.in_our_session)(peer))
}

/// Whether `peer` is with us already: in the lobby we're in, through any SDK, or in our
/// game's session.
fn with_us(peer: PeerId) -> bool {
    in_our_session(peer)
        || here()
            .or_else(current_lobby)
            .is_some_and(|l| l.member(peer).is_some())
}

/// The overlay's Join button: asks `peer` to invite us to where it is. A player we're
/// with already is told so instead of asked.
pub fn request_join(peer: PeerId) {
    let Some(lan) = net::lan() else { return };
    if with_us(peer) {
        log!("join: {peer} is with us already; not asking for an invite");
        join_answered(peer, JOIN_TOGETHER);
        beep(false);
        return;
    }
    {
        let mut j = crate::sys::lock(&STATE.joining);
        j.retain(|(p, t)| *p != peer && t.elapsed() < JOIN_WAIT);
        j.push((peer, Instant::now()));
    }
    let n = lan.invite(Some(peer), JOIN_REQUEST, None);
    log!(
        "join: asked {peer} to invite us ({})",
        if n > 0 { "sent" } else { "not reachable" }
    );
}

/// Maximum concurrent background workers answering incoming `JOIN_REQUEST` messages.
const JOIN_WORKERS_MAX: usize = 4;

struct JoinWorkerGuard;

impl Drop for JoinWorkerGuard {
    fn drop(&mut self) {
        STATE.join_workers.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A player asked us to invite them (net.rs, instead of passing it to the game).
pub fn join_requested(from: PeerId) {
    if STATE
        .join_workers
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < JOIN_WORKERS_MAX).then_some(n + 1)
        })
        .is_err()
    {
        log!("join: too many concurrent join requests; ignoring {from}");
        return;
    }
    log!("join: {from} asked to be invited");
    // Off the game's tick: inviting reads the front ends' lobbies under their locks.
    let guard = JoinWorkerGuard;
    if let Err(err) = std::thread::Builder::new()
        .name("peerparty-join".into())
        .spawn(move || {
            let _guard = guard;
            let connect = my_connect();
            let lobby = here();
            // Older copies would show the answer as an invite to nowhere.
            let answer = |what: &str| {
                if let Some(lan) = net::lan_if_started()
                    && net::peer_at_least(lan, from, ANSWERS_SINCE)
                {
                    lan.invite(Some(from), what, None);
                }
            };
            if with_us(from) {
                log!(
                    "join: {from} is with us already (our lobby or our game's session); telling them so"
                );
                answer(JOIN_TOGETHER);
                return;
            }
            if connect.is_empty() && lobby.is_none() {
                let why = why_not_with(&net::fronts());
                log!("join: nothing to invite {from} to yet: {}", why.english());
                crate::ipc::note_notice(Notice::join_asked(why));
                answer(JOIN_NOWHERE);
                return;
            }
            deliver(Some(from), &connect, lobby);
        })
    {
        log!("join: failed to spawn worker for {from}: {err}");
    }
}

/// A player we asked to invite us answered without an invite (`JOIN_TOGETHER` or
/// `JOIN_NOWHERE`): the overlay says why nothing came.
pub fn join_answered(from: PeerId, what: &str) {
    crate::sys::lock(&STATE.joining).retain(|(p, _)| *p != from);
    let name = name_of(from);
    if what == JOIN_TOGETHER {
        log!("join: {from} says we're with them already");
        crate::ipc::note_notice(Notice::already_together(&name));
    } else {
        log!("join: {from} isn't anywhere we can join yet");
        crate::ipc::note_notice(Notice::cant_join(&name));
    }
}

/// Whether we asked this player to invite us a moment ago (peeks; `decision` takes it).
pub(super) fn joining(from: PeerId) -> bool {
    crate::sys::lock(&STATE.joining)
        .iter()
        .any(|(p, t)| *p == from && t.elapsed() < JOIN_WAIT)
}

/// Whether there's anywhere to invite to yet (never starts the LAN; see current_lobby).
pub fn can_invite() -> bool {
    net::lan_if_started().is_some() && (!my_connect().is_empty() || here().is_some())
}

/// Why nothing can be invited to, for the overlay; None when inviting works now.
pub fn why_not() -> Option<InviteBlock> {
    if can_invite() {
        return None;
    }
    if net::official_servers() {
        return Some(InviteBlock::OfficialServers);
    }
    let fronts = net::fronts();
    Some(why_not_with(&fronts))
}

/// `why_not` for these active front ends: a game whose only online services are ones
/// PeerParty can't hand an invite to (Xbox's invites and PlayFab Party only, say) is
/// told so, instead of being asked to host first.
pub(super) fn why_not_with(fronts: &[net::Front]) -> InviteBlock {
    why_not_for(
        fronts,
        &crate::config::modes::official_in_use(),
        &net::services_off(),
        crate::photon::local_room(),
        current_lobby().is_some(),
    )
}

/// `why_not_with`, given the services left on their official servers this run: a game
/// that hosts its rooms there (Photon's cloud, say) has nothing PeerParty can invite to,
/// however many rooms it made, so it's told to use the game's own codes. A game hosting
/// a Photon room on PeerParty's own servers (`photon_room`) is hosting: Photon has no
/// invites, so it's told how the others join it instead of to host first. A game whose
/// services were turned off for it (`off`, PEERPARTY_SKIP) and that plays through none
/// PeerParty answers is told which, not to host first: its lobbies never reach
/// PeerParty. A game in a lobby PeerParty knows (`in_lobby`) but with no way to hand it
/// over is told how PeerParty learns one (`LearnFirst`). The layers that count as off
/// are the ones lobbies travel through (catalog.rs `carries_lobbies`: voice and sign-in
/// layers don't), and the front ends that carry an invite are the catalog's too
/// (`Front::carries_invites`).
pub(super) fn why_not_for(
    fronts: &[net::Front],
    official: &[&str],
    off: &[&str],
    photon_room: Option<String>,
    in_lobby: bool,
) -> InviteBlock {
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    if !official.is_empty() {
        return InviteBlock::Official(names(official));
    }
    if let Some(room) = photon_room {
        return InviteBlock::PhotonRoom(room);
    }
    let carried = fronts.iter().any(|f| f.carries_invites());
    let off: Vec<&str> = off
        .iter()
        .copied()
        .filter(|l| peerparty_protocol::catalog::carries_lobbies(l))
        .collect();
    if !off.is_empty() && !carried {
        return InviteBlock::LayersOff(names(&off));
    }
    if !fronts.is_empty() && !carried {
        let labels: Vec<&str> = fronts.iter().map(|f| f.label()).collect();
        return InviteBlock::Unsupported(names(&labels));
    }
    if in_lobby {
        return InviteBlock::LearnFirst;
    }
    InviteBlock::HostFirst
}
