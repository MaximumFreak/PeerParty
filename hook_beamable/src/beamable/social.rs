//! Beamable Parties (`/api/parties*`), Presence (`/api/players/*/presence*`,
//! `/api/presence/query`), Social/Friends (`/basic/social/*`), and ChatV2
//! (`/object/chatV2/*`) backed by PeerParty LAN.

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, Permission, Query, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::uuid;
use crate::util::json::Json;

use super::auth::{
    error_json, gamer_tag_of, iso_utc, local_identity, peer_from_gamer_tag, unix_ms, unix_secs,
};
use super::{CHAT_SOCK, INVITE_SOCK, PARTY_NS, ws};

const MAX_PARTIES: usize = 64;
const MAX_CHAT_ROOMS: usize = 64;
const MAX_INVITES: usize = 64;
const MAX_PRESENCE: usize = 256;
const MAX_FRIENDS: usize = 512;
const MAX_MESSAGE_LEN: usize = 2048;
const SEARCH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
struct PartyRec {
    id: String,
    lan_id: Option<String>,
    lan_lobby: Option<Lobby>,
    restriction: String,
    leader: String,
    members: Vec<String>,
    max_size: i32,
    pending_invites: Vec<String>,
}

impl PartyRec {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::str(&self.id)),
            ("restriction", Json::str(&self.restriction)),
            ("leader", Json::str(&self.leader)),
            (
                "members",
                Json::Arr(self.members.iter().map(Json::str).collect()),
            ),
            ("maxSize", Json::int(i64::from(self.max_size))),
            (
                "pendingInvites",
                Json::Arr(self.pending_invites.iter().map(Json::str).collect()),
            ),
        ])
    }

    fn from_lan_lobby(l: &Lobby) -> Option<Self> {
        let id = attr_str(l, "beam_party_id")?;
        let restriction =
            attr_str(l, "beam_party_restriction").unwrap_or_else(|| "Open".to_string());
        let leader = attr_str(l, "beam_party_leader").unwrap_or_default();
        let max_size = (l.max_members as i32).clamp(1, 64);
        let mut members = Vec::new();
        if let Some(mj) = attr_str(l, "beam_party_members")
            && let Some(parsed) = Json::parse(&mj)
        {
            for item in parsed.as_arr() {
                if let Some(s) = item.as_str() {
                    members.push(s.to_string());
                }
            }
        }
        for m in &l.members {
            let pid = gamer_tag_of(m.id).to_string();
            if !members.iter().any(|x| x == &pid) {
                members.push(pid);
            }
        }
        Some(Self {
            id,
            lan_id: Some(l.id.clone()),
            lan_lobby: Some(l.clone()),
            restriction,
            leader,
            members,
            max_size,
            pending_invites: Vec::new(),
        })
    }
}

#[derive(Clone, Debug)]
struct ChatRoomRec {
    id: String,
    name: String,
    keep_subscribed: bool,
    players: Vec<i64>,
}

impl ChatRoomRec {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::str(&self.id)),
            ("name", Json::str(&self.name)),
            ("keepSubscribed", Json::Bool(self.keep_subscribed)),
            (
                "players",
                Json::Arr(self.players.iter().copied().map(Json::int).collect()),
            ),
        ])
    }
}

#[derive(Clone, Debug)]
struct PresenceRec {
    online: bool,
    status: String,
    description: String,
    last_online: String,
}

impl Default for PresenceRec {
    fn default() -> Self {
        Self {
            online: true,
            status: "Visible".to_string(),
            description: String::new(),
            last_online: iso_utc(unix_secs()),
        }
    }
}

#[derive(Default)]
struct SocialState {
    parties: HashMap<String, PartyRec>,
    party_invites: Vec<(String, String)>, // (party_id, invited_by)
    friends: BTreeSet<String>,
    blocked: BTreeSet<String>,
    friend_invites: Vec<(String, String)>, // (player_id, direction)
    presence: HashMap<String, PresenceRec>,
    chat_rooms: HashMap<String, ChatRoomRec>,
}

fn state() -> &'static Mutex<SocialState> {
    static STATE: OnceLock<Mutex<SocialState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("beamable.social", SocialState::default()))
}

fn pub_attr(key: &str, value: &str) -> Attr {
    Attr {
        key: key.to_string(),
        value: Value::Str(value.to_string()),
        public: true,
    }
}

