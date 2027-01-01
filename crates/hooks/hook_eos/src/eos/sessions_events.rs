//! EOS Sessions LAN event handling and incoming session invite dispatch.

use peerparty_core::{Event, JoinResult, Lan, Lobby};

use super::state::{
    H, InviteAcceptedInfo, InviteReceivedInfo, JoinAcceptedInfo, MAX_SESSION_IDS, NS, PendingJoin,
    SESSION_INVALID, SESSION_NOT_ALLOWED, SESSION_TOO_MANY_PLAYERS, Session, done,
};
use crate::eos::abi::{self, result::*};
use crate::eos::ids::{self, intern};
use crate::eos::{Kind, call, for_each_listener, lan, later_after, trace};

/// A LAN invite to a session: the game hears it was received, then it is accepted once
/// the player accepts it (as lobby invites are).
fn receive_invite(from: peerparty_core::PeerId, connect: &str, lobby: Lobby) {
    let (invite_id, ui_event) =
        crate::eos::lock_sdk(&H, "eos.sessions.h").record_invite(lobby.clone(), from);
    let Some(me) = lan().map(|l| l.me()) else {
        return;
    };
    let (local, sender) = (ids::puid(me), ids::puid(from));
    trace("SessionInvite", || {
        format!("{invite_id} session={} from={from}", lobby.id)
    });
    let decision = crate::invite::decision(from, connect, Some(&lobby));
    if decision.received() {
        for_each_listener(Kind::SessionInviteReceived, None, |f, cd| {
            let info = InviteReceivedInfo {
                ClientData: cd,
                LocalUserId: local,
                TargetUserId: sender,
                InviteId: intern(&invite_id),
            };
            // SAFETY: `f` is a registered `SessionInviteReceived` listener.
            unsafe { call(f, &info) };
        });
    }
    if !decision.accept() {
        return;
    }
    if for_each_listener(Kind::SessionInviteAccepted, None, |f, cd| {
        let info = InviteAcceptedInfo {
            ClientData: cd,
            SessionId: intern(&lobby.id),
            LocalUserId: local,
            TargetUserId: sender,
            InviteId: intern(&invite_id),
        };
        // SAFETY: `f` is a registered `SessionInviteAccepted` listener.
        unsafe { call(f, &info) };
    }) {
        return;
    }
    for_each_listener(Kind::JoinSessionAccepted, None, |f, cd| {
        let info = JoinAcceptedInfo {
            ClientData: cd,
            LocalUserId: local,
            UiEventId: ui_event,
        };
        // SAFETY: `f` is a registered `JoinSessionAccepted` listener.
        unsafe { call(f, &info) };
    });
}

pub fn on_event(lan: &Lan, ev: &Event) {
    match ev {
        Event::SearchDone { search, results } => {
            let found = crate::eos::lock_sdk(&H, "eos.sessions.h")
                .search
                .finds
                .remove(search);
            let Some((handle, cb, cd, specific)) = found else {
                return;
            };
            {
                let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
                let h = &mut *h;
                for l in results {
                    crate::eos::shared_handles::fifo_insert_set(
                        &mut h.ids,
                        &mut h.ids_order,
                        l.id.clone(),
                        MAX_SESSION_IDS,
                    );
                }
                if let Some(s) = h.search.searches.get_mut(&handle) {
                    s.results = results.clone();
                    s.searching = false;
                }
            }
            trace("EOS_SessionSearch_Find(done)", || {
                format!("{} results", results.len())
            });
            let r = if specific && results.is_empty() {
                NOT_FOUND
            } else {
                SUCCESS
            };
            let info = abi::Completion {
                ResultCode: r,
                ClientData: cd,
            };
            // SAFETY: `cb` is the game-supplied EOS completion callback for `search_find`.
            unsafe { call(cb, &info) };
        }
        Event::JoinDone { lobby, result } => {
            let (token, count, code, evicted_waiting) = {
                let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
                let Some(waiting) = h.joins.remove(lobby) else {
                    return;
                };
                h.joins_order.retain(|k| k != lobby);
                let count = waiting.len();
                let code = match result {
                    JoinResult::Ok => SUCCESS,
                    JoinResult::Full => SESSION_TOO_MANY_PLAYERS,
                    JoinResult::NotAllowed | JoinResult::WrongSecret => SESSION_NOT_ALLOWED,
                    JoinResult::NotFound | JoinResult::TimedOut => SESSION_INVALID,
                };
                const MAX_DELIVERING: usize = 128;
                let evicted_waiting = if h.delivering.len() >= MAX_DELIVERING
                    && let Some(&oldest) = h.delivering.keys().min()
                {
                    h.delivering.remove(&oldest).map(|(_, w)| w)
                } else {
                    None
                };
                let token = h.next_delivery;
                h.next_delivery = h.next_delivery.wrapping_add(1);
                h.delivering.insert(token, (lobby.clone(), waiting));
                (token, count, code, evicted_waiting)
            };
            if let Some(evicted) = evicted_waiting {
                for w in evicted {
                    let info = abi::Completion {
                        ResultCode: LIMIT_EXCEEDED,
                        ClientData: w.cd,
                    };
                    // SAFETY: `w.cb` is the game-supplied EOS completion callback for `join_session`.
                    unsafe { call(w.cb, &info) };
                }
            }
            trace("EOS_Sessions_JoinSession(done)", || {
                format!("{lobby} {result:?} ({count} call(s))")
            });
            // As with lobbies: a LAN join beats any game's "joining" screen otherwise.
            if !later_after(crate::eos::lobby::JOIN_LATENCY, move || {
                deliver_join_token(token, code);
            }) {
                // Delayed queue is full: deliver immediately outside the lock rather than
                // leaving the game hung while `h.sessions` already reflects the join.
                deliver_join_token(token, code);
            }
        }
        Event::LobbyUpdated { lobby } if !lan.is_owner(lobby) => {
            crate::eos::lock_sdk(&H, "eos.sessions.h")
                .registered
                .remove(lobby);
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
            ..
        } if should_drop_session(lan.me(), *member, *status) => {
            // The host ended the session or removed us from it: drop local session state
            // and cancel any in-flight join completions.
            for w in drop_local_session(lobby) {
                done(w.cb, w.cd, SESSION_INVALID);
            }
        }
        Event::Invite {
            from,
            lobby: Some(lobby),
            connect,
        } if lobby.namespace == NS => receive_invite(*from, connect, lobby.clone()),
        _ => {}
    }
}

