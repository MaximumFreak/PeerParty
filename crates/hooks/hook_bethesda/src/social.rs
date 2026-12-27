//! Bethesda.net presence (`/presence/v1/*`) and friends (`/social/v3/friends/*`)
//! handlers backed by PeerParty LAN peers.

use std::sync::OnceLock;

use peerparty_base::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::sdk_config::{account_id_of, local_identity, resolve_display_name, user_guid_of};

#[derive(Clone, Debug)]
struct LocalPresence {
    appear_offline: bool,
    do_not_disturb: bool,
    status: String,
}

impl Default for LocalPresence {
    fn default() -> Self {
        Self {
            appear_offline: false,
            do_not_disturb: false,
            status: "online".into(),
        }
    }
}

fn presence_state() -> &'static Mutex<LocalPresence> {
    static STATE: OnceLock<Mutex<LocalPresence>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("bethesda.presence", LocalPresence::default()))
}

fn current_lan_friends() -> Vec<Json> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Vec::new();
    };
    let me = lan.me();
    lan.peers()
        .into_iter()
        .filter(|(peer, _)| *peer != me)
        .map(|(peer, name)| {
            let id = account_id_of(peer);
            let guid = user_guid_of(peer);
            let display = if name.trim().is_empty() {
                resolve_display_name(&id)
            } else {
                name
            };
            Json::obj(vec![
                ("id", Json::str(&id)),
                ("account_id", Json::str(&id)),
                ("buid", Json::str(&guid)),
                ("username", Json::str(&display)),
                ("display_name", Json::str(&display)),
                ("screen_name", Json::str(&display)),
                ("status", Json::str("online")),
                ("presence", Json::str("ONLINE")),
                ("updated_at", Json::str(now_iso())),
            ])
        })
        .collect()
}

fn presence_snapshot_json(st: &LocalPresence) -> Json {
    let (_, account_id, user_guid, display_name) = local_identity();
    let effective = if st.appear_offline {
        "offline"
    } else if st.do_not_disturb {
        "dnd"
    } else {
        st.status.as_str()
    };
    Json::obj(vec![
        ("account_id", Json::str(&account_id)),
        ("buid", Json::str(&user_guid)),
        ("display_name", Json::str(&display_name)),
        ("status", Json::str(effective)),
        ("appear_offline", Json::Bool(st.appear_offline)),
        ("do_not_disturb", Json::Bool(st.do_not_disturb)),
        ("updated_at", Json::str(now_iso())),
    ])
}

const MAX_STATUS_LEN: usize = 512;
const MAX_FRIENDS_LIST: usize = 256;

/// Handles `/presence/v1/*` routes.
pub fn handle_presence(method: &str, clean_path: &str, body: &Json) -> Option<(u16, Json)> {
    match clean_path {
        "/presence/v1/presence" => {
            let mut st = lock_ordered(presence_state(), LockLevel::SdkState, "bethesda.presence");
            if matches!(method, "POST" | "PUT" | "PATCH")
                && let Some(status) = body.get_str("status").filter(|s| !s.trim().is_empty())
            {
                st.status = status
                    .trim()
                    .to_ascii_lowercase()
                    .chars()
                    .take(MAX_STATUS_LEN)
                    .collect();
            }
            Some((200, presence_snapshot_json(&st)))
        }
        "/presence/v1/presence/appear-offline" => {
            let mut st = lock_ordered(presence_state(), LockLevel::SdkState, "bethesda.presence");
            st.appear_offline = body
                .get("appear_offline")
                .as_bool()
                .or_else(|| body.get("enabled").as_bool())
                .unwrap_or(!matches!(method, "DELETE"));
            Some((200, presence_snapshot_json(&st)))
        }
        "/presence/v1/presence/do-not-disturb" => {
            let mut st = lock_ordered(presence_state(), LockLevel::SdkState, "bethesda.presence");
            st.do_not_disturb = body
                .get("do_not_disturb")
                .as_bool()
                .or_else(|| body.get("enabled").as_bool())
                .unwrap_or(!matches!(method, "DELETE"));
            Some((200, presence_snapshot_json(&st)))
        }
        _ => None,
    }
}

/// Handles `/social/v3/friends/*` routes.
pub fn handle_friends(clean_path: &str, body: &Json) -> Option<(u16, Json)> {
    match clean_path {
        "/social/v3/friends" | "/social/v3/friends/refresh" => {
            let friends = current_lan_friends();
            Some((
                200,
                Json::obj(vec![
                    ("count", Json::U64(friends.len() as u64)),
                    ("friends", Json::Arr(friends)),
                ]),
            ))
        }
        "/social/v3/friends/profiles/list" => {
            let mut profiles = Vec::new();
            let requested = {
                let ids = body.get("ids").as_arr();
                if ids.is_empty() {
                    body.get("account_ids").as_arr()
                } else {
                    ids
                }
            };
            if requested.is_empty() {
                profiles = current_lan_friends();
            } else {
                for item in requested.iter().take(MAX_FRIENDS_LIST) {
                    if let Some(id) = item.as_str().filter(|s| !s.trim().is_empty()) {
                        let name = resolve_display_name(id);
                        profiles.push(Json::obj(vec![
                            ("id", Json::str(id)),
                            ("account_id", Json::str(id)),
                            ("username", Json::str(&name)),
                            ("display_name", Json::str(&name)),
                            ("status", Json::str("online")),
                        ]));
                    }
                }
            }
            Some((
                200,
                Json::obj(vec![
                    ("count", Json::U64(profiles.len() as u64)),
                    ("profiles", Json::Arr(profiles)),
                ]),
            ))
        }
        "/social/v3/friends/requests" | "/social/v3/friends/requests/sent" => Some((
            200,
            Json::obj(vec![
                ("count", Json::U64(0)),
                ("requests", Json::Arr(Vec::new())),
            ]),
        )),
        "/social/v3/friends/search" => {
            let query = body
                .get_str("query")
                .or_else(|| body.get_str("name"))
                .unwrap_or("")
                .trim()
                .as_bytes();
            let matches: Vec<Json> = current_lan_friends()
                .into_iter()
                .filter(|f| {
                    query.is_empty()
                        || f.get_str("display_name")
                            .is_some_and(|n| contains_ascii_ci(n, query))
                        || f.get_str("account_id")
                            .is_some_and(|id| contains_ascii_ci(id, query))
                })
                .collect();
            Some((
                200,
                Json::obj(vec![
                    ("count", Json::U64(matches.len() as u64)),
                    ("results", Json::Arr(matches)),
                ]),
            ))
        }
        "/social/v3/friends/unfriend" => {
            Some((200, Json::obj(vec![("removed", Json::Bool(true))])))
        }
        _ => None,
    }
}

/// Zero-allocation ASCII case-insensitive substring check.
fn contains_ascii_ci(hay: &str, needle: &[u8]) -> bool {
    needle.is_empty()
        || hay
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::contains_ascii_ci;

    #[test]
    fn contains_ascii_ci_handles_case_empty_short_and_utf8() {
        assert!(contains_ascii_ci("Alice_01", b""));
        assert!(contains_ascii_ci("Alice_01", b"ALICE"));
        assert!(contains_ascii_ci("café_Bob", b"bOb"));
        assert!(!contains_ascii_ci("", b"a"));
        assert!(!contains_ascii_ci("al", b"alice"));
        assert!(!contains_ascii_ci("café", b"cafe"));
    }
}
