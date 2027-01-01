use super::routes::{WAITS, pruned};
use super::*;
use crate::net;
use crate::rallyhere::notify;
use crate::rallyhere::users::player_uuid;
use std::collections::VecDeque;

// ---- notifications ----

/// Why a session is looked at again (`told`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// We made it: nothing to tell.
    Create,
    /// We left it: nothing to tell.
    Leave,
    /// The leader's PATCH: `session_updated` even when nothing the session shows changed.
    Patch,
    /// Any other change, ours or the LAN's.
    Other,
}

/// What each copy last told its player about each session it is in, by our peer id (one
/// process may hold two copies) and session id: the lobby as it was then.
pub(super) static SEEN: Mutex<VecDeque<((PeerId, String), Lobby)>> =
    Mutex::new("rallyhere.session.seen", VecDeque::new());

/// Sessions seen, for every copy in the process. Over it, the ones gone from this copy
/// go first, then the oldest seen.
pub(super) const MAX_SEEN: usize = 256;

/// The notifications (`API §8`) of a session going from `old` to `new` on one copy, one
/// per kind of change: a player came, a player went, the instance, the browser info, and
/// anything else the session JSON shows (joinability, teams, region, platform session,
/// short code, a remaining player's fields, a leader moving while staying).
pub fn changes(old: &Lobby, new: &Lobby) -> Vec<&'static str> {
    let mut out = Vec::new();
    if new.members.iter().any(|m| old.member(m.id).is_none()) {
        out.push(notify::PLAYER_ADDED);
    }
    if old.members.iter().any(|m| new.member(m.id).is_none()) {
        out.push(notify::PLAYER_REMOVED);
    }
    // The rest, seen through the players in both. A joiner's own fields follow its join
    // (they reach the leader just after it): part of the join, not another change.
    let stayed: Vec<PeerId> = new
        .members
        .iter()
        .filter(|m| {
            old.member(m.id)
                .is_some_and(|was| !(was.attrs.is_empty() && !m.attrs.is_empty()))
        })
        .map(|m| m.id)
        .collect();
    // A leader who went: the next leading is part of that going.
    let old_owner = if new.member(old.owner).is_none() {
        new.owner
    } else {
        old.owner
    };
    let (mut so, mut sn) = (Session::from_lobby(old), Session::from_lobby(new));
    // The health is reported every few seconds and isn't a change to tell.
    let steady = |i: &Option<Json>| {
        i.as_ref().map(|i| {
            Json::Obj(
                i.as_obj()
                    .iter()
                    .filter(|(k, _)| k != "instance_health")
                    .cloned()
                    .collect(),
            )
        })
    };
    let instance_changed = steady(&so.instance) != steady(&sn.instance);
    let browser_changed = so.browser != sn.browser;
    so.instance = None;
    so.browser = None;
    sn.instance = None;
    sn.browser = None;
    let view = |l: &Lobby, s: Session, owner: PeerId| {
        let mut v = l.clone();
        v.attrs = s.to_attrs();
        v.owner = owner;
        v.members.retain(|m| stayed.contains(&m.id));
        render(&v)
    };
    if view(old, so, old_owner) != view(new, sn, new.owner) {
        out.push(notify::SESSION_UPDATED);
    }
    if instance_changed {
        out.push(notify::INSTANCE_UPDATED);
    }
    if browser_changed {
        out.push(notify::BROWSER_UPDATED);
    }
    out
}

