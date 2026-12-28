//! Friends, presence, chat channels, and groups over PeerParty LAN for brainCloud.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::{
    REASON_BAD_REQUEST, REASON_NOT_FOUND, err_response, local_player_name, local_profile_id,
    now_ms, ok_response, profile_id_of, truncate_utf8,
};
use super::{CHAT_SOCK, ws};

const MAX_FRIENDS: usize = 256;
const MAX_CHANNELS: usize = 32;
const MAX_MESSAGES_PER_CHANNEL: usize = 100;
const MAX_GROUPS: usize = 32;
const MAX_MEMBERS_PER_GROUP: usize = 64;
const MAX_GROUP_DATA_BYTES: usize = 32 * 1024;
const MAX_CHAT_BYTES: usize = 16 * 1024;

#[derive(Clone)]
struct ChatMessage {
    msg_id: String,
    channel_id: String,
    from_id: String,
    from_name: String,
    content: Json,
    date: i64,
    ver: i64,
}

#[derive(Clone)]
struct GroupRecord {
    group_id: String,
    name: String,
    group_type: String,
    owner_id: String,
    is_open: bool,
    data: Json,
    members: HashSet<String>,
    created_at: i64,
}

struct SocialState {
    friends: HashSet<String>,
    visible: bool,
    activity: Json,
    subscribed_channels: HashSet<String>,
    channel_messages: HashMap<String, VecDeque<ChatMessage>>,
    groups: HashMap<String, GroupRecord>,
}

impl Default for SocialState {
    fn default() -> Self {
        Self {
            friends: HashSet::new(),
            visible: true,
            activity: Json::obj(vec![]),
            subscribed_channels: HashSet::new(),
            channel_messages: HashMap::new(),
            groups: HashMap::new(),
        }
    }
}

fn state() -> &'static Mutex<SocialState> {
    static STATE: OnceLock<Mutex<SocialState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("braincloud.social", SocialState::default()))
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn format_peer_display_name(id: peerparty_core::PeerId, peer_name: String) -> String {
    if peer_name.trim().is_empty() {
        let suffix = u16::from_be_bytes([id.0[14], id.0[15]]);
        format!("Player-{suffix:04x}")
    } else {
        peer_name
    }
}

/// Parses a lowercase `bc-profile-<16 hex>` ID back to the first 8 bytes of a `PeerId`.
///
/// `profile_id_of` only encodes `&peer_id.0[..8]` in lowercase hex, so the full 16-byte
/// `PeerId` is not recoverable from `pid` alone.
fn parse_profile_id_prefix(pid: &str) -> Option<[u8; 8]> {
    let hex = pid.strip_prefix("bc-profile-")?;
    if hex.len() != 16 || hex.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let bytes = crate::util::encoding::unhex(hex)?;
    bytes.try_into().ok()
}

fn find_lan_peer_by_profile_id(pid: &str) -> Option<String> {
    let prefix = parse_profile_id_prefix(pid)?;
    let lan = crate::net::lan_if_started()?;
    lan.find_peer_with_name(|id| id.0[..8] == prefix)
        .map(|(id, peer_name)| format_peer_display_name(id, peer_name))
}

fn lan_peers() -> Vec<(String, String)> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Vec::new();
    };
    let self_id = lan.me();
    lan.peers()
        .into_iter()
        .filter(|(id, _)| *id != self_id)
        .map(|(id, peer_name)| (profile_id_of(id), format_peer_display_name(id, peer_name)))
        .collect()
}

fn friend_json(profile_id: &str, name: &str, online: bool) -> Json {
    Json::obj(vec![
        ("playerId", Json::str(profile_id)),
        ("profileId", Json::str(profile_id)),
        ("name", Json::str(name)),
        ("playerName", Json::str(name)),
        ("online", Json::Bool(online)),
        ("pictureUrl", Json::Null),
        ("summaryFriendData", Json::obj(vec![])),
    ])
}

