//! Incoming invite queue, acceptance state, and room-code handling.

use std::sync::atomic::Ordering;
use std::time::Instant;

use peerparty_core::{Event, Lobby, PeerId};
use peerparty_protocol::ipc::Notice;

use super::delivery::{carriers, is_reply, join_request};
use super::state::{
    Decision, ForcedEntry, PENDING_FOR, Pending, STATE, joining, key, prune_forced, push_pending,
};
use super::types::{CODE_PREFIX, Claim, InviteCarrier, JOIN_WAIT};
use crate::log;
use crate::net;

/// What to do with this invite (front ends call it once per delivery).
pub fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Decision {
    let k = key(from, connect, lobby);
    let was_joining = {
        let mut j = crate::sys::lock(&STATE.joining);
        if let Some(i) = j
            .iter()
            .position(|(p, t)| *p == from && t.elapsed() < JOIN_WAIT)
        {
            j.remove(i);
            true
        } else {
            false
        }
    };
    if was_joining {
        log!("join: {from} invited us as asked; accepted");
        let now = Instant::now();
        let mut forced = crate::sys::lock(&STATE.forced);
        prune_forced(&mut forced);
        forced.push(ForcedEntry {
            key: k,
            pushed: now,
            told: Some(now),
        });
        return Decision::Forced;
    }
    {
        let mut forced = crate::sys::lock(&STATE.forced);
        prune_forced(&mut forced);
        if let Some(entry) = forced.iter_mut().find(|e| e.key == k) {
            entry.told.get_or_insert_with(Instant::now);
            return Decision::Forced;
        }
    }
    if auto_for(from) {
        Decision::Auto
    } else {
        Decision::Ask
    }
}

/// Invites accepted without asking: when the player said so, or when there's no
/// overlay to ask in, and never from a public player (a stranger), whose invites
/// always wait for the player.
fn auto_for(from: PeerId) -> bool {
    let trust = crate::net::lan_if_started().and_then(|l| l.peer_trust(from));
    auto_rule(crate::config::settings::auto_accept(), overlay_on(), trust)
}

/// `auto_for` from what it depends on. With the overlay off (the game started without
/// the launcher's pipe) an invite that waited would wait until it expired, since
/// nothing can show it: LAN and room players' invites go through as if auto-accept
/// were on. A stranger's still wait, and so go nowhere, which is the safe side.
pub(super) fn auto_rule(
    auto_accept: bool,
    overlay: bool,
    trust: Option<peerparty_core::Trust>,
) -> bool {
    trust != Some(peerparty_core::Trust::Public) && (auto_accept || !overlay)
}

/// Whether the overlay can show waiting invites. Tests run without the launcher's pipe
/// and test the waiting itself, so they count as having one.
fn overlay_on() -> bool {
    cfg!(test) || crate::ipc::enabled()
}

/// A fresh invite from the LAN (net.rs, before it reaches the front ends). Unless
/// invites are accepted at once, it waits for the player.
pub fn arrived(ev: &Event) {
    let Event::Invite {
        from,
        connect,
        lobby,
    } = ev
    else {
        return;
    };
    // The game asks the player itself.
    let in_game = |c: &&InviteCarrier| (c.accept_invite)(connect, None) == Claim::InGame;
    if auto_for(*from) || is_reply(connect) || joining(*from) || carriers().iter().any(in_game) {
        return;
    }
    let mut p = crate::sys::lock(&STATE.pending);
    p.retain(|x| x.code().is_some() || x.at.elapsed() < PENDING_FOR);
    let k = key(*from, connect, lobby.as_ref());
    p.retain(|x| key(x.from, &x.connect, x.lobby.as_ref()) != k);
    let id = STATE.next_id.fetch_add(1, Ordering::Relaxed);
    log!("invite {id} from {from} waits for the player (auto-accept is off)");
    push_pending(
        &mut p,
        Pending {
            id,
            from: *from,
            connect: connect.clone(),
            lobby: lobby.clone(),
            at: Instant::now(),
        },
    );
    STATE.changes.fetch_add(1, Ordering::Relaxed);
}

