//! Friends and block-list endpoints backed by PeerParty's LAN peers for the
//! LootLocker local LAN stand-in.

use std::collections::HashSet;
use std::sync::OnceLock;

use peerparty_base::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::{all_known_players, error_json, local_identity};

/// Maximum number of locally tracked friend or block IDs.
const MAX_RELATIONSHIPS: usize = 256;
/// Maximum length of a player ID passed to relationship endpoints.
const MAX_ID_LEN: usize = 128;

#[derive(Default)]
struct SocialState {
    added_friends: HashSet<String>,
    removed_friends: HashSet<String>,
    blocked: HashSet<String>,
}

fn state() -> &'static Mutex<SocialState> {
    static STATE: OnceLock<Mutex<SocialState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("lootlocker.social", SocialState::default()))
}

fn clamp_id(s: &str) -> String {
    s.trim().chars().take(MAX_ID_LEN).collect()
}

/// Handles `/game/v1/player/friends*` and `/game/player/friends*`.
pub fn handle_friends(method: &str, clean_path: &str, body: &str) -> (u16, String) {
    let tail = clean_path
        .strip_prefix("/game/v1/player/friends")
        .or_else(|| clean_path.strip_prefix("/game/player/friends"))
        .unwrap_or("");

    match (method, tail) {
        ("GET", "" | "/") => {
            let me = local_identity();
            let known = all_known_players();
            let st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.social");

            let mut items = Vec::new();
            let mut seen_ids = HashSet::new();
            for p in &known {
                if p.player_ulid == me.player_ulid {
                    continue;
                }
                let id_str = p.player_id.to_string();
                if st.removed_friends.contains(&p.player_ulid)
                    || st.removed_friends.contains(&id_str)
                    || st.blocked.contains(&p.player_ulid)
                    || st.blocked.contains(&id_str)
                {
                    continue;
                }
                seen_ids.insert(p.player_ulid.clone());
                seen_ids.insert(id_str);
                items.push(Json::obj(vec![
                    ("player_id", Json::u64(p.player_id)),
                    ("player_ulid", Json::str(&p.player_ulid)),
                    ("public_uid", Json::str(&p.public_uid)),
                    ("name", Json::str(&p.player_name)),
                    ("online", Json::Bool(true)),
                ]));
            }
            let mut extras: Vec<String> = st.added_friends.iter().cloned().collect();
            extras.sort_unstable();
            for id in extras {
                if seen_ids.contains(&id) || st.blocked.contains(&id) {
                    continue;
                }
                items.push(Json::obj(vec![
                    ("player_id", Json::u64(id.parse::<u64>().unwrap_or(0))),
                    ("player_ulid", Json::str(&id)),
                    ("public_uid", Json::str(&id)),
                    ("name", Json::str(&id)),
                    ("online", Json::Bool(true)),
                ]));
            }

            let total = items.len() as i64;
            (
                200,
                Json::obj(vec![
                    ("friends", Json::Arr(items)),
                    (
                        "pagination",
                        Json::obj(vec![
                            ("total", Json::int(total)),
                            ("next_cursor", Json::Null),
                            ("previous_cursor", Json::Null),
                        ]),
                    ),
                ])
                .to_string(),
            )
        }
        ("GET", "/requests/incoming" | "/requests/outgoing" | "/requests") => (
            200,
            Json::obj(vec![
                ("requests", Json::Arr(Vec::new())),
                (
                    "pagination",
                    Json::obj(vec![
                        ("total", Json::int(0)),
                        ("next_cursor", Json::Null),
                        ("previous_cursor", Json::Null),
                    ]),
                ),
            ])
            .to_string(),
        ),
        ("POST", "" | "/") => {
            let req = Json::parse(body).unwrap_or(Json::Null);
            let target = req
                .get_str("player_ulid")
                .or_else(|| req.get_str("player_id"))
                .or_else(|| req.get_str("public_uid"))
                .map(clamp_id)
                .unwrap_or_default();
            if target.is_empty() {
                return (400, error_json("missing friend identifier"));
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.social");
            st.removed_friends.remove(&target);
            if st.added_friends.len() < MAX_RELATIONSHIPS {
                st.added_friends.insert(target.clone());
            }
            (
                200,
                Json::obj(vec![
                    ("success", Json::Bool(true)),
                    ("player_ulid", Json::str(target)),
                ])
                .to_string(),
            )
        }
        ("POST", rest) if rest.starts_with('/') => {
            let target = clamp_id(rest.trim_start_matches('/'));
            if target.is_empty() {
                return (400, error_json("missing friend identifier"));
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.social");
            st.removed_friends.remove(&target);
            if st.added_friends.len() < MAX_RELATIONSHIPS {
                st.added_friends.insert(target.clone());
            }
            (
                200,
                Json::obj(vec![
                    ("success", Json::Bool(true)),
                    ("player_ulid", Json::str(target)),
                ])
                .to_string(),
            )
        }
        ("DELETE", rest) if rest.starts_with('/') => {
            let target = clamp_id(rest.trim_start_matches('/'));
            if target.is_empty() {
                return (400, error_json("missing friend identifier"));
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.social");
            st.added_friends.remove(&target);
            if st.removed_friends.len() < MAX_RELATIONSHIPS {
                st.removed_friends.insert(target);
            }
            (204, String::new())
        }
        _ => (404, error_json("friends endpoint not found")),
    }
}

/// Handles `/game/v1/player/blocks*` and `/game/player/blocks*`.
pub fn handle_blocks(method: &str, clean_path: &str) -> (u16, String) {
    let tail = clean_path
        .strip_prefix("/game/v1/player/blocks")
        .or_else(|| clean_path.strip_prefix("/game/player/blocks"))
        .unwrap_or("");

    match (method, tail) {
        ("GET", "" | "/") => {
            let st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.social");
            let mut list: Vec<String> = st.blocked.iter().cloned().collect();
            list.sort_unstable();
            let arr: Vec<Json> = list
                .into_iter()
                .map(|id| Json::obj(vec![("player_ulid", Json::str(id))]))
                .collect();
            let total = arr.len() as i64;
            (
                200,
                Json::obj(vec![
                    ("blocked_players", Json::Arr(arr)),
                    (
                        "pagination",
                        Json::obj(vec![
                            ("total", Json::int(total)),
                            ("next_cursor", Json::Null),
                            ("previous_cursor", Json::Null),
                        ]),
                    ),
                ])
                .to_string(),
            )
        }
        ("POST", rest) if rest.starts_with('/') => {
            let target = clamp_id(rest.trim_start_matches('/'));
            if target.is_empty() {
                return (400, error_json("missing player identifier"));
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.social");
            if st.blocked.len() < MAX_RELATIONSHIPS {
                st.blocked.insert(target.clone());
            }
            (
                200,
                Json::obj(vec![
                    ("success", Json::Bool(true)),
                    ("player_ulid", Json::str(target)),
                ])
                .to_string(),
            )
        }
        ("DELETE", rest) if rest.starts_with('/') => {
            let target = clamp_id(rest.trim_start_matches('/'));
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.social");
            st.blocked.remove(&target);
            (204, String::new())
        }
        _ => (404, error_json("blocks endpoint not found")),
    }
}