fn chat_msg_json(m: &ChatMessage) -> Json {
    Json::obj(vec![
        ("msgId", Json::str(&m.msg_id)),
        ("chId", Json::str(&m.channel_id)),
        ("date", Json::int(m.date)),
        ("ver", Json::int(m.ver)),
        (
            "from",
            Json::obj(vec![
                ("id", Json::str(&m.from_id)),
                ("name", Json::str(&m.from_name)),
                ("pic", Json::Null),
            ]),
        ),
        ("content", m.content.clone()),
    ])
}

fn group_json(g: &GroupRecord) -> Json {
    let members: Vec<(String, Json)> = g
        .members
        .iter()
        .map(|pid| {
            let role = if pid == &g.owner_id {
                "OWNER"
            } else {
                "MEMBER"
            };
            (
                pid.clone(),
                Json::obj(vec![
                    ("role", Json::str(role)),
                    ("attributes", Json::obj(vec![])),
                ]),
            )
        })
        .collect();
    Json::obj(vec![
        ("groupId", Json::str(&g.group_id)),
        ("name", Json::str(&g.name)),
        ("groupType", Json::str(&g.group_type)),
        ("ownerId", Json::str(&g.owner_id)),
        ("isOpenGroup", Json::Bool(g.is_open)),
        ("memberCount", Json::int(g.members.len() as i64)),
        ("members", Json::Obj(members)),
        ("data", g.data.clone()),
        ("createdAt", Json::int(g.created_at)),
        ("version", Json::int(1)),
    ])
}

/// Pushes a brainCloud RTT `presence` `UPDATE` notification when a LAN peer joins/leaves.
pub fn on_lan_peer_presence(profile_id: String, online: bool) {
    ws::broadcast_rtt(
        "presence",
        "UPDATE",
        Json::obj(vec![
            ("from", Json::obj(vec![("id", Json::str(&profile_id))])),
            ("online", Json::Bool(online)),
            ("summaryFriendData", Json::obj(vec![])),
        ]),
    );
}

/// Handles an incoming LAN chat packet (`CHAT_SOCK`) from another PeerParty peer.
pub fn on_lan_chat_packet(peer: peerparty_core::PeerId, bytes: &[u8]) {
    if bytes.len() > MAX_CHAT_BYTES {
        return;
    }
    if let Some(lan) = crate::net::lan_if_started()
        && !lan.peers().iter().any(|(p, _)| *p == peer)
    {
        return;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    let Some(j) = Json::parse(text) else {
        return;
    };
    let Some(channel_id) = j.get_str("chId") else {
        return;
    };
    let verified_from_id = profile_id_of(peer);
    let msg = ChatMessage {
        msg_id: j
            .get_str("msgId")
            .map(String::from)
            .unwrap_or_else(|| format!("bc-msg-{}", next_id())),
        channel_id: truncate_utf8(channel_id, 128).to_string(),
        from_id: verified_from_id,
        from_name: truncate_utf8(j.get("from").get_str("name").unwrap_or("Peer"), 128).to_string(),
        content: j.get("content").clone(),
        date: j.get("date").as_i64().unwrap_or_else(now_ms),
        ver: j.get("ver").as_i64().unwrap_or(1),
    };
    let out = chat_msg_json(&msg);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.social");
        if st.channel_messages.len() < MAX_CHANNELS
            || st.channel_messages.contains_key(&msg.channel_id)
        {
            let q = st
                .channel_messages
                .entry(msg.channel_id.clone())
                .or_default();
            if q.len() >= MAX_MESSAGES_PER_CHANNEL {
                q.pop_front();
            }
            q.push_back(msg);
        }
    }
    ws::broadcast_rtt("chat", "INCOMING", out);
}

/// Dispatches `friend`, `presence`, `chat`, and `group` brainCloud services.
pub fn handle_message(service: &str, operation: &str, data: &Json) -> Json {
    let op = operation.trim().to_ascii_uppercase();
    match service.trim() {
        "friend" => handle_friend(&op, data),
        "presence" => handle_presence(&op, data),
        "chat" => handle_chat(&op, data),
        "group" => handle_group(&op, data),
        _ => err_response(404, REASON_NOT_FOUND, "unsupported social service"),
    }
}