/// A room code from another player (net.rs, instead of passing it to the game): it
/// stays in the overlay (overwriting any earlier room code) until replaced by a new one
/// or dismissed.
pub fn code_arrived(from: PeerId, code: &str) {
    let Some(code) = crate::invite::typing::clean_code(code) else {
        return;
    };
    let connect = format!("{CODE_PREFIX}{code}");
    let mut p = crate::sys::lock(&STATE.pending);
    p.retain(|x| x.code().is_none() && x.at.elapsed() < PENDING_FOR);
    let id = STATE.next_id.fetch_add(1, Ordering::Relaxed);
    log!("room code {code} from {from} waits for the player (pending {id})");
    push_pending(
        &mut p,
        Pending {
            id,
            from,
            connect,
            lobby: None,
            at: Instant::now(),
        },
    );
    STATE.changes.fetch_add(1, Ordering::Relaxed);
}

/// The overlay's "type what's on the clipboard": a code copied from a chat, say.
pub fn type_clipboard() {
    match crate::invite::typing::clipboard_text()
        .and_then(|t| crate::invite::typing::clean_code(&t))
    {
        Some(code) => crate::invite::typing::type_code(code),
        None => {
            log!("type: nothing on the clipboard that looks like a room code");
            crate::ipc::note_notice(Notice::no_code_to_paste());
        }
    }
}

/// Invites waiting for the player, oldest first.
pub fn pending() -> Vec<Pending> {
    let mut p = crate::sys::lock(&STATE.pending);
    p.retain(|x| x.code().is_some() || x.at.elapsed() < PENDING_FOR);
    p.clone()
}

fn take_pending(id: u64) -> Option<Pending> {
    let mut p = crate::sys::lock(&STATE.pending);
    let i = p.iter().position(|x| x.id == id)?;
    STATE.changes.fetch_add(1, Ordering::Relaxed);
    Some(p.remove(i))
}

/// Looks up pending invite `id` for acceptance: a room code stays in `PENDING` (so the
/// player can type it again if it missed the input box), while any other invite is
/// removed.
#[expect(
    clippy::large_enum_variant,
    reason = "short-lived return value from accept_pending"
)]
pub(super) enum Accepted {
    Code { from: PeerId, code: String },
    Invite(Pending),
}

pub(super) fn accept_pending(id: u64) -> Option<Accepted> {
    let mut p = crate::sys::lock(&STATE.pending);
    let i = p.iter().position(|x| x.id == id)?;
    if let Some(code) = p[i].code().map(str::to_string) {
        p[i].at = Instant::now();
        return Some(Accepted::Code {
            from: p[i].from,
            code,
        });
    }
    STATE.changes.fetch_add(1, Ordering::Relaxed);
    Some(Accepted::Invite(p.remove(i)))
}

/// The player accepted an invite in the overlay: a room code is typed into the game
/// while staying available until overwritten or dismissed; anything else goes to the
/// front ends again and this time they accept it.
pub fn accept(id: u64) -> bool {
    match accept_pending(id) {
        None => false,
        Some(Accepted::Code { from, code }) => {
            log!("room code {code} from {from} accepted by the player: typing it into the game");
            crate::invite::typing::type_code(code);
            true
        }
        Some(Accepted::Invite(inv)) => {
            log!("invite {id} from {} accepted by the player", inv.from);
            {
                let mut forced = crate::sys::lock(&STATE.forced);
                prune_forced(&mut forced);
                forced.push(ForcedEntry {
                    key: key(inv.from, &inv.connect, inv.lobby.as_ref()),
                    pushed: Instant::now(),
                    told: None,
                });
            }
            net::redeliver(Event::Invite {
                from: inv.from,
                connect: inv.connect,
                lobby: inv.lobby,
            });
            true
        }
    }
}

/// The player declined: a request to join hears no, anything else is just dropped.
pub fn decline(id: u64) -> bool {
    let Some(inv) = take_pending(id) else {
        return false;
    };
    log!("invite {id} from {} declined by the player", inv.from);
    if let Some(j) = join_request(&inv.connect) {
        (j.decline)(inv.from);
    }
    true
}