fn attr_str(l: &Lobby, key: &str) -> Option<String> {
    l.attrs
        .iter()
        .find(|a| a.key == key)
        .map(|a| match &a.value {
            Value::Str(s) => s.clone(),
            Value::Int(n) => n.to_string(),
            Value::Double(d) => d.to_string(),
            Value::Bool(b) => b.to_string(),
        })
}

fn publish_party_to_lan(rec: &mut PartyRec) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let members_json = Json::Arr(rec.members.iter().map(Json::str).collect()).to_string();
    let mut lob = Lobby::new(PARTY_NS);
    lob.id = rec.id.clone();
    lob.max_members = rec.max_size.max(1) as u32;
    lob.permission = Permission::Public;
    lob.attrs = vec![
        pub_attr("beam_party_id", rec.id.as_str()),
        pub_attr("beam_party_restriction", rec.restriction.as_str()),
        pub_attr("beam_party_leader", rec.leader.as_str()),
        pub_attr("beam_party_members", members_json.as_str()),
    ];
    if let Some(lan_id) = rec.lan_id.as_deref() {
        if lan.is_owner(lan_id) {
            let _ = lan.update(lan_id, Some(&lob), &[], &[]);
        }
    } else if let Ok(created) = lan.create_lobby(lob) {
        rec.lan_id = Some(created.id);
    }
}

fn sync_party_lan_id(party_id: &str, lan_id: Option<&str>) {
    let Some(lid) = lan_id else {
        return;
    };
    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
    if let Some(party) = st.parties.get_mut(party_id)
        && party.lan_id.is_none()
    {
        party.lan_id = Some(lid.to_string());
    }
}

fn discover_all_parties() -> Vec<PartyRec> {
    let mut by_id: HashMap<String, PartyRec> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.clone()
    };
    if let Some(lan) = crate::net::lan_if_started() {
        let sid = lan.search(Query::new(PARTY_NS));
        let waiter = ws::register_search_waiter(sid);
        if let Ok(found) = waiter.recv_timeout(SEARCH_TIMEOUT) {
            for l in found {
                let is_owned = lan.is_owner(&l.id);
                if let Some(rec) = PartyRec::from_lan_lobby(&l) {
                    if is_owned {
                        by_id.entry(rec.id.clone()).or_insert(rec);
                    } else {
                        by_id.insert(rec.id.clone(), rec);
                    }
                }
            }
        }
    }
    by_id.into_values().collect()
}

fn emit_party_event(event: &str, party_id: &str) {
    let payload = Json::obj(vec![
        ("Event", Json::str(event)),
        ("Id", Json::str(party_id)),
    ])
    .to_string();
    ws::broadcast_notification("party.update", &payload);
}

/// Records an incoming LAN party invite packet and notifies local WebSocket listeners.
pub fn on_lan_party_invite(payload: &[u8]) {
    let Ok(text) = std::str::from_utf8(payload) else {
        return;
    };
    let Some(j) = Json::parse(text) else {
        return;
    };
    let Some(party_id) = j.get_str("partyId") else {
        return;
    };
    let invited_by = j.get_str("invitedBy").unwrap_or("").to_string();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        if st.party_invites.len() < MAX_INVITES
            && !st.party_invites.iter().any(|(pid, _)| pid == party_id)
        {
            st.party_invites.push((party_id.to_string(), invited_by));
        }
    }
    emit_party_event("PlayerInvited", party_id);
}

/// Updates peer presence when a LAN peer joins or leaves and notifies WebSocket clients.
pub fn on_lan_peer_presence(peer_tag: i64, online: bool) {
    let pid = peer_tag.to_string();
    let now = iso_utc(unix_secs());
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        if st.presence.len() >= MAX_PRESENCE
            && !st.presence.contains_key(&pid)
            && let Some(first) = st.presence.keys().next().cloned()
        {
            st.presence.remove(&first);
        }
        st.presence.insert(
            pid.clone(),
            PresenceRec {
                online,
                status: if online { "Visible" } else { "Invisible" }.to_string(),
                description: String::new(),
                last_online: now.clone(),
            },
        );
    }
    let payload = Json::obj(vec![
        ("friendId", Json::str(pid)),
        ("lastOnline", Json::str(now)),
        (
            "onlineStatus",
            Json::str(if online { "online" } else { "offline" }),
        ),
        ("online", Json::Bool(online)),
        (
            "eventType",
            Json::str(if online { "Visible" } else { "Invisible" }),
        ),
        ("description", Json::str("")),
    ])
    .to_string();
    ws::broadcast_notification("social.friend_presence_changed", &payload);
}

