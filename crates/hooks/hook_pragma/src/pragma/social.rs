//! Pragma Engine `FriendRpc.*` social graph, LAN peer discovery as online friends,
//! blocking, and rich presence with WebSocket `FriendRpc.PresenceUpdateV1Notification`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::{
    DEFAULT_GAME_SHARD_ID, discriminator_of, local_identity, peer_from_pragma_id,
    resolve_display_name, response_type_for, rpc_response, social_id_of,
};
use super::hub as ws;

const MAX_FRIENDS: usize = 256;
const MAX_BLOCKED: usize = 256;
const MAX_INVITES: usize = 64;
const MAX_PRESENCE_LEN: usize = 1024;

#[derive(Clone, Debug)]
struct PresenceRec {
    basic_presence: String,
    game_title_id: String,
    rich_presence: String,
}

impl Default for PresenceRec {
    fn default() -> Self {
        Self {
            basic_presence: "ONLINE".to_string(),
            game_title_id: DEFAULT_GAME_SHARD_ID.to_string(),
            rich_presence: "{}".to_string(),
        }
    }
}

impl PresenceRec {
    fn to_json(&self, player_id: &str) -> Json {
        let ext = Json::parse(&self.rich_presence).unwrap_or_else(|| Json::obj(vec![]));
        Json::obj(vec![
            ("playerId", Json::str(player_id)),
            ("basicPresence", Json::str(&self.basic_presence)),
            ("gameTitleId", Json::str(&self.game_title_id)),
            ("ext", ext),
        ])
    }
}

#[derive(Default)]
struct SocialState {
    /// Explicitly added friend social IDs (in addition to live LAN peers).
    friends: BTreeSet<String>,
    /// Pending outgoing friend invites (`target_social_id`).
    sent_invites: BTreeSet<String>,
    /// Pending incoming friend invites (`sender_social_id`).
    received_invites: BTreeSet<String>,
    /// Blocked social IDs.
    blocked: BTreeSet<String>,
    /// Whether incoming friend invites are accepted.
    accept_incoming_invites: bool,
    /// Local player presence.
    local_presence: PresenceRec,
    /// Cached presence per social ID.
    peer_presence: BTreeMap<String, PresenceRec>,
}

fn state() -> &'static Mutex<SocialState> {
    static STATE: OnceLock<Mutex<SocialState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(
            "pragma.social",
            SocialState {
                accept_incoming_invites: true,
                ..Default::default()
            },
        )
    })
}

use crate::util::baas::clamp_trimmed_chars as clamp_str;

fn friend_entry_json(social_id: &str, name: &str, disc: &str, presence: &PresenceRec) -> Json {
    let presence_json = presence.to_json(social_id);
    Json::obj(vec![
        ("socialId", Json::str(social_id)),
        (
            "displayName",
            Json::obj(vec![
                ("displayName", Json::str(name)),
                ("discriminator", Json::str(disc)),
            ]),
        ),
        ("providerAccounts", Json::Arr(Vec::new())),
        ("presences", Json::Arr(vec![presence_json.clone()])),
        ("presence", presence_json),
    ])
}

