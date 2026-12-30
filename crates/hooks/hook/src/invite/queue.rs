//! Incoming invite queue, acceptance state, and room-code handling.

use std::sync::atomic::Ordering;
use std::time::Instant;

use peerparty_core::{Event, Lobby, PeerId};
use peerparty_protocol::ipc::Notice;

use super::delivery::{carriers, is_reply, join_request};
use super::state::{
    Decision, ForcedEntry, PENDING_FOR, Pending, STATE, joining, key, prune_forced,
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
    let now = Instant::now();
    let mut p = crate::sys::lock(&STATE.pending);
    p.sweep(now);
    let k = key(*from, connect, lobby.as_ref());
    let before = p.items.len();
    p.items
        .retain(|x| key(x.from, &x.connect, x.lobby.as_ref()) != k);
    if p.items.len() != before {
        p.recompute_next_expire();
    }
    let id = STATE.next_id.fetch_add(1, Ordering::Relaxed);
    log!("invite {id} from {from} waits for the player (auto-accept is off)");
    p.push(Pending {
        id,
        from: *from,
        connect: connect.clone(),
        lobby: lobby.clone(),
        at: now,
    });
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
    let now = Instant::now();
    let mut p = crate::sys::lock(&STATE.pending);
    p.items
        .retain(|x| x.code().is_none() && now.duration_since(x.at) < PENDING_FOR);
    p.recompute_next_expire();
    let id = STATE.next_id.fetch_add(1, Ordering::Relaxed);
    log!("room code {code} from {from} waits for the player (pending {id})");
    p.push(Pending {
        id,
        from,
        connect,
        lobby: None,
        at: now,
    });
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
    let now = Instant::now();
    let mut p = crate::sys::lock(&STATE.pending);
    p.sweep(now);
    p.items.iter().cloned().collect()
}

fn take_pending(id: u64) -> Option<Pending> {
    let mut p = crate::sys::lock(&STATE.pending);
    let i = p.items.iter().position(|x| x.id == id)?;
    STATE.changes.fetch_add(1, Ordering::Relaxed);
    p.remove(i)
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
    let i = p.items.iter().position(|x| x.id == id)?;
    if let Some(item) = p.items.get_mut(i)
        && let Some(code) = item.code().map(str::to_string)
    {
        item.at = Instant::now();
        return Some(Accepted::Code {
            from: item.from,
            code,
        });
    }
    STATE.changes.fetch_add(1, Ordering::Relaxed);
    Some(Accepted::Invite(p.remove(i)?))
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::invite::state::PendingQueue;

    fn make_invite(id: u64, from: u8, at: Instant) -> Pending {
        Pending {
            id,
            from: PeerId([from; 16]),
            connect: format!("+connect_lobby {id}"),
            lobby: None,
            at,
        }
    }

    fn make_code(id: u64, from: u8, at: Instant) -> Pending {
        Pending {
            id,
            from: PeerId([from; 16]),
            connect: format!("{CODE_PREFIX}CODE{id}"),
            lobby: None,
            at,
        }
    }

    #[test]
    fn pending_queue_empty_is_noop() {
        let mut q = PendingQueue::new();
        q.sweep(Instant::now());
        assert!(q.items.is_empty());
        assert_eq!(q.next_expire, None);
    }

    #[test]
    fn pending_queue_skips_sweep_before_cached_deadline() {
        let base = Instant::now();
        let future = base + PENDING_FOR + Duration::from_secs(60);
        let mut q = PendingQueue::new();
        // Seed an entry that is already expired at `base + PENDING_FOR` while keeping
        // `next_expire` strictly in the future to prove `sweep` skips before `next_expire`.
        q.items.push_back(make_invite(1, 1, base));
        q.next_expire = Some(future);

        q.sweep(base + PENDING_FOR);
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.next_expire, Some(future));

        // If `next_expire` is strictly after `now`, even a sweep right below it skips.
        q.next_expire = Some(base + PENDING_FOR + Duration::from_nanos(1));
        q.sweep(base + PENDING_FOR);
        assert_eq!(q.items.len(), 1);
    }

    #[test]
    fn pending_queue_exact_boundary_expiry_evicts_non_code() {
        let base = Instant::now();
        let mut q = PendingQueue::new();
        q.push(make_invite(1, 1, base));
        q.push(make_code(2, 2, base));
        assert_eq!(q.next_expire, base.checked_add(PENDING_FOR));

        let just_before = base + PENDING_FOR - Duration::from_nanos(1);
        q.sweep(just_before);
        assert_eq!(q.items.len(), 2);

        q.sweep(base + PENDING_FOR);
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].id, 2);
        assert_eq!(q.next_expire, None);
    }

    #[test]
    fn pending_queue_partial_expiry_advances_next_expire() {
        let base = Instant::now();
        let later = base + Duration::from_secs(30);
        let mut q = PendingQueue::new();
        q.push(make_invite(1, 1, base));
        q.push(make_invite(2, 2, later));
        assert_eq!(q.next_expire, base.checked_add(PENDING_FOR));

        q.sweep(base + PENDING_FOR);
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].id, 2);
        assert_eq!(q.next_expire, later.checked_add(PENDING_FOR));

        q.sweep(later + PENDING_FOR);
        assert!(q.items.is_empty());
        assert_eq!(q.next_expire, None);
    }

    #[test]
    fn pending_queue_remove_and_clear_update_next_expire() {
        let base = Instant::now();
        let later = base + Duration::from_secs(45);
        let mut q = PendingQueue::new();
        q.push(make_invite(1, 1, base));
        q.push(make_invite(2, 2, later));
        assert_eq!(q.next_expire, base.checked_add(PENDING_FOR));

        // Removing the earliest entry recomputes `next_expire` to the surviving entry.
        let removed = q.remove(0);
        assert_eq!(removed.map(|x| x.id), Some(1));
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.next_expire, later.checked_add(PENDING_FOR));

        // Removing the final entry clears `next_expire` to `None`.
        let removed_last = q.remove(0);
        assert_eq!(removed_last.map(|x| x.id), Some(2));
        assert!(q.items.is_empty());
        assert_eq!(q.next_expire, None);

        // `clear` empties items and resets `next_expire`.
        q.push(make_invite(3, 3, base));
        assert!(q.next_expire.is_some());
        q.clear();
        assert!(q.items.is_empty());
        assert_eq!(q.next_expire, None);
    }
}