fn handle_friend(op: &str, data: &Json) -> Json {
    match op {
        "LIST_FRIENDS" => {
            let peers = lan_peers();
            let extra_ids: Vec<String> =
                lock_ordered(state(), LockLevel::SdkState, "braincloud.social")
                    .friends
                    .iter()
                    .cloned()
                    .collect();
            let mut list = Vec::new();
            let mut seen = HashSet::new();
            for (pid, name) in peers {
                seen.insert(pid.clone());
                list.push(friend_json(&pid, &name, true));
            }
            for pid in extra_ids {
                if seen.insert(pid.clone()) {
                    list.push(friend_json(&pid, &pid, false));
                }
            }
            ok_response(Json::obj(vec![
                ("friends", Json::Arr(list)),
                ("server_time", Json::int(now_ms())),
            ]))
        }
        "GET_MY_SOCIAL_INFO" => ok_response(Json::obj(vec![(
            "socialInfo",
            friend_json(&local_profile_id(), &local_player_name(), true),
        )])),
        "FIND_USERS_BY_EXACT_NAME" | "FIND_USERS_BY_SUBSTR_NAME" => {
            let needle = data
                .get_str("searchText")
                .unwrap_or("")
                .to_ascii_lowercase();
            let exact = op == "FIND_USERS_BY_EXACT_NAME";
            let mut matches = Vec::new();
            for (pid, name) in lan_peers() {
                let lower = name.to_ascii_lowercase();
                let hit = if exact {
                    lower == needle
                } else {
                    needle.is_empty() || lower.contains(&needle)
                };
                if hit {
                    matches.push(friend_json(&pid, &name, true));
                }
            }
            ok_response(Json::obj(vec![
                ("matches", Json::Arr(matches.clone())),
                ("matchesFound", Json::int(matches.len() as i64)),
            ]))
        }
        "FIND_USER_BY_UNIVERSAL_ID" | "GET_PROFILE_INFO_FOR_CREDENTIAL" => {
            let pid = data
                .get_str("searchText")
                .or_else(|| data.get_str("externalId"))
                .unwrap_or("");
            if let Some(name) = find_lan_peer_by_profile_id(pid) {
                ok_response(friend_json(pid, &name, true))
            } else {
                ok_response(Json::obj(vec![]))
            }
        }
        "ADD_FRIENDS" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.social");
            for item in data.get("profileIds").as_arr() {
                if st.friends.len() >= MAX_FRIENDS {
                    break;
                }
                if let Some(pid) = item.as_str()
                    && !pid.is_empty()
                {
                    st.friends.insert(truncate_utf8(pid, 128).to_string());
                }
            }
            ok_response(Json::obj(vec![]))
        }
        "REMOVE_FRIENDS" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.social");
            for item in data.get("profileIds").as_arr() {
                if let Some(pid) = item.as_str() {
                    st.friends.remove(pid);
                }
            }
            ok_response(Json::obj(vec![]))
        }
        "GET_USERS_ONLINE_STATUS" => {
            let online_set: HashSet<String> = lan_peers().into_iter().map(|(id, _)| id).collect();
            let mut statuses = Vec::new();
            for item in data.get("profileIds").as_arr() {
                if let Some(pid) = item.as_str() {
                    let is_online = pid == local_profile_id() || online_set.contains(pid);
                    statuses.push(Json::obj(vec![
                        ("profileId", Json::str(pid)),
                        ("online", Json::Bool(is_online)),
                    ]));
                }
            }
            ok_response(Json::obj(vec![("onlineStatus", Json::Arr(statuses))]))
        }
        "GET_SUMMARY_DATA_FOR_PROFILE_ID" => ok_response(Json::obj(vec![
            ("playerName", Json::str(local_player_name())),
            ("summaryFriendData", Json::obj(vec![])),
        ])),
        _ => err_response(404, REASON_NOT_FOUND, "unsupported friend operation"),
    }
}

