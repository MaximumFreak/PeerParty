//! Runtime state for invite routing, join-request tracking, and pending queue.

use peerparty_core::sync::traced::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::time::{Duration, Instant};

use peerparty_core::{Lobby, PeerId};

use super::delivery::join_request;
use super::types::{CODE_PREFIX, JOIN_WAIT};

/// How a front end handles an invite it is delivering to the game.
pub use peerparty_hook_rt::host::InviteDecision as Decision;

/// An invite waiting for the player.
#[derive(Clone, Debug)]
pub struct Pending {
    pub id: u64,
    pub from: PeerId,
    pub connect: String,
    pub lobby: Option<Lobby>,
    pub at: Instant,
}

impl Pending {
    /// What the overlay says about it, after the sender's name.
    pub fn kind(&self) -> &'static str {
        if self.connect.starts_with(CODE_PREFIX) {
            "sent you a room code"
        } else if join_request(&self.connect).is_some() {
            "asks to join you"
        } else {
            "invited you"
        }
    }

    /// The room code this carries, for an invite to a game that joins by code.
    pub fn code(&self) -> Option<&str> {
        self.connect.strip_prefix(CODE_PREFIX)
    }
}

pub(super) type Key = (PeerId, String, Option<String>);

pub(super) struct ForcedEntry {
    pub(super) key: Key,
    pub(super) pushed: Instant,
    pub(super) told: Option<Instant>,
}

/// Pending invites queue with a cached earliest expiry deadline for non-code entries.
pub(super) struct PendingQueue {
    pub(super) items: VecDeque<Pending>,
    pub(super) next_expire: Option<Instant>,
}

impl PendingQueue {
    pub(super) const fn new() -> Self {
        Self {
            items: VecDeque::new(),
            next_expire: None,
        }
    }

    pub(super) fn note_expiry(&mut self, at: Instant) {
        let Some(expire) = at.checked_add(PENDING_FOR) else {
            return;
        };
        self.next_expire = Some(match self.next_expire {
            Some(cur) if cur <= expire => cur,
            _ => expire,
        });
    }

    pub(super) fn recompute_next_expire(&mut self) {
        let mut next: Option<Instant> = None;
        for x in &self.items {
            if x.code().is_some() {
                continue;
            }
            if let Some(expire) = x.at.checked_add(PENDING_FOR) {
                next = Some(match next {
                    Some(cur) if cur <= expire => cur,
                    _ => expire,
                });
            }
        }
        self.next_expire = next;
    }

    pub(super) fn sweep(&mut self, now: Instant) {
        if match self.next_expire {
            None => true,
            Some(t) => now < t,
        } {
            return;
        }
        let mut next: Option<Instant> = None;
        self.items.retain(|x| {
            if x.code().is_some() {
                return true;
            }
            if now.duration_since(x.at) >= PENDING_FOR {
                return false;
            }
            if let Some(expire) = x.at.checked_add(PENDING_FOR) {
                next = Some(match next {
                    Some(cur) if cur <= expire => cur,
                    _ => expire,
                });
            }
            true
        });
        self.next_expire = next;
    }

    pub(super) fn push(&mut self, new: Pending) {
        let at = if new.code().is_none() {
            Some(new.at)
        } else {
            None
        };
        push_pending(&mut self.items, new);
        if let Some(at) = at {
            self.note_expiry(at);
        }
    }

    pub(super) fn remove(&mut self, i: usize) -> Option<Pending> {
        let removed = self.items.remove(i)?;
        if self.items.is_empty() {
            self.next_expire = None;
        } else if removed.code().is_none()
            && self.next_expire == removed.at.checked_add(PENDING_FOR)
        {
            self.recompute_next_expire();
        }
        Some(removed)
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.items.clear();
        self.next_expire = None;
    }
}

/// Consolidated runtime state for invite routing, join-request tracking, and pending queue.
///
/// Lock discipline: `joining` (`invite.joining`), `pending` (`invite.pending`), and `forced`
/// (`invite.forced`) are independent leaf mutexes; never hold more than one at a time, and
/// release before sending over LAN or invoking carriers.
pub(super) struct InviteState {
    pub(super) joining: Mutex<Vec<(PeerId, Instant)>>,
    pub(super) pending: Mutex<PendingQueue>,
    /// Invites the player accepted, and when a front end was first told so. A game often
    /// runs two SDKs' front ends, each handed the same invite and each asking `decision`:
    /// all of them hear "accepted" for `FORCED_FOR` from the first, not only whichever
    /// asked first. Unconsumed entries expire after `FORCED_PENDING_FOR`.
    pub(super) forced: Mutex<Vec<ForcedEntry>>,
    pub(super) join_workers: AtomicUsize,
    pub(super) next_id: AtomicU64,
    /// Bumped whenever the pending list changes, so ipc.rs knows to send it.
    pub(super) changes: AtomicU64,
}

impl InviteState {
    const fn new() -> Self {
        Self {
            joining: Mutex::new("invite.joining", Vec::new()),
            pending: Mutex::new("invite.pending", PendingQueue::new()),
            forced: Mutex::new("invite.forced", Vec::new()),
            join_workers: AtomicUsize::new(0),
            next_id: AtomicU64::new(1),
            changes: AtomicU64::new(0),
        }
    }
}

pub(super) static STATE: InviteState = InviteState::new();
pub(super) const FORCED_FOR: Duration = Duration::from_secs(2);
pub(super) const FORCED_PENDING_FOR: Duration = Duration::from_secs(30);

pub(super) fn prune_forced(forced: &mut Vec<ForcedEntry>) {
    forced.retain(|e| match e.told {
        Some(t) => t.elapsed() < FORCED_FOR,
        None => e.pushed.elapsed() < FORCED_PENDING_FOR,
    });
    if forced.len() > PENDING_MAX {
        let drop_n = forced.len() - PENDING_MAX;
        forced.drain(..drop_n);
    }
}

/// Unanswered invites are dropped after this long.
pub(super) const PENDING_FOR: Duration = Duration::from_secs(600);
/// Invites waiting at most, from one player and in all: a new one takes the place of
/// that player's oldest (or the oldest of all). Nobody sorts through more than a few,
/// and each is a row in the overlay and in every state update sent to it.
const PENDING_PER_PLAYER: usize = 3;
pub(super) const PENDING_MAX: usize = 32;

/// Adds an invite to the waiting ones, within the limits.
pub(super) fn push_pending(p: &mut VecDeque<Pending>, new: Pending) {
    let mut from_count = 0usize;
    let mut first_idx = None;
    for (i, x) in p.iter().enumerate() {
        if x.from == new.from {
            if first_idx.is_none() {
                first_idx = Some(i);
            }
            from_count += 1;
        }
    }
    let mut next_idx = first_idx.unwrap_or(0);
    while from_count >= PENDING_PER_PLAYER {
        let Some(i) = p
            .iter()
            .skip(next_idx)
            .position(|x| x.from == new.from)
            .map(|offset| next_idx + offset)
        else {
            break;
        };
        p.remove(i);
        next_idx = i;
        from_count -= 1;
    }
    while p.len() >= PENDING_MAX {
        p.pop_front();
    }
    p.push_back(new);
}

pub(super) fn key(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Key {
    (from, connect.to_string(), lobby.map(|l| l.id.clone()))
}

/// Whether we asked this player to invite us a moment ago (peeks; `decision` takes it).
pub(super) fn joining(from: PeerId) -> bool {
    crate::sys::lock(&STATE.joining)
        .iter()
        .any(|(p, t)| *p == from && t.elapsed() < JOIN_WAIT)
}