pub(super) fn should_drop_session(
    me: peerparty_core::PeerId,
    member: peerparty_core::PeerId,
    status: peerparty_core::MemberStatus,
) -> bool {
    matches!(status, peerparty_core::MemberStatus::Closed)
        || (member == me
            && matches!(
                status,
                peerparty_core::MemberStatus::Kicked
                    | peerparty_core::MemberStatus::Left
                    | peerparty_core::MemberStatus::Disconnected
            ))
}

pub(super) fn drop_local_session(lobby: &str) -> Vec<PendingJoin> {
    let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
    h.sessions.retain(|_, s| s.id != lobby);
    h.registered.remove(lobby);
    let mut out = h.joins.remove(lobby).unwrap_or_default();
    h.joins_order.retain(|k| k != lobby);
    h.delivering.retain(|_, (id, waiters)| {
        if id == lobby {
            out.append(waiters);
            false
        } else {
            true
        }
    });
    out
}

fn deliver_join_token(token: u64, code: i32) {
    let waiting = {
        let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
        let Some((lobby_id, mut waiting)) = h.delivering.remove(&token) else {
            return;
        };
        if code == SUCCESS {
            for w in &mut waiting {
                h.sessions.insert(
                    std::mem::take(&mut w.name),
                    Session {
                        id: lobby_id.clone(),
                        presence: w.presence,
                    },
                );
            }
        }
        waiting
    };
    for w in waiting {
        let info = abi::Completion {
            ResultCode: code,
            ClientData: w.cd,
        };
        // SAFETY: `w.cb` is the game-supplied EOS completion callback for `join_session`.
        unsafe { call(w.cb, &info) };
    }
}

#[cfg(test)]
mod deliver_tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
    static LAST_CODE: AtomicI32 = AtomicI32::new(-1);
    static LAST_CD: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn test_cb(info: *const abi::Completion) {
        // SAFETY: `deliver_join_token` passes a valid stack reference to `abi::Completion`.
        let info = unsafe { &*info };
        CALL_COUNT.fetch_add(1, Ordering::SeqCst);
        LAST_CODE.store(info.ResultCode, Ordering::SeqCst);
        LAST_CD.store(info.ClientData, Ordering::SeqCst);
    }

    #[test]
    fn deliver_join_token_invokes_callbacks_once_outside_lock() {
        CALL_COUNT.store(0, Ordering::SeqCst);
        LAST_CODE.store(-1, Ordering::SeqCst);
        LAST_CD.store(0, Ordering::SeqCst);

        let token = 0x51A0_0001;
        {
            let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
            h.delivering.insert(
                token,
                (
                    "test-lobby-deliver".into(),
                    vec![PendingJoin {
                        name: "slot".into(),
                        presence: false,
                        cb: test_cb as *const () as usize,
                        cd: 0xBEEF,
                    }],
                ),
            );
        }

        // First call removes the token and invokes the callback with the given result code.
        deliver_join_token(token, SUCCESS);
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(LAST_CODE.load(Ordering::SeqCst), SUCCESS);
        assert_eq!(LAST_CD.load(Ordering::SeqCst), 0xBEEF);
        {
            let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
            assert!(!h.delivering.contains_key(&token));
            let sess = h.sessions.remove("slot");
            assert_eq!(sess.map(|s| s.id).as_deref(), Some("test-lobby-deliver"));
        }

        // Second call is a no-op because the token was already removed.
        deliver_join_token(token, SESSION_INVALID);
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(LAST_CODE.load(Ordering::SeqCst), SUCCESS);

        // Non-SUCCESS delivery does not register a session entry.
        let err_token = 0x51A0_0002;
        {
            let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
            h.delivering.insert(
                err_token,
                (
                    "test-lobby-evicted".into(),
                    vec![PendingJoin {
                        name: "slot-err".into(),
                        presence: false,
                        cb: test_cb as *const () as usize,
                        cd: 0xCAFE,
                    }],
                ),
            );
        }
        deliver_join_token(err_token, LIMIT_EXCEEDED);
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);
        assert_eq!(LAST_CODE.load(Ordering::SeqCst), LIMIT_EXCEEDED);
        assert!(
            !crate::eos::lock_sdk(&H, "eos.sessions.h")
                .sessions
                .contains_key("slot-err")
        );
    }
}