fn handle_presence(op: &str, data: &Json) -> Json {
    match op {
        "FORCE_PUSH"
        | "REGISTER_LISTENERS_FOR_FRIENDS"
        | "REGISTER_LISTENERS_FOR_PROFILES"
        | "REGISTER_LISTENERS_FOR_GROUP"
        | "STOP_LISTENING" => ok_response(Json::obj(vec![])),
        "SET_VISIBILITY" => {
            if let Some(v) = data.get("visible").as_bool() {
                lock_ordered(state(), LockLevel::SdkState, "braincloud.social").visible = v;
            }
            ok_response(Json::obj(vec![]))
        }
        "UPDATE_ACTIVITY" => {
            const MAX_ACTIVITY_BYTES: usize = 4 * 1024;
            let act = data.get("activity");
            if act.to_string().len() > MAX_ACTIVITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "activity payload too large");
            }
            lock_ordered(state(), LockLevel::SdkState, "braincloud.social").activity = act.clone();
            ok_response(Json::obj(vec![]))
        }
        "GET_PRESENCE_OF_FRIENDS" | "GET_PRESENCE_OF_USERS" | "GET_PRESENCE_OF_GROUP" => {
            let list: Vec<Json> = lan_peers()
                .into_iter()
                .map(|(pid, name)| {
                    Json::obj(vec![
                        (
                            "user",
                            Json::obj(vec![("id", Json::str(&pid)), ("name", Json::str(&name))]),
                        ),
                        ("online", Json::Bool(true)),
                        ("activity", Json::obj(vec![])),
                    ])
                })
                .collect();
            ok_response(Json::obj(vec![("presence", Json::Arr(list))]))
        }
        _ => err_response(404, REASON_NOT_FOUND, "unsupported presence operation"),
    }
}