/// Looks at session `id` on `lan`'s copy again: what changed since it was last seen goes
/// to the player's queue, as (message, ETag after it).
pub(super) fn observe(
    seen: &mut VecDeque<((PeerId, String), Lobby)>,
    lan: &Lan,
    id: &str,
    why: Why,
) -> Vec<(&'static str, String)> {
    let me = lan.me();
    let at = seen.iter().position(|((p, i), _)| *p == me && i == id);
    let now = lan
        .lobby(id)
        .filter(|l| l.namespace == NS && l.member(me).is_some());
    let old = at.and_then(|i| seen.remove(i)).map(|(_, l)| l);
    let notes = match (why, old, &now) {
        (Why::Create | Why::Leave, _, _) => Vec::new(),
        (_, None, None) => Vec::new(),
        // We joined (our own join, or the LAN's answer to it).
        (_, None, Some(l)) => vec![(notify::PLAYER_ADDED, etag_for(lan, l))],
        // Removed or the session closed, not by our leave (which says `Leave`).
        (_, Some(old), None) => vec![(notify::PLAYER_REMOVED, etag_for(lan, &old))],
        (_, Some(old), Some(l)) => {
            let mut v: Vec<_> = changes(&old, l)
                .into_iter()
                .map(|m| (m, etag_for(lan, l)))
                .collect();
            if v.is_empty() && why == Why::Patch {
                v.push((notify::SESSION_UPDATED, etag_for(lan, l)));
            }
            v
        }
    };
    if let Some(l) = now
        && why != Why::Leave
    {
        if seen.len() >= MAX_SEEN {
            seen.retain(|((p, i), _)| *p != me || lan.lobby(i).is_some());
        }
        if seen.len() >= MAX_SEEN {
            seen.pop_front();
        }
        seen.push_back(((me, id.to_string()), l));
    }
    notes
}

/// The notifications of one change, together: a waiting poll gets all or none of them.
pub(super) fn send(lan: &Lan, id: &str, notes: Vec<(&'static str, String)>) {
    notify::push(&player_uuid(lan.me()), id, &notes);
}

/// Makes a change to session `id` on `lan` (`change`), then tells our player what it
/// changed. The change and the look after it are one step for the pump, so a change is
/// told once, by whichever looks first. A failed change is looked at as `Other`.
pub fn told<T, E>(
    lan: &Lan,
    id: &str,
    why: Why,
    change: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let mut seen = crate::rallyhere::lock_sdk(&SEEN, "rallyhere.session.seen");
    let out = change();
    let notes = observe(
        &mut seen,
        lan,
        id,
        if out.is_ok() { why } else { Why::Other },
    );
    drop(seen);
    send(lan, id, notes);
    out
}

pub(super) fn was_seen(lan: &Lan, id: &str) -> bool {
    crate::rallyhere::lock_sdk(&SEEN, "rallyhere.session.seen")
        .iter()
        .any(|((p, i), _)| *p == lan.me() && i == id)
}

// ---- the LAN's events ----

/// Starts (once) the thread that keeps the LAN going for this layer and hands its events
/// to `on_events`: a game whose only multiplayer service is RallyHere has nothing else
/// that ticks the LAN.
pub fn start_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        // The stand-in is answering, so its sessions may carry the longer public values.
        crate::rallyhere::wanted();
        net::subscribe(net::Front::RallyHere);
        std::thread::spawn(|| {
            loop {
                let events = net::take(net::Front::RallyHere);
                if let Some(lan) = net::lan_if_started() {
                    on_events(lan, &events);
                }
                net::wait_events(net::Front::RallyHere, Duration::from_millis(50));
            }
        });
    });
}

/// On the leader's copy: drops what the leader set for `who` (a player who left, dropped
/// or was removed) and for anyone no longer a member, so that a rejoin starts from what
/// the player says itself.
pub(super) fn forget_overrides(lan: &Lan, id: &str, who: Option<PeerId>) {
    let Some(mut l) = lan.lobby(id) else { return };
    if l.owner != lan.me() || !lan.is_owner(id) {
        return;
    }
    let mut s = Session::from_lobby(&l);
    let before = s.overrides.len();
    if let Some(p) = who {
        let uuid = player_uuid(p);
        s.overrides.retain(|(u, _)| *u != uuid);
    }
    pruned(&mut s, &l);
    if s.overrides.len() != before {
        l.attrs = s.to_attrs();
        let _ = lan.update(id, Some(&l), &[], &[]);
    }
}