/// Handles `/api/parties*` and `/api/players/{playerId}/parties*`.
pub fn handle_parties(method: &str, path: &str, body: &str) -> (u16, String) {
    let (tag, _) = local_identity();
    let local_pid = tag.to_string();
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("POST", ["api", "parties"]) => {
            let id = uuid();
            let restriction = parsed
                .get_str("restriction")
                .filter(|s| !s.is_empty())
                .unwrap_or("Open")
                .to_string();
            let leader = parsed
                .get_str("leader")
                .filter(|s| !s.is_empty())
                .unwrap_or(&local_pid)
                .to_string();
            let max_size = parsed.get("maxSize").as_i64().unwrap_or(8).clamp(1, 64) as i32;
            let mut rec = PartyRec {
                id: id.clone(),
                lan_id: None,
                lan_lobby: None,
                restriction,
                leader: leader.clone(),
                members: vec![leader],
                max_size,
                pending_invites: Vec::new(),
            };
            publish_party_to_lan(&mut rec);
            let resp = rec.to_json().to_string();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if st.parties.len() >= MAX_PARTIES
                    && let Some(first) = st.parties.keys().next().cloned()
                {
                    st.parties.remove(&first);
                }
                st.parties.insert(id.clone(), rec);
            }
            emit_party_event("PartyUpdated", &id);
            (200, resp)
        }
        ("GET", ["api", "parties", id]) => {
            let found = discover_all_parties().into_iter().find(|p| p.id == *id);
            match found {
                Some(p) => (200, p.to_json().to_string()),
                None => (
                    404,
                    error_json(404, "ERR_PARTY_NOT_FOUND", "party not found"),
                ),
            }
        }
        ("PUT", ["api", "parties", id]) => {
            let Some(mut rec) = discover_all_parties().into_iter().find(|p| p.id == *id) else {
                return (
                    404,
                    error_json(404, "ERR_PARTY_NOT_FOUND", "party not found"),
                );
            };
            if !rec.members.iter().any(|m| m == &local_pid) {
                if rec.members.len() >= rec.max_size.max(1) as usize {
                    return (409, error_json(409, "ERR_PARTY_FULL", "party is full"));
                }
                rec.members.push(local_pid.clone());
            }
            rec.pending_invites.retain(|p| p != &local_pid);
            if let Some(lan) = crate::net::lan_if_started() {
                let already_owner = rec.lan_id.as_deref().is_some_and(|lid| lan.is_owner(lid));
                if !already_owner {
                    if let Some(ref target) = rec.lan_lobby {
                        let _ = lan.join(target);
                    } else if let Some(lan_id) = rec.lan_id.as_deref() {
                        let _ = lan.join_by_id(PARTY_NS, lan_id);
                    }
                }
            }
            publish_party_to_lan(&mut rec);
            let resp = rec.to_json().to_string();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.party_invites.retain(|(pid, _)| pid != *id);
                st.parties.insert((*id).to_string(), rec);
            }
            emit_party_event("PlayerJoined", id);
            (200, resp)
        }
        ("PUT", ["api", "parties", id, "metadata"]) => {
            let mut snap = None;
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if let Some(p) = st.parties.get_mut(*id) {
                    if let Some(r) = parsed.get_str("restriction") {
                        p.restriction = r.to_string();
                    }
                    if let Some(ms) = parsed.get("maxSize").as_i64() {
                        p.max_size = ms.clamp(1, 64) as i32;
                    }
                    snap = Some(p.clone());
                }
            }
            let Some(mut s) = snap else {
                return (
                    404,
                    error_json(404, "ERR_PARTY_NOT_FOUND", "party not found"),
                );
            };
            publish_party_to_lan(&mut s);
            sync_party_lan_id(id, s.lan_id.as_deref());
            let resp = s.to_json().to_string();
            emit_party_event("PartyUpdated", id);
            (200, resp)
        }
        ("PUT", ["api", "parties", id, "promote"]) => {
            let target = parsed.get_str("playerId").unwrap_or("").to_string();
            let mut snap = None;
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if let Some(p) = st.parties.get_mut(*id) {
                    if !target.is_empty() && p.members.iter().any(|m| m == &target) {
                        p.leader = target;
                    }
                    snap = Some(p.clone());
                }
            }
            let Some(mut s) = snap else {
                return (
                    404,
                    error_json(404, "ERR_PARTY_NOT_FOUND", "party not found"),
                );
            };
            publish_party_to_lan(&mut s);
            sync_party_lan_id(id, s.lan_id.as_deref());
            let resp = s.to_json().to_string();
            emit_party_event("PlayerPromotedToLeader", id);
            (200, resp)
        }
        ("POST", ["api", "parties", id, "invite"]) => {
            let target = parsed.get_str("playerId").unwrap_or("").to_string();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if let Some(p) = st.parties.get_mut(*id)
                    && !target.is_empty()
                    && !p.pending_invites.contains(&target)
                    && p.pending_invites.len() < MAX_INVITES
                {
                    p.pending_invites.push(target.clone());
                }
            }
            if let Ok(target_tag) = target.parse::<i64>()
                && let Some(peer) = peer_from_gamer_tag(target_tag)
                && let Some(lan) = crate::net::lan_if_started()
            {
                let wire = Json::obj(vec![
                    ("partyId", Json::str(*id)),
                    ("invitedBy", Json::str(&local_pid)),
                ])
                .to_string();
                let _ = lan.send(peer, INVITE_SOCK, 0, wire.as_bytes(), true, true, true);
            }
            emit_party_event("PlayerInvited", id);
            (200, "{}".to_string())
        }
        ("DELETE", ["api", "parties", id, "invite"]) => {
            let target = parsed.get_str("playerId").unwrap_or("").to_string();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if let Some(p) = st.parties.get_mut(*id) {
                    p.pending_invites.retain(|x| x != &target);
                }
            }
            emit_party_event("PlayerInviteCanceled", id);
            (200, "{}".to_string())
        }
        ("DELETE", ["api", "parties", id, "members"]) => {
            let target = parsed
                .get_str("playerId")
                .filter(|s| !s.is_empty())
                .unwrap_or(&local_pid)
                .to_string();
            let kicked = target != local_pid;
            remove_member_from_party(id, &target, kicked)
        }
        ("GET", ["api", "players", player_id, "parties"]) => {
            let found = discover_all_parties()
                .into_iter()
                .find(|p| p.members.iter().any(|m| m == *player_id));
            match found {
                Some(p) => (200, p.to_json().to_string()),
                None => (
                    404,
                    error_json(404, "ERR_PARTY_NOT_FOUND", "player not in party"),
                ),
            }
        }
        ("DELETE", ["api", "players", player_id, "parties"]) => {
            let party_id = {
                let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.parties
                    .values()
                    .find(|p| p.members.iter().any(|m| m == *player_id))
                    .map(|p| p.id.clone())
            };
            if let Some(id) = party_id {
                let _ = remove_member_from_party(&id, player_id, *player_id != local_pid);
            }
            (200, "{}".to_string())
        }
        (
            "GET",
            ["api", "players", _, "parties", "invites"]
            | ["api", "players", _, "party", "invites"]
            | ["api", "players", _, "party-invites"],
        ) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
            let list: Vec<Json> = st
                .party_invites
                .iter()
                .map(|(pid, by)| {
                    Json::obj(vec![
                        ("partyId", Json::str(pid)),
                        ("invitedBy", Json::str(by)),
                    ])
                })
                .collect();
            (
                200,
                Json::obj(vec![("invitations", Json::Arr(list))]).to_string(),
            )
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "party endpoint not found"),
        ),
    }
}