fn build_friend_list_payload(
    st: &SocialState,
    local_social_id: &str,
    peers: &[(peerparty_core::PeerId, String)],
) -> Json {
    let mut seen = BTreeSet::new();
    let mut friends_json = Vec::new();
    let default_pres = PresenceRec::default();

    for (peer_id, peer_name) in peers {
        let sid = social_id_of(*peer_id);
        if sid == local_social_id || st.blocked.contains(&sid) {
            continue;
        }
        if seen.insert(sid.clone()) {
            let disc = discriminator_of(*peer_id);
            let name = if peer_name.trim().is_empty() {
                std::borrow::Cow::Owned(format!("Player{disc}"))
            } else {
                std::borrow::Cow::Borrowed(peer_name.as_str())
            };
            let pres = st.peer_presence.get(&sid).unwrap_or(&default_pres);
            friends_json.push(friend_entry_json(&sid, &name, &disc, pres));
        }
    }

    for sid in &st.friends {
        if sid == local_social_id || st.blocked.contains(sid) || !seen.insert(sid.clone()) {
            continue;
        }
        let (name, disc) = resolve_display_name(sid, "Player", "0001");
        let pres = st.peer_presence.get(sid).unwrap_or(&default_pres);
        friends_json.push(friend_entry_json(sid, &name, &disc, pres));
    }

    let invite_json = |sid: &String| {
        let (name, disc) = resolve_display_name(sid, "Player", "0001");
        Json::obj(vec![
            ("socialId", Json::str(sid)),
            (
                "displayName",
                Json::obj(vec![
                    ("displayName", Json::str(name)),
                    ("discriminator", Json::str(disc)),
                ]),
            ),
        ])
    };
    let sent_json: Vec<Json> = st.sent_invites.iter().map(invite_json).collect();
    let recv_json: Vec<Json> = st.received_invites.iter().map(invite_json).collect();

    let blocked_json: Vec<Json> = st
        .blocked
        .iter()
        .map(|sid| Json::obj(vec![("socialId", Json::str(sid))]))
        .collect();

    Json::obj(vec![
        (
            "friendList",
            Json::obj(vec![
                ("friends", Json::Arr(friends_json.clone())),
                ("sentInvites", Json::Arr(sent_json.clone())),
                ("receivedInvites", Json::Arr(recv_json.clone())),
                ("blockedList", Json::Arr(blocked_json)),
                ("version", Json::int(1)),
            ]),
        ),
        ("friends", Json::Arr(friends_json)),
        ("sentInvites", Json::Arr(sent_json)),
        ("receivedInvites", Json::Arr(recv_json)),
    ])
}

/// Called by the `Front::Pragma` LAN pump when a LAN peer joins, leaves, or changes presence.
pub fn on_lan_peer_presence(social_id: String, online: bool) {
    let pres = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
        let rec = PresenceRec {
            basic_presence: if online {
                "ONLINE".to_string()
            } else {
                "OFFLINE".to_string()
            },
            ..Default::default()
        };
        if let Some(slot) = st.peer_presence.get_mut(&social_id) {
            slot.clone_from(&rec);
        } else if st.peer_presence.len() < MAX_FRIENDS {
            st.peer_presence.insert(social_id.clone(), rec.clone());
        }
        rec
    };

    let notif = Json::obj(vec![
        ("socialId", Json::str(&social_id)),
        ("playerId", Json::str(&social_id)),
        ("presence", pres.to_json(&social_id)),
    ]);
    ws::broadcast_notification("FriendRpc.PresenceUpdateV1Notification", notif.clone());
    ws::broadcast_notification("PresenceRpc.PresenceUpdateV1Notification", notif);
}

fn build_presences_list(
    st: &SocialState,
    local_social_id: &str,
    peers: &[(peerparty_core::PeerId, String)],
) -> Vec<Json> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let default_pres = PresenceRec::default();

    seen.insert(local_social_id.to_string());
    out.push(st.local_presence.to_json(local_social_id));

    for (peer_id, _) in peers {
        let sid = social_id_of(*peer_id);
        if st.blocked.contains(&sid) || !seen.insert(sid.clone()) {
            continue;
        }
        let pres = st.peer_presence.get(&sid).unwrap_or(&default_pres);
        out.push(pres.to_json(&sid));
    }

    for (sid, pres) in &st.peer_presence {
        if st.blocked.contains(sid) || !seen.insert(sid.clone()) {
            continue;
        }
        out.push(pres.to_json(sid));
    }

    out
}