fn handle_chat(op: &str, data: &Json) -> Json {
    match op {
        "GET_CHANNEL_ID" => {
            let ch_type = data.get_str("channelType").unwrap_or("gl");
            let ch_sub = data.get_str("channelSubId").unwrap_or("general");
            let ch_id = format!("0:{ch_type}:{ch_sub}");
            ok_response(Json::obj(vec![("channelId", Json::str(&ch_id))]))
        }
        "CHANNEL_CONNECT" => {
            let ch_id =
                truncate_utf8(data.get_str("channelId").unwrap_or("0:gl:general"), 128).to_string();
            let max_return = data
                .get("maxReturn")
                .as_i64()
                .unwrap_or(20)
                .clamp(0, MAX_MESSAGES_PER_CHANNEL as i64) as usize;
            let messages: Vec<Json> = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.social");
                if st.subscribed_channels.len() < MAX_CHANNELS {
                    st.subscribed_channels.insert(ch_id.clone());
                }
                st.channel_messages
                    .get(&ch_id)
                    .map(|q| {
                        q.iter()
                            .rev()
                            .take(max_return)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .map(chat_msg_json)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            ok_response(Json::obj(vec![
                ("id", Json::str(&ch_id)),
                ("code", Json::str(&ch_id)),
                ("name", Json::str(&ch_id)),
                ("type", Json::str("gl")),
                ("messages", Json::Arr(messages)),
            ]))
        }
        "CHANNEL_DISCONNECT" => {
            if let Some(ch_id) = data.get_str("channelId") {
                lock_ordered(state(), LockLevel::SdkState, "braincloud.social")
                    .subscribed_channels
                    .remove(ch_id);
            }
            ok_response(Json::obj(vec![]))
        }
        "GET_CHANNEL_INFO" => {
            let ch_id = data.get_str("channelId").unwrap_or("0:gl:general");
            ok_response(Json::obj(vec![
                ("id", Json::str(ch_id)),
                ("code", Json::str(ch_id)),
                ("name", Json::str(ch_id)),
                ("type", Json::str("gl")),
            ]))
        }
        "GET_SUBSCRIBED_CHANNELS" => {
            let channels: Vec<Json> =
                lock_ordered(state(), LockLevel::SdkState, "braincloud.social")
                    .subscribed_channels
                    .iter()
                    .map(|c| {
                        Json::obj(vec![
                            ("id", Json::str(c)),
                            ("code", Json::str(c)),
                            ("name", Json::str(c)),
                            ("type", Json::str("gl")),
                        ])
                    })
                    .collect();
            ok_response(Json::obj(vec![("channels", Json::Arr(channels))]))
        }
        "GET_RECENT_CHAT_MESSAGES" => {
            let ch_id = data.get_str("channelId").unwrap_or("0:gl:general");
            let max_return = data
                .get("maxReturn")
                .as_i64()
                .unwrap_or(20)
                .clamp(0, MAX_MESSAGES_PER_CHANNEL as i64) as usize;
            let messages: Vec<Json> =
                lock_ordered(state(), LockLevel::SdkState, "braincloud.social")
                    .channel_messages
                    .get(ch_id)
                    .map(|q| {
                        q.iter()
                            .rev()
                            .take(max_return)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .map(chat_msg_json)
                            .collect()
                    })
                    .unwrap_or_default();
            ok_response(Json::obj(vec![("messages", Json::Arr(messages))]))
        }
        "POST_CHAT_MESSAGE" | "POST_CHAT_MESSAGE_SIMPLE" => {
            let ch_id =
                truncate_utf8(data.get_str("channelId").unwrap_or("0:gl:general"), 128).to_string();
            let content = match data.get("content") {
                Json::Null => Json::obj(vec![(
                    "text",
                    Json::str(truncate_utf8(data.get_str("text").unwrap_or(""), 2048)),
                )]),
                other => other.clone(),
            };
            let msg = ChatMessage {
                msg_id: format!("bc-msg-{}", next_id()),
                channel_id: ch_id.clone(),
                from_id: local_profile_id(),
                from_name: local_player_name(),
                content,
                date: now_ms(),
                ver: 1,
            };
            let msg_json = chat_msg_json(&msg);
            let raw = msg_json.to_string();
            if raw.len() > MAX_CHAT_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "chat message too large");
            }
            let msg_id = msg.msg_id.clone();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.social");
                if st.channel_messages.len() < MAX_CHANNELS
                    || st.channel_messages.contains_key(&ch_id)
                {
                    let q = st.channel_messages.entry(ch_id).or_default();
                    if q.len() >= MAX_MESSAGES_PER_CHANNEL {
                        q.pop_front();
                    }
                    q.push_back(msg);
                }
            }
            ws::broadcast_rtt("chat", "INCOMING", msg_json.clone());
            // Relay chat message to LAN peers outside lock.
            if let Some(lan) = crate::net::lan_if_started() {
                let self_id = lan.me();
                for peer_id in lan.peer_ids() {
                    if peer_id != self_id {
                        let _ = lan.send(
                            peer_id,
                            CHAT_SOCK,
                            0,
                            raw.as_bytes(),
                            peerparty_core::SendOpts::RELIABLE,
                        );
                    }
                }
            }
            ok_response(Json::obj(vec![("msgId", Json::str(&msg_id))]))
        }
        "DELETE_CHAT_MESSAGE" | "UPDATE_CHAT_MESSAGE" => ok_response(Json::obj(vec![])),
        _ => err_response(404, REASON_NOT_FOUND, "unsupported chat operation"),
    }
}