/// What the LAN says about the sessions `lan` holds: who joined, left or now leads goes
/// to the log, and each change to the player's notifications. Returns the sessions the
/// events touched (or that we were in and are gone), once each.
pub fn on_events(lan: &Lan, events: &[Event]) -> Vec<String> {
    let mut touched: Vec<String> = Vec::new();
    for ev in events {
        // The results of our searches and joins go to the request waiting for them.
        match ev {
            Event::SearchDone { search, results } => {
                let (m, cv) = &*WAITS;
                let mut w = crate::sys::lock(m);
                w.record_search((lan.me(), *search), results.clone());
                cv.notify_all();
            }
            Event::JoinDone { lobby, result } => {
                let (m, cv) = &*WAITS;
                let mut w = crate::sys::lock(m);
                w.record_join((lan.me(), lobby.clone()), *result);
                cv.notify_all();
            }
            _ => {}
        }
        let (id, status) = match ev {
            Event::LobbyUpdated { lobby }
            | Event::MemberUpdated { lobby, .. }
            | Event::JoinDone { lobby, .. } => (lobby, None),
            Event::MemberStatus {
                lobby,
                member,
                status,
            } => (lobby, Some((*member, *status))),
            _ => continue,
        };
        // A session we were in may be gone (we were removed, or it closed).
        if !lan.lobby(id).is_some_and(|l| l.namespace == NS) && !was_seen(lan, id) {
            continue;
        }
        if let Some((member, status)) = status {
            let what = match status {
                MemberStatus::Joined => "joined",
                MemberStatus::Left => "left",
                MemberStatus::Disconnected => "dropped out of",
                MemberStatus::Kicked => "was removed from",
                MemberStatus::Promoted => "leads",
                MemberStatus::Closed => "closed",
            };
            log!("rallyhere: {} {what} session {id}", player_uuid(member));
            // What the leader set for a player goes when the player does (or leadership moves).
            // Not on `Joined`: the LAN can deliver a join event after the leader has already
            // seen the member in the lobby and patched it, which would wipe the fresh override.
            match status {
                MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
                    forget_overrides(lan, id, Some(member));
                }
                MemberStatus::Promoted => forget_overrides(lan, id, None),
                MemberStatus::Joined | MemberStatus::Closed => {}
            }
        }
        if !touched.contains(id) {
            touched.push(id.clone());
        }
    }
    for id in &touched {
        let _ = told(lan, id, Why::Other, || Ok::<(), ()>(()));
    }
    touched
}

#[cfg(test)]
mod tests {
    use super::super::routes::{MAX_WAITS, Waits};
    use super::*;

    #[test]
    fn waits_evicts_oldest_not_arbitrary() {
        let me = PeerId([1; 16]);
        let mut w = Waits::default();
        for i in 0..MAX_WAITS as u64 {
            w.record_search((me, i), Vec::new());
            w.record_join((me, format!("s-{i}")), JoinResult::Ok);
        }
        // Refresh key 0 so key 1 is evicted next.
        w.record_search((me, 0), Vec::new());
        w.record_join((me, "s-0".into()), JoinResult::Ok);
        w.record_search((me, MAX_WAITS as u64), Vec::new());
        w.record_join((me, format!("s-{MAX_WAITS}")), JoinResult::Ok);

        assert_eq!(w.searches.len(), MAX_WAITS);
        assert!(w.searches.contains_key(&(me, 0)));
        assert!(!w.searches.contains_key(&(me, 1)));
        assert!(w.searches.contains_key(&(me, MAX_WAITS as u64)));

        assert_eq!(w.joins.len(), MAX_WAITS);
        assert!(w.joins.contains_key(&(me, "s-0".into())));
        assert!(!w.joins.contains_key(&(me, "s-1".into())));
        assert!(w.joins.contains_key(&(me, format!("s-{MAX_WAITS}"))));
    }
}
