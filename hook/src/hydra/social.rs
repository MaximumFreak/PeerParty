//! WB Games Hydra friends, invitations, relationships, and presence synced
//! with PeerParty LAN peers.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::account_json;
use super::config::{account_id_of, local_identity};

const MAX_FRIENDS: usize = 256;

#[derive(Default)]
struct SocialState {
    extra_friends: BTreeSet<String>,
    outgoing_invites: BTreeSet<String>,
    incoming_invites: BTreeSet<String>,
}

fn state() -> &'static Mutex<SocialState> {
    static STATE: OnceLock<Mutex<SocialState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("hydra.social", SocialState::default()))
}

/// Collects all visible Hydra friend account IDs (live PeerParty LAN peers + explicit friends).
pub fn friend_ids() -> Vec<String> {
    let (_, my_id, _, _) = local_identity();
    let mut ids: BTreeSet<String> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "hydra.social");
        st.extra_friends.clone()
    };
    if let Some(lan) = crate::net::lan() {
        for (peer_id, _) in lan.peers() {
            let aid = account_id_of(peer_id);
            if aid != my_id {
                ids.insert(aid);
            }
        }
    }
    ids.into_iter().take(MAX_FRIENDS).collect()
}

/// Handles `/friends/*` and `/accounts/me/relationships/*` endpoints.
pub fn handle_social(method: &str, path: &str, body: &Json) -> (u16, Json) {
    let clean = path.split('?').next().unwrap_or(path);
    if clean == "/friends/me" && method == "GET" {
        let list: Vec<Json> = friend_ids()
            .into_iter()
            .map(|id| {
                Json::obj(vec![
                    ("account_id", Json::str(&id)),
                    ("account", account_json(&id)),
                    ("state", Json::str("accepted")),
                ])
            })
            .collect();
        return (
            200,
            Json::obj(vec![
                ("total", Json::U64(list.len() as u64)),
                ("friends", Json::Arr(list)),
            ]),
        );
    }

    if clean == "/friends/me/invitations/incoming" {
        let list: Vec<Json> = {
            let st = lock_ordered(state(), LockLevel::SdkState, "hydra.social");
            st.incoming_invites
                .iter()
                .map(|id| {
                    Json::obj(vec![
                        ("id", Json::str(id)),
                        ("sent_from", Json::str(id)),
                        ("account", account_json(id)),
                    ])
                })
                .collect()
        };
        return (
            200,
            Json::obj(vec![
                ("total", Json::U64(list.len() as u64)),
                ("invitations", Json::Arr(list)),
            ]),
        );
    }

    if clean == "/friends/me/invitations/outgoing" {
        let list: Vec<Json> = {
            let st = lock_ordered(state(), LockLevel::SdkState, "hydra.social");
            st.outgoing_invites
                .iter()
                .map(|id| {
                    Json::obj(vec![
                        ("id", Json::str(id)),
                        ("sent_to", Json::str(id)),
                        ("account", account_json(id)),
                    ])
                })
                .collect()
        };
        return (
            200,
            Json::obj(vec![
                ("total", Json::U64(list.len() as u64)),
                ("invitations", Json::Arr(list)),
            ]),
        );
    }

    if clean.starts_with("/friends/me/invitations") {
        let path_target = clean
            .strip_prefix("/friends/me/invitations/incoming/")
            .or_else(|| clean.strip_prefix("/friends/me/invitations/outgoing/"))
            .or_else(|| clean.strip_prefix("/friends/me/invitations/"))
            .filter(|s| !s.contains('/'));
        let target = body
            .get_str("account_id")
            .or_else(|| body.get_str("sent_to"))
            .or(path_target)
            .unwrap_or("")
            .trim()
            .to_string();
        if !target.is_empty() {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.social");
            match method {
                "POST" => {
                    if st.extra_friends.len() < MAX_FRIENDS {
                        st.extra_friends.insert(target.clone());
                    }
                    st.outgoing_invites.remove(&target);
                }
                "PUT" => {
                    st.incoming_invites.remove(&target);
                    if st.extra_friends.len() < MAX_FRIENDS {
                        st.extra_friends.insert(target.clone());
                    }
                }
                "DELETE" => {
                    st.incoming_invites.remove(&target);
                    st.outgoing_invites.remove(&target);
                }
                _ => {}
            }
        }
        return (200, Json::obj(vec![("ok", Json::Bool(true))]));
    }

    if let Some(target) = clean.strip_prefix("/friends/me/")
        && method == "DELETE"
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.social");
        st.extra_friends.remove(target);
        return (200, Json::obj(vec![("ok", Json::Bool(true))]));
    }

    // `/accounts/me/relationships/*`
    let friends: Vec<Json> = friend_ids()
        .into_iter()
        .map(|id| {
            Json::obj(vec![
                ("account_id", Json::str(&id)),
                ("account", account_json(&id)),
                ("relationship", Json::str("friend")),
            ])
        })
        .collect();
    (
        200,
        Json::obj(vec![
            ("total", Json::U64(friends.len() as u64)),
            ("relationships", Json::Arr(friends)),
        ]),
    )
}