fn remove_member_from_party(id: &str, target: &str, kicked: bool) -> (u16, String) {
    let (left_lan_id, destroy_lan_id, snap) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        let Some(p) = st.parties.get_mut(id) else {
            return (
                404,
                error_json(404, "ERR_PARTY_NOT_FOUND", "party not found"),
            );
        };
        p.members.retain(|m| m != target);
        if p.members.is_empty() {
            let removed = st.parties.remove(id);
            (None, removed.and_then(|r| r.lan_id), None)
        } else if !kicked {
            let removed = st.parties.remove(id);
            (removed.and_then(|r| r.lan_id), None, None)
        } else {
            if p.leader == target
                && let Some(first) = p.members.first()
            {
                p.leader = first.clone();
            }
            (None, None, Some(p.clone()))
        }
    };
    if let Some(lid) = destroy_lan_id
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.destroy(&lid);
    } else if let Some(lid) = left_lan_id
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.leave(&lid);
    } else if let Some(mut s) = snap {
        publish_party_to_lan(&mut s);
        sync_party_lan_id(id, s.lan_id.as_deref());
    }
    emit_party_event(if kicked { "PlayerKicked" } else { "PlayerLeft" }, id);
    (200, "{}".to_string())
}

fn presence_json(player_id: &str, rec: &PresenceRec) -> Json {
    Json::obj(vec![
        ("playerId", Json::str(player_id)),
        ("online", Json::Bool(rec.online)),
        ("status", Json::str(&rec.status)),
        ("description", Json::str(&rec.description)),
        ("lastOnline", Json::str(&rec.last_online)),
    ])
}