/// Dispatches `FriendRpc.*` and `PresenceRpc.*`.
pub fn handle_rpc(request_id: u64, rpc_type: &str, payload: &Json) -> (u16, String) {
    let (_, local_social_id, _, _) = local_identity();
    let resp_type = response_type_for(rpc_type);

    match rpc_type {
        "FriendRpc.GetFriendListAndRegisterOnlineV1Request"
        | "FriendRpc.GetFriendListV1Request" => {
            let peers = crate::net::lan_if_started()
                .map(|l| l.peers())
                .unwrap_or_default();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
            if rpc_type == "FriendRpc.GetFriendListAndRegisterOnlineV1Request" {
                st.local_presence.basic_presence = "ONLINE".to_string();
            }
            let body = build_friend_list_payload(&st, &local_social_id, &peers);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "FriendRpc.SendFriendInviteBySocialIdV1Request" => {
            let target = clamp_str(
                payload
                    .get_str("inviteeId")
                    .or_else(|| payload.get_str("socialId"))
                    .unwrap_or(""),
                64,
            );
            if !target.is_empty() && target != local_social_id {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
                if st.sent_invites.len() < MAX_INVITES {
                    st.sent_invites.insert(target.clone());
                }
                if st.friends.len() < MAX_FRIENDS {
                    st.friends.insert(target);
                }
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "FriendRpc.SendFriendInviteByDisplayNameV1Request" => {
            let target_name = payload
                .get("displayName")
                .get_str("displayName")
                .or_else(|| payload.get_str("displayName"))
                .unwrap_or("")
                .trim();
            if !target_name.is_empty()
                && let Some(lan) = crate::net::lan_if_started()
                && let Some((peer_id, _)) = lan
                    .peers()
                    .into_iter()
                    .find(|(_, n)| n.eq_ignore_ascii_case(target_name))
            {
                let sid = social_id_of(peer_id);
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
                if st.friends.len() < MAX_FRIENDS {
                    st.friends.insert(sid);
                }
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "FriendRpc.RespondToFriendInviteV1Request" => {
            let inviter = clamp_str(
                payload
                    .get_str("inviterId")
                    .or_else(|| payload.get_str("socialId"))
                    .unwrap_or(""),
                64,
            );
            let accept = payload.get_bool("accept").unwrap_or(true);
            if !inviter.is_empty() {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
                st.received_invites.remove(&inviter);
                if accept && st.friends.len() < MAX_FRIENDS {
                    st.friends.insert(inviter);
                }
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "FriendRpc.RemoveFriendV1Request" => {
            let target = payload
                .get_str("friendId")
                .or_else(|| payload.get_str("socialId"))
                .unwrap_or("")
                .trim();
            if !target.is_empty() {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
                st.friends.remove(target);
                st.sent_invites.remove(target);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "FriendRpc.BlockV1Request" => {
            let target = clamp_str(
                payload
                    .get_str("socialId")
                    .or_else(|| payload.get_str("idToBlock"))
                    .unwrap_or(""),
                64,
            );
            if !target.is_empty() && target != local_social_id {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
                st.friends.remove(&target);
                st.sent_invites.remove(&target);
                st.received_invites.remove(&target);
                if st.blocked.len() < MAX_BLOCKED {
                    st.blocked.insert(target);
                }
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "FriendRpc.UnblockV1Request" => {
            let target = payload
                .get_str("socialId")
                .or_else(|| payload.get_str("idToUnblock"))
                .unwrap_or("")
                .trim();
            if !target.is_empty() {
                lock_ordered(state(), LockLevel::SdkState, "pragma.social")
                    .blocked
                    .remove(target);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "FriendRpc.SetAcceptIncomingFriendInvitesV1Request" => {
            let accept = payload
                .get_bool("acceptIncomingFriendInvites")
                .unwrap_or(true);
            lock_ordered(state(), LockLevel::SdkState, "pragma.social").accept_incoming_invites =
                accept;
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "FriendRpc.SetPresenceV1Request"
        | "FriendRpc.SetRichPresenceV1Request"
        | "PresenceRpc.SetPresenceV1Request"
        | "PresenceRpc.SetRichPresenceV1Request"
        | "PresenceRpc.SetPresenceForPlayerV1Request" => {
            let basic = payload
                .get_str("basicPresence")
                .or_else(|| payload.get("presence").get_str("basicPresence"));
            let ext_val = payload.get("ext");
            let rich = if !ext_val.is_null() {
                Some(clamp_str(&ext_val.to_string(), MAX_PRESENCE_LEN))
            } else {
                payload
                    .get_str("richPresence")
                    .map(|s| clamp_str(s, MAX_PRESENCE_LEN))
            };

            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
                if let Some(b) = basic {
                    let clean = clamp_str(b, 32);
                    if !clean.is_empty() {
                        st.local_presence.basic_presence = clean;
                    }
                }
                if let Some(r) = rich {
                    st.local_presence.rich_presence = r;
                }
                st.local_presence.clone()
            };

            let pres_json = updated.to_json(&local_social_id);
            crate::net::set_presence(
                "pragma",
                vec![
                    ("pragma.status".to_string(), updated.basic_presence),
                    ("pragma.rich".to_string(), updated.rich_presence),
                ],
            );

            let notif = Json::obj(vec![
                ("socialId", Json::str(&local_social_id)),
                ("playerId", Json::str(&local_social_id)),
                ("presence", pres_json.clone()),
            ]);
            ws::broadcast_notification("FriendRpc.PresenceUpdateV1Notification", notif.clone());
            ws::broadcast_notification("PresenceRpc.PresenceUpdateV1Notification", notif);

            let body = Json::obj(vec![("presence", pres_json)]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "FriendRpc.GetPresenceForPlayerV1Request"
        | "PresenceRpc.GetPresenceV1Request"
        | "PresenceRpc.GetPresenceForPlayerV1Request" => {
            let target = payload
                .get_str("playerId")
                .or_else(|| payload.get_str("socialId"))
                .unwrap_or(&local_social_id);
            let pres = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
                if target == local_social_id {
                    st.local_presence.clone()
                } else if let Some(p) = st.peer_presence.get(target) {
                    p.clone()
                } else if peer_from_pragma_id(target).is_some() {
                    PresenceRec::default()
                } else {
                    PresenceRec {
                        basic_presence: "OFFLINE".to_string(),
                        ..Default::default()
                    }
                }
            };
            let body = Json::obj(vec![("presence", pres.to_json(target))]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PresenceRpc.GetPresencesV1Request"
        | "PresenceRpc.SyncPresenceV1Request"
        | "PresenceRpc.GetPresenceCacheV1Request" => {
            let peers = crate::net::lan_if_started()
                .map(|l| l.peers())
                .unwrap_or_default();
            let st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
            let presences = build_presences_list(&st, &local_social_id, &peers);
            let body = Json::obj(vec![("presences", Json::Arr(presences))]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PresenceRpc.RemovePresenceV1Request" | "PresenceRpc.SetPresenceOfflineV1Request" => {
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
                st.local_presence.basic_presence = "OFFLINE".to_string();
                st.local_presence.clone()
            };
            let pres_json = updated.to_json(&local_social_id);
            crate::net::set_presence(
                "pragma",
                vec![
                    ("pragma.status".to_string(), updated.basic_presence),
                    ("pragma.rich".to_string(), updated.rich_presence),
                ],
            );
            let notif = Json::obj(vec![
                ("socialId", Json::str(&local_social_id)),
                ("playerId", Json::str(&local_social_id)),
                ("presence", pres_json),
            ]);
            ws::broadcast_notification("FriendRpc.PresenceUpdateV1Notification", notif.clone());
            ws::broadcast_notification("PresenceRpc.PresenceRemovedV1Notification", notif);
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        _ => (200, rpc_response(request_id, &resp_type, Json::obj(vec![]))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friend_add_block_unblock_and_presence_roundtrip() {
        let target = "11111111-2222-3333-4444-555555555555";
        let (c1, _) = handle_rpc(
            1,
            "FriendRpc.SendFriendInviteBySocialIdV1Request",
            &Json::obj(vec![("inviteeId", Json::str(target))]),
        );
        assert_eq!(c1, 200);

        let (c2, b2) = handle_rpc(2, "FriendRpc.GetFriendListV1Request", &Json::obj(vec![]));
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("json");
        assert!(
            j2.get("response")
                .get("payload")
                .get("friends")
                .as_arr()
                .iter()
                .any(|f| f.get_str("socialId") == Some(target))
        );

        let (c3, _) = handle_rpc(
            3,
            "FriendRpc.BlockV1Request",
            &Json::obj(vec![("socialId", Json::str(target))]),
        );
        assert_eq!(c3, 200);
        let (_, b4) = handle_rpc(4, "FriendRpc.GetFriendListV1Request", &Json::obj(vec![]));
        let j4 = Json::parse(&b4).expect("json");
        assert!(
            !j4.get("response")
                .get("payload")
                .get("friends")
                .as_arr()
                .iter()
                .any(|f| f.get_str("socialId") == Some(target))
        );

        let (c5, b5) = handle_rpc(
            5,
            "FriendRpc.SetPresenceV1Request",
            &Json::obj(vec![
                ("basicPresence", Json::str("AWAY")),
                ("ext", Json::obj(vec![("map", Json::str("arena"))])),
            ]),
        );
        assert_eq!(c5, 200);
        let j5 = Json::parse(&b5).expect("json");
        assert_eq!(
            j5.get("response")
                .get("payload")
                .get("presence")
                .get_str("basicPresence"),
            Some("AWAY")
        );

        let (c6, b6) = handle_rpc(
            6,
            "PresenceRpc.SetPresenceV1Request",
            &Json::obj(vec![("basicPresence", Json::str("ONLINE"))]),
        );
        assert_eq!(c6, 200);
        let j6 = Json::parse(&b6).expect("json");
        assert_eq!(
            j6.get("response")
                .get("payload")
                .get("presence")
                .get_str("basicPresence"),
            Some("ONLINE")
        );

        let (c7, b7) = handle_rpc(7, "PresenceRpc.GetPresencesV1Request", &Json::obj(vec![]));
        assert_eq!(c7, 200);
        let j7 = Json::parse(&b7).expect("json");
        assert!(
            !j7.get("response")
                .get("payload")
                .get("presences")
                .as_arr()
                .is_empty()
        );

        let (c8, _) = handle_rpc(8, "PresenceRpc.RemovePresenceV1Request", &Json::obj(vec![]));
        assert_eq!(c8, 200);
        let (c9, b9) = handle_rpc(9, "PresenceRpc.GetPresenceV1Request", &Json::obj(vec![]));
        assert_eq!(c9, 200);
        let j9 = Json::parse(&b9).expect("json");
        assert_eq!(
            j9.get("response")
                .get("payload")
                .get("presence")
                .get_str("basicPresence"),
            Some("OFFLINE")
        );
    }

    #[test]
    fn on_lan_peer_presence_updates_existing_and_caps_new_entries() {
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
            st.peer_presence.clear();
        }
        for i in 0..MAX_FRIENDS {
            on_lan_peer_presence(format!("cap-peer-{i}"), true);
        }
        {
            let st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
            assert_eq!(st.peer_presence.len(), MAX_FRIENDS);
        }
        // Existing key updates in place even when at cap.
        on_lan_peer_presence("cap-peer-0".to_string(), false);
        // New key is dropped when at cap.
        on_lan_peer_presence("cap-peer-overflow".to_string(), true);
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.social");
            assert_eq!(st.peer_presence.len(), MAX_FRIENDS);
            assert_eq!(
                st.peer_presence
                    .get("cap-peer-0")
                    .map(|p| p.basic_presence.as_str()),
                Some("OFFLINE")
            );
            assert!(!st.peer_presence.contains_key("cap-peer-overflow"));
            st.peer_presence.clear();
        }
    }
}