fn handle_group(op: &str, data: &Json) -> Json {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.social");
    let self_pid = local_profile_id();

    match op {
        "CREATE_GROUP" => {
            if st.groups.len() >= MAX_GROUPS {
                return err_response(400, REASON_BAD_REQUEST, "group limit reached");
            }
            let gdata = data.get("data").clone();
            if gdata.to_string().len() > MAX_GROUP_DATA_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "group data too large");
            }
            let gid = format!("bc-grp-{}", next_id());
            let mut members = HashSet::new();
            members.insert(self_pid.clone());
            let grp = GroupRecord {
                group_id: gid.clone(),
                name: truncate_utf8(data.get_str("name").unwrap_or("LAN Group"), 128).to_string(),
                group_type: truncate_utf8(data.get_str("groupType").unwrap_or("default"), 64)
                    .to_string(),
                owner_id: self_pid,
                is_open: data.get("isOpenGroup").as_bool().unwrap_or(true),
                data: gdata,
                members,
                created_at: now_ms(),
            };
            let out = group_json(&grp);
            st.groups.insert(gid, grp);
            ok_response(out)
        }
        "READ_GROUP" | "READ_GROUP_DATA" => {
            let gid = data.get_str("groupId").unwrap_or("");
            if let Some(grp) = st.groups.get(gid) {
                ok_response(group_json(grp))
            } else {
                err_response(404, REASON_NOT_FOUND, "group not found")
            }
        }
        "GET_MY_GROUPS" => {
            let list: Vec<Json> = st
                .groups
                .values()
                .filter(|g| g.members.contains(&self_pid))
                .map(group_json)
                .collect();
            ok_response(Json::obj(vec![("groups", Json::Arr(list))]))
        }
        "LIST_GROUPS_PAGE" | "LIST_GROUPS_PAGE_BY_OFFSET" => {
            let items: Vec<Json> = st.groups.values().map(group_json).collect();
            let count = items.len() as i64;
            ok_response(Json::obj(vec![
                ("context", Json::str("local")),
                (
                    "results",
                    Json::obj(vec![
                        ("count", Json::int(count)),
                        ("page", Json::int(1)),
                        ("items", Json::Arr(items)),
                        ("moreAfter", Json::Bool(false)),
                        ("moreBefore", Json::Bool(false)),
                    ]),
                ),
            ]))
        }
        "JOIN_GROUP" => {
            let gid = data.get_str("groupId").unwrap_or("");
            if let Some(grp) = st.groups.get_mut(gid) {
                if !grp.is_open && !grp.members.contains(&self_pid) {
                    return err_response(403, REASON_BAD_REQUEST, "group is closed");
                }
                if grp.members.len() >= MAX_MEMBERS_PER_GROUP && !grp.members.contains(&self_pid) {
                    return err_response(400, REASON_BAD_REQUEST, "group member limit reached");
                }
                grp.members.insert(self_pid);
                ok_response(group_json(grp))
            } else {
                err_response(404, REASON_NOT_FOUND, "group not found")
            }
        }
        "LEAVE_GROUP" => {
            let gid = data.get_str("groupId").unwrap_or("");
            if let Some(grp) = st.groups.get_mut(gid) {
                grp.members.remove(&self_pid);
            }
            ok_response(Json::obj(vec![]))
        }
        "DELETE_GROUP" => {
            let gid = data.get_str("groupId").unwrap_or("");
            match st.groups.get(gid) {
                Some(grp) if grp.owner_id != self_pid => {
                    err_response(403, REASON_BAD_REQUEST, "only group owner may delete group")
                }
                Some(_) => {
                    st.groups.remove(gid);
                    ok_response(Json::obj(vec![]))
                }
                None => err_response(404, REASON_NOT_FOUND, "group not found"),
            }
        }
        "UPDATE_GROUP_NAME" => {
            let gid = data.get_str("groupId").unwrap_or("");
            if let Some(grp) = st.groups.get_mut(gid) {
                if grp.owner_id != self_pid {
                    return err_response(
                        403,
                        REASON_BAD_REQUEST,
                        "only group owner may modify group",
                    );
                }
                if let Some(name) = data.get_str("name") {
                    grp.name = truncate_utf8(name, 128).to_string();
                }
                ok_response(group_json(grp))
            } else {
                err_response(404, REASON_NOT_FOUND, "group not found")
            }
        }
        "UPDATE_GROUP_DATA" => {
            let gid = data.get_str("groupId").unwrap_or("");
            let gdata = data.get("data").clone();
            if gdata.to_string().len() > MAX_GROUP_DATA_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "group data too large");
            }
            if let Some(grp) = st.groups.get_mut(gid) {
                if grp.owner_id != self_pid {
                    return err_response(
                        403,
                        REASON_BAD_REQUEST,
                        "only group owner may modify group",
                    );
                }
                grp.data = gdata;
                ok_response(group_json(grp))
            } else {
                err_response(404, REASON_NOT_FOUND, "group not found")
            }
        }
        "SET_GROUP_OPEN" => {
            let gid = data.get_str("groupId").unwrap_or("");
            if let Some(grp) = st.groups.get_mut(gid) {
                if grp.owner_id != self_pid {
                    return err_response(
                        403,
                        REASON_BAD_REQUEST,
                        "only group owner may modify group",
                    );
                }
                if let Some(open) = data.get("isOpenGroup").as_bool() {
                    grp.is_open = open;
                }
                ok_response(group_json(grp))
            } else {
                err_response(404, REASON_NOT_FOUND, "group not found")
            }
        }
        "READ_GROUP_ENTITIES_PAGE" => ok_response(Json::obj(vec![(
            "results",
            Json::obj(vec![
                ("count", Json::int(0)),
                ("page", Json::int(1)),
                ("items", Json::Arr(Vec::new())),
                ("moreAfter", Json::Bool(false)),
                ("moreBefore", Json::Bool(false)),
            ]),
        )])),
        _ => err_response(404, REASON_NOT_FOUND, "unsupported group operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_channel_and_group_roundtrip() {
        let ch = handle_message(
            "chat",
            "GET_CHANNEL_ID",
            &Json::obj(vec![
                ("channelType", Json::str("gl")),
                ("channelSubId", Json::str("lobby1")),
            ]),
        );
        assert_eq!(ch.get("data").get_str("channelId"), Some("0:gl:lobby1"));

        let post = handle_message(
            "chat",
            "POST_CHAT_MESSAGE",
            &Json::obj(vec![
                ("channelId", Json::str("0:gl:lobby1")),
                ("content", Json::obj(vec![("text", Json::str("hello lan"))])),
            ]),
        );
        assert_eq!(post.get("status").as_i64(), Some(200));

        let recent = handle_message(
            "chat",
            "GET_RECENT_CHAT_MESSAGES",
            &Json::obj(vec![("channelId", Json::str("0:gl:lobby1"))]),
        );
        assert_eq!(recent.get("data").get("messages").as_arr().len(), 1);

        let grp = handle_message(
            "group",
            "CREATE_GROUP",
            &Json::obj(vec![("name", Json::str("Squad"))]),
        );
        assert_eq!(grp.get("status").as_i64(), Some(200));
        assert_eq!(grp.get("data").get_str("name"), Some("Squad"));

        let huge_chat = handle_message(
            "chat",
            "POST_CHAT_MESSAGE",
            &Json::obj(vec![
                ("channelId", Json::str("0:gl:lobby1")),
                (
                    "content",
                    Json::obj(vec![("text", Json::str("x".repeat(MAX_CHAT_BYTES - 10)))]),
                ),
            ]),
        );
        assert_eq!(huge_chat.get("status").as_i64(), Some(400));

        let huge_grp = handle_message(
            "group",
            "CREATE_GROUP",
            &Json::obj(vec![
                ("name", Json::str("Big")),
                (
                    "data",
                    Json::obj(vec![("blob", Json::str("y".repeat(MAX_GROUP_DATA_BYTES)))]),
                ),
            ]),
        );
        assert_eq!(huge_grp.get("status").as_i64(), Some(400));
    }

    #[test]
    fn friends_channels_and_group_errors_roundtrip() {
        let add_f = handle_message(
            "friend",
            "ADD_FRIENDS",
            &Json::obj(vec![(
                "profileIds",
                Json::Arr(vec![Json::str("peer-friend-1")]),
            )]),
        );
        assert_eq!(add_f.get("status").as_i64(), Some(200));

        let rm_f = handle_message(
            "friend",
            "REMOVE_FRIENDS",
            &Json::obj(vec![(
                "profileIds",
                Json::Arr(vec![Json::str("peer-friend-1")]),
            )]),
        );
        assert_eq!(rm_f.get("status").as_i64(), Some(200));

        let online = handle_message(
            "friend",
            "GET_USERS_ONLINE_STATUS",
            &Json::obj(vec![(
                "profileIds",
                Json::Arr(vec![Json::str("peer-friend-1")]),
            )]),
        );
        assert_eq!(online.get("status").as_i64(), Some(200));

        let conn = handle_message(
            "chat",
            "CHANNEL_CONNECT",
            &Json::obj(vec![("channelId", Json::str("0:gl:room42"))]),
        );
        assert_eq!(conn.get("status").as_i64(), Some(200));

        let subs = handle_message("chat", "GET_SUBSCRIBED_CHANNELS", &Json::obj(vec![]));
        assert_eq!(subs.get("status").as_i64(), Some(200));

        let disc = handle_message(
            "chat",
            "CHANNEL_DISCONNECT",
            &Json::obj(vec![("channelId", Json::str("0:gl:room42"))]),
        );
        assert_eq!(disc.get("status").as_i64(), Some(200));

        let read_missing = handle_message(
            "group",
            "READ_GROUP",
            &Json::obj(vec![("groupId", Json::str("missing-group"))]),
        );
        assert_eq!(read_missing.get("status").as_i64(), Some(404));

        // Malformed LAN chat packets must be ignored safely.
        let dummy_peer = peerparty_core::PeerId([0; 16]);
        on_lan_chat_packet(dummy_peer, &[]);
        on_lan_chat_packet(dummy_peer, &[0xFF, 0xFE]);
        on_lan_chat_packet(dummy_peer, b"{bad json");
    }

    #[test]
    fn parse_profile_id_prefix_matches_profile_id_of_strictly() {
        let id = peerparty_core::PeerId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xde, 0xad, 0xbe, 0xef, 0x00, 0x00,
            0x0a, 0xbc,
        ]);
        let pid = profile_id_of(id);
        assert_eq!(
            parse_profile_id_prefix(&pid),
            Some([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef])
        );
        // Reject uppercase hex, wrong prefix, wrong length, and non-hex characters.
        assert_eq!(parse_profile_id_prefix("bc-profile-0123456789ABCDEF"), None);
        assert_eq!(parse_profile_id_prefix("bc-cx-0123456789abcdef"), None);
        assert_eq!(parse_profile_id_prefix("bc-profile-0123456789abcde"), None);
        assert_eq!(
            parse_profile_id_prefix("bc-profile-0123456789abcdef00"),
            None
        );
        assert_eq!(parse_profile_id_prefix("bc-profile-0123456789abcdeg"), None);
        assert_eq!(parse_profile_id_prefix(""), None);
    }

    #[test]
    fn format_peer_display_name_falls_back_on_blank() {
        let id = peerparty_core::PeerId([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0a, 0xbc]);
        assert_eq!(format_peer_display_name(id, String::new()), "Player-0abc");
        assert_eq!(
            format_peer_display_name(id, "   \t ".to_string()),
            "Player-0abc"
        );
        assert_eq!(format_peer_display_name(id, "Alice".to_string()), "Alice");
    }

    #[test]
    fn join_group_rejects_closed_group_for_non_member() {
        let created = handle_message(
            "group",
            "CREATE_GROUP",
            &Json::obj(vec![
                ("name", Json::str("ClosedSquad")),
                ("isOpenGroup", Json::Bool(false)),
            ]),
        );
        assert_eq!(created.get("status").as_i64(), Some(200));
        let gid = created
            .get("data")
            .get_str("groupId")
            .expect("groupId")
            .to_string();

        // Owner is already a member, so idempotent JOIN_GROUP still succeeds.
        let owner_join = handle_message(
            "group",
            "JOIN_GROUP",
            &Json::obj(vec![("groupId", Json::str(&gid))]),
        );
        assert_eq!(owner_join.get("status").as_i64(), Some(200));

        // After leaving, joining the closed group must fail with 403.
        let left = handle_message(
            "group",
            "LEAVE_GROUP",
            &Json::obj(vec![("groupId", Json::str(&gid))]),
        );
        assert_eq!(left.get("status").as_i64(), Some(200));

        let blocked = handle_message(
            "group",
            "JOIN_GROUP",
            &Json::obj(vec![("groupId", Json::str(&gid))]),
        );
        assert_eq!(blocked.get("status").as_i64(), Some(403));
    }
}