/// Handles `/api/players/{playerId}/presence*` and `/api/presence/query`.
pub fn handle_presence(method: &str, path: &str, body: &str) -> (u16, String) {
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("GET", ["api", "players", player_id, "presence"]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
            let rec = st.presence.get(*player_id).cloned().unwrap_or_default();
            (200, presence_json(player_id, &rec).to_string())
        }
        ("PUT", ["api", "players", player_id, "presence"]) => {
            let now = iso_utc(unix_secs());
            let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
            if st.presence.len() >= MAX_PRESENCE
                && !st.presence.contains_key(*player_id)
                && let Some(first) = st.presence.keys().next().cloned()
            {
                st.presence.remove(&first);
            }
            let entry = st.presence.entry((*player_id).to_string()).or_default();
            entry.online = true;
            entry.last_online = now;
            (200, "{}".to_string())
        }
        ("PUT", ["api", "players", player_id, "presence", "status"]) => {
            let status = parsed
                .get_str("status")
                .filter(|s| !s.is_empty())
                .unwrap_or("Visible")
                .to_string();
            let desc = parsed.get_str("description").unwrap_or("").to_string();
            let now = iso_utc(unix_secs());
            let online = !status.eq_ignore_ascii_case("Invisible");
            let rec = PresenceRec {
                online,
                status: status.clone(),
                description: desc.clone(),
                last_online: now.clone(),
            };
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if st.presence.len() >= MAX_PRESENCE
                    && !st.presence.contains_key(*player_id)
                    && let Some(first) = st.presence.keys().next().cloned()
                {
                    st.presence.remove(&first);
                }
                st.presence.insert((*player_id).to_string(), rec.clone());
            }
            let notif = Json::obj(vec![
                ("friendId", Json::str(*player_id)),
                ("lastOnline", Json::str(&now)),
                (
                    "onlineStatus",
                    Json::str(if online { "online" } else { "offline" }),
                ),
                ("online", Json::Bool(online)),
                ("eventType", Json::str(&status)),
                ("description", Json::str(&desc)),
            ])
            .to_string();
            ws::broadcast_notification("social.friend_presence_changed", &notif);
            (200, presence_json(player_id, &rec).to_string())
        }
        ("POST", ["api", "presence", "query"]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
            let mut out = Vec::new();
            for item in parsed.get("playerIds").as_arr() {
                if let Some(pid) = item.as_str() {
                    let rec = st.presence.get(pid).cloned().unwrap_or_default();
                    out.push(presence_json(pid, &rec));
                }
            }
            (
                200,
                Json::obj(vec![("playersStatus", Json::Arr(out))]).to_string(),
            )
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "presence endpoint not found"),
        ),
    }
}

/// Handles `/basic/social/*` friends and blocklist endpoints.
pub fn handle_social(method: &str, path: &str, body: &str) -> (u16, String) {
    let (local_tag, _) = local_identity();
    let local_pid = local_tag.to_string();
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, clean) {
        ("GET", "/basic/social/my" | "/basic/social") => {
            let (mut friend_ids, blocked_ids, friend_invites) = {
                let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                (
                    st.friends.clone(),
                    st.blocked.clone(),
                    st.friend_invites.clone(),
                )
            };
            if let Some(lan) = crate::net::lan_if_started() {
                for (peer_id, _) in lan.peers() {
                    let pt = gamer_tag_of(peer_id).to_string();
                    if pt != local_pid && !blocked_ids.contains(&pt) {
                        friend_ids.insert(pt);
                    }
                }
            }
            let friends: Vec<Json> = friend_ids
                .iter()
                .map(|pid| {
                    Json::obj(vec![
                        ("playerId", Json::str(pid)),
                        ("source", Json::str("native")),
                    ])
                })
                .collect();
            let blocked: Vec<Json> = blocked_ids
                .iter()
                .map(|pid| Json::obj(vec![("playerId", Json::str(pid))]))
                .collect();
            let invites: Vec<Json> = friend_invites
                .iter()
                .map(|(pid, dir)| {
                    Json::obj(vec![
                        ("playerId", Json::str(pid)),
                        ("direction", Json::str(dir)),
                    ])
                })
                .collect();
            let resp = Json::obj(vec![
                ("playerId", Json::str(&local_pid)),
                ("friends", Json::Arr(friends)),
                ("blocked", Json::Arr(blocked)),
                ("invites", Json::Arr(invites)),
            ]);
            (200, resp.to_string())
        }
        ("POST", "/basic/social/friends/make" | "/basic/social/friends/invite") => {
            let target = parsed
                .get("gamerTag")
                .as_i64()
                .map(|n| n.to_string())
                .or_else(|| parsed.get_str("playerId").map(String::from))
                .unwrap_or_default();
            if !target.is_empty() && target != local_pid {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if st.friends.len() < MAX_FRIENDS {
                    st.friends.insert(target.clone());
                }
                st.blocked.remove(&target);
            }
            if let Ok(ft) = target.parse::<i64>() {
                let notif = Json::obj(vec![
                    ("player", Json::int(local_tag)),
                    ("friend", Json::int(ft)),
                    ("etype", Json::str("friend")),
                ])
                .to_string();
                ws::broadcast_notification("SOCIAL.UPDATE", &notif);
            }
            (
                200,
                Json::obj(vec![
                    ("result", Json::str("ok")),
                    ("data", Json::Obj(Vec::new())),
                ])
                .to_string(),
            )
        }
        ("DELETE", "/basic/social/friends" | "/basic/social/friends/invite") => {
            let target = parsed
                .get("gamerTag")
                .as_i64()
                .map(|n| n.to_string())
                .or_else(|| parsed.get_str("playerId").map(String::from))
                .unwrap_or_default();
            if !target.is_empty() {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.friends.remove(&target);
                st.friend_invites.retain(|(p, _)| p != &target);
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        ("POST", "/basic/social/friends/import") => (
            200,
            Json::obj(vec![("result", Json::str("ok"))]).to_string(),
        ),
        ("POST", "/basic/social/blocked") => {
            if let Some(target) = parsed
                .get("playerId")
                .as_str()
                .map(String::from)
                .or_else(|| parsed.get("gamerTag").as_i64().map(|n| n.to_string()))
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.friends.remove(&target);
                if st.blocked.len() < MAX_FRIENDS {
                    st.blocked.insert(target);
                }
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        ("DELETE", "/basic/social/blocked") => {
            if let Some(target) = parsed
                .get("playerId")
                .as_str()
                .map(String::from)
                .or_else(|| parsed.get("gamerTag").as_i64().map(|n| n.to_string()))
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.blocked.remove(&target);
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "social endpoint not found"),
        ),
    }
}

/// Handles `/object/chatV2/{objectId}/*` rooms and messages.
pub fn handle_chat(method: &str, path: &str, body: &str) -> (u16, String) {
    let (local_tag, _) = local_identity();
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("GET", ["object", "chatV2" | "chatv2", _, "rooms"])
        | ("GET", ["object", "chatV2" | "chatv2", _]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
            let rooms: Vec<Json> = st.chat_rooms.values().map(ChatRoomRec::to_json).collect();
            (
                200,
                Json::obj(vec![("rooms", Json::Arr(rooms))]).to_string(),
            )
        }
        ("POST", ["object", "chatV2" | "chatv2", _, "rooms"]) => {
            let id = uuid();
            let name = parsed
                .get_str("roomName")
                .or_else(|| parsed.get_str("name"))
                .unwrap_or("LAN Chat")
                .to_string();
            let keep = parsed.get_bool("keepSubscribed").unwrap_or(true);
            let mut players: Vec<i64> = parsed
                .get("players")
                .as_arr()
                .iter()
                .filter_map(Json::as_i64)
                .collect();
            if !players.contains(&local_tag) {
                players.push(local_tag);
            }
            let rec = ChatRoomRec {
                id: id.clone(),
                name,
                keep_subscribed: keep,
                players,
            };
            let room_json = rec.to_json();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if st.chat_rooms.len() >= MAX_CHAT_ROOMS
                    && let Some(first) = st.chat_rooms.keys().next().cloned()
                {
                    st.chat_rooms.remove(&first);
                }
                st.chat_rooms.insert(id, rec);
            }
            (200, Json::obj(vec![("room", room_json)]).to_string())
        }
        ("DELETE", ["object", "chatV2" | "chatv2", _, "rooms"]) => {
            if let Some(id) = parsed.get_str("roomId") {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.chat_rooms.remove(id);
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        ("POST", ["object", "chatV2" | "chatv2", _, "messages"]) => {
            let room_id = parsed.get_str("roomId").unwrap_or("global").to_string();
            let content: String = parsed
                .get_str("content")
                .unwrap_or("")
                .chars()
                .take(MAX_MESSAGE_LEN)
                .collect();
            let msg = Json::obj(vec![
                ("roomId", Json::str(&room_id)),
                ("gamerTag", Json::int(local_tag)),
                ("messageId", Json::str(uuid())),
                ("timestampMillis", Json::int(unix_ms())),
                ("content", Json::str(&content)),
                ("censoredContent", Json::str(&content)),
                ("reactions", Json::Obj(Vec::new())),
            ]);
            let msg_str = msg.to_string();
            ws::broadcast_notification("chat.message", &msg_str);
            if let Some(lan) = crate::net::lan_if_started() {
                for (peer_id, _) in lan.peers() {
                    if peer_id != lan.me() {
                        let _ =
                            lan.send(peer_id, CHAT_SOCK, 0, msg_str.as_bytes(), true, true, true);
                    }
                }
            }
            (200, Json::obj(vec![("message", msg)]).to_string())
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "chat endpoint not found"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn party_create_metadata_promote_and_leave() {
        let (c1, b1) = handle_parties(
            "POST",
            "/api/parties",
            r#"{"restriction":"Open","maxSize":4}"#,
        );
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("json");
        let id = j1.get_str("id").expect("id").to_string();

        let (c2, b2) = handle_parties(
            "PUT",
            &format!("/api/parties/{id}/metadata"),
            r#"{"restriction":"Closed","maxSize":2}"#,
        );
        assert_eq!(c2, 200);
        assert_eq!(
            Json::parse(&b2).expect("json").get_str("restriction"),
            Some("Closed")
        );

        let (c3, _) = handle_parties("DELETE", &format!("/api/parties/{id}/members"), "{}");
        assert_eq!(c3, 200);
    }

    #[test]
    fn presence_and_chat_roundtrip() {
        let (c1, b1) = handle_presence(
            "PUT",
            "/api/players/1001/presence/status",
            r#"{"status":"Away","description":"In Menu"}"#,
        );
        assert_eq!(c1, 200);
        assert_eq!(
            Json::parse(&b1).expect("json").get_str("status"),
            Some("Away")
        );

        let (c2, b2) = handle_chat(
            "POST",
            "/object/chatV2/1001/messages",
            r#"{"roomId":"r1","content":"hello lan"}"#,
        );
        assert_eq!(c2, 200);
        assert_eq!(
            Json::parse(&b2)
                .expect("json")
                .get("message")
                .get_str("content"),
            Some("hello lan")
        );

        let (c3, _) = handle_chat("GET", "/object/chatv2/1001/rooms", "");
        assert_eq!(c3, 200);
    }

    #[test]
    fn from_lan_lobby_preserves_remote_party_and_members() {
        let mut lob = Lobby::new(PARTY_NS);
        lob.id = "remote-party-1".to_string();
        lob.max_members = 4;
        lob.attrs = vec![
            pub_attr("beam_party_id", "remote-party-1"),
            pub_attr("beam_party_leader", "1000000001"),
        ];
        let peer = peerparty_core::PeerId([0x22; 16]);
        lob.members.push(peerparty_core::Member {
            id: peer,
            attrs: Vec::new(),
        });

        let rec = PartyRec::from_lan_lobby(&lob).expect("parsed party");
        assert_eq!(rec.lan_id.as_deref(), Some("remote-party-1"));
        assert!(rec.lan_lobby.is_some());
        let peer_tag = gamer_tag_of(peer).to_string();
        assert!(rec.members.iter().any(|m| m == &peer_tag));
    }
}
