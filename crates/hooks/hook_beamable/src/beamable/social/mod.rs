//! Beamable Parties (`/api/parties*`), Presence (`/api/players/*/presence*`,
//! `/api/presence/query`), Social/Friends (`/basic/social/*`), and ChatV2
//! (`/object/chatV2/*`) backed by PeerParty LAN.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{attr_string as attr_str, pub_attr};
use crate::util::encoding::uuid;
use crate::util::json::Json;

use super::auth::{
    error_json, gamer_tag_of, iso_utc, local_identity, peer_from_gamer_tag, unix_ms, unix_secs,
};
use super::{CHAT_SOCK, INVITE_SOCK, PARTY_NS, hub as ws};

const MAX_PARTIES: usize = 64;
const MAX_CHAT_ROOMS: usize = 64;
const MAX_INVITES: usize = 64;
const MAX_PRESENCE: usize = 256;
const MAX_FRIENDS: usize = 512;
/// Maximum length (in characters) of a relayed chat message body.
pub(super) const MAX_MESSAGE_LEN: usize = 2048;
const SEARCH_TIMEOUT: Duration = Duration::from_millis(250);

/// Returns whether the given gamer tag is in the local block list.
pub(super) fn is_blocked_gamer_tag(tag: i64) -> bool {
    let mut buf = [0u8; 20];
    let pid = format_i64_stack(tag, &mut buf);
    let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
    st.blocked.contains(pid)
}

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
        if !l.members.is_empty() {
            let mut buf = [0u8; 20];
            if members.len().saturating_add(l.members.len()) <= 16 {
                for m in &l.members {
                    let pid = format_i64_stack(gamer_tag_of(m.id), &mut buf);
                    if !members.iter().any(|x| x == pid) {
                        members.push(pid.to_string());
                    }
                }
            } else {
                let seen_existing: HashSet<&str> = members.iter().map(String::as_str).collect();
                let mut seen_tags: HashSet<i64> = HashSet::with_capacity(l.members.len());
                let mut added = Vec::new();
                for m in &l.members {
                    let tag = gamer_tag_of(m.id);
                    if seen_tags.insert(tag) {
                        let pid = format_i64_stack(tag, &mut buf);
                        if !seen_existing.contains(pid) {
                            added.push(pid.to_string());
                        }
                    }
                }
                members.extend(added);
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

pub(super) fn format_i64_stack(n: i64, buf: &mut [u8; 20]) -> &str {
    let (mut u, mut pos) = (n.unsigned_abs(), buf.len());
    for slot in buf.iter_mut().rev() {
        pos -= 1;
        *slot = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if n < 0
        && let Some(slot) = buf.get_mut(pos.saturating_sub(1))
    {
        pos -= 1;
        *slot = b'-';
    }
    std::str::from_utf8(buf.get(pos..).unwrap_or_default()).unwrap_or("")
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
    party_order: VecDeque<String>,
    party_invites: Vec<(String, String)>, // (party_id, invited_by)
    friends: BTreeSet<String>,
    blocked: BTreeSet<String>,
    friend_invites: Vec<(String, String)>, // (player_id, direction)
    presence: HashMap<String, PresenceRec>,
    presence_order: VecDeque<String>,
    chat_rooms: HashMap<String, ChatRoomRec>,
    chat_room_order: VecDeque<String>,
}

fn state() -> &'static Mutex<SocialState> {
    static STATE: OnceLock<Mutex<SocialState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("beamable.social", SocialState::default()))
}

use party::{PartySyncError, sync_party_lan_id};

fn publish_party_to_lan(rec: &mut PartyRec) -> Result<(), PartySyncError> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Ok(());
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
        if lan.is_owner(lan_id)
            && let Err(err) = lan.update(lan_id, Some(&lob), &[], &[])
        {
            crate::log!("beamable social: lan.update({lan_id}) failed: {err:?}");
            return Err(PartySyncError::Update(format!("{err:?}")));
        }
    } else {
        match lan.create_lobby(lob) {
            Ok(created) => rec.lan_id = Some(created.id),
            Err(err) => {
                crate::log!("beamable social: lan.create_lobby party failed: {err:?}");
                return Err(PartySyncError::Create(format!("{err:?}")));
            }
        }
    }
    Ok(())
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

fn find_party_by_id(id: &str) -> Option<PartyRec> {
    let lan = crate::net::lan_if_started();
    let local = {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.get(id).cloned()
    };
    if let Some(rec) = local {
        let is_authoritative = match (lan, rec.lan_id.as_deref()) {
            (None, _) => true,
            (Some(lan), Some(lid)) => lan.is_owner(lid),
            (Some(_), None) => false,
        };
        if is_authoritative {
            return Some(rec);
        }
    } else if lan.is_none() {
        return None;
    }
    discover_all_parties().into_iter().find(|p| p.id == id)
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
pub fn on_lan_party_invite(peer: peerparty_core::PeerId, payload: &[u8]) {
    if let Some(lan) = crate::net::lan_if_started()
        && !lan.peers().iter().any(|(p, _)| *p == peer)
    {
        return;
    }
    let Ok(text) = std::str::from_utf8(payload) else {
        return;
    };
    let Some(j) = Json::parse(text) else {
        return;
    };
    let Some(party_id) = j.get_str("partyId") else {
        return;
    };
    let invited_by = gamer_tag_of(peer).to_string();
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
        st.insert_presence(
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

fn create_party(local_pid: &str, parsed: &Json) -> (u16, String) {
    let id = uuid();
    let restriction: String = parsed
        .get_str("restriction")
        .filter(|s| !s.is_empty())
        .unwrap_or("Open")
        .chars()
        .take(64)
        .collect();
    let leader: String = parsed
        .get_str("leader")
        .filter(|s| !s.is_empty())
        .unwrap_or(local_pid)
        .chars()
        .take(64)
        .collect();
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
    if let Err(err) = publish_party_to_lan(&mut rec) {
        return (
            500,
            error_json(
                500,
                "ERR_LAN_SYNC_FAILED",
                &format!("failed to create party: {err}"),
            ),
        );
    }
    let resp = rec.to_json().to_string();
    let evicted = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.insert_party(id.clone(), rec)
    };
    party::leave_lan_parties(evicted);
    emit_party_event("PartyUpdated", &id);
    (200, resp)
}

/// Handles `/api/parties*` and `/api/players/{playerId}/parties*`.
pub fn handle_parties(method: &str, path: &str, body: &str) -> (u16, String) {
    let (tag, _) = local_identity();
    let local_pid = tag.to_string();
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("POST", ["api", "parties"]) => create_party(&local_pid, &parsed),
        ("GET", ["api", "parties", id]) => match find_party_by_id(id) {
            Some(p) => (200, p.to_json().to_string()),
            None => (
                404,
                error_json(404, "ERR_PARTY_NOT_FOUND", "party not found"),
            ),
        },
        ("PUT", ["api", "parties", id]) => {
            let Some(mut rec) = find_party_by_id(id) else {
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
            if let Err(err) = publish_party_to_lan(&mut rec) {
                return (
                    500,
                    error_json(500, "ERR_LAN_SYNC_FAILED", &err.to_string()),
                );
            }
            let resp = rec.to_json().to_string();
            let evicted = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.party_invites.retain(|(pid, _)| pid != *id);
                st.insert_party((*id).to_string(), rec)
            };
            party::leave_lan_parties(evicted);
            emit_party_event("PlayerJoined", id);
            (200, resp)
        }
        ("PUT", ["api", "parties", id, "metadata"]) => {
            let (mut prev_snap, mut snap) = (None, None);
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if let Some(p) = st.parties.get_mut(*id) {
                    if p.leader != local_pid {
                        let msg = "only party leader can update metadata";
                        return (403, error_json(403, "ERR_FORBIDDEN", msg));
                    }
                    prev_snap = Some(p.clone());
                    if let Some(r) = parsed.get_str("restriction") {
                        p.restriction = r.chars().take(64).collect();
                    }
                    if let Some(ms) = parsed.get("maxSize").as_i64() {
                        p.max_size = ms.clamp(1, 64) as i32;
                    }
                    snap = Some(p.clone());
                }
            }
            let Some(mut s) = snap else {
                return (404, error_json(404, "ERR_PARTY_NOT_FOUND", "not found"));
            };
            if let Err(err) = publish_party_to_lan(&mut s) {
                if let Some(prev) = prev_snap {
                    let evicted = lock_ordered(state(), LockLevel::SdkState, "beamable.social")
                        .insert_party((*id).to_string(), prev);
                    party::leave_lan_parties(evicted);
                }
                return (
                    500,
                    error_json(500, "ERR_LAN_SYNC_FAILED", &err.to_string()),
                );
            }
            sync_party_lan_id(id, s.lan_id.as_deref());
            let resp = s.to_json().to_string();
            emit_party_event("PartyUpdated", id);
            (200, resp)
        }
        ("PUT", ["api", "parties", id, "promote"]) => {
            let target = parsed.get_str("playerId").unwrap_or("").to_string();
            let (mut prev_snap, mut snap) = (None, None);
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                if let Some(p) = st.parties.get_mut(*id) {
                    if p.leader != local_pid {
                        let msg = "only party leader can promote";
                        return (403, error_json(403, "ERR_FORBIDDEN", msg));
                    }
                    prev_snap = Some(p.clone());
                    if !target.is_empty() && p.members.iter().any(|m| m == &target) {
                        p.leader = target;
                    }
                    snap = Some(p.clone());
                }
            }
            let Some(mut s) = snap else {
                return (404, error_json(404, "ERR_PARTY_NOT_FOUND", "not found"));
            };
            if let Err(err) = publish_party_to_lan(&mut s) {
                if let Some(prev) = prev_snap {
                    let evicted = lock_ordered(state(), LockLevel::SdkState, "beamable.social")
                        .insert_party((*id).to_string(), prev);
                    party::leave_lan_parties(evicted);
                }
                return (
                    500,
                    error_json(500, "ERR_LAN_SYNC_FAILED", &err.to_string()),
                );
            }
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
                let _ = lan.send(
                    peer,
                    INVITE_SOCK,
                    0,
                    wire.as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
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
            remove_member_from_party(id, &target, &local_pid, kicked)
        }
        ("GET", ["api", "players", player_id, "parties"]) => {
            let found = if crate::net::lan_if_started().is_none() {
                let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.parties
                    .values()
                    .find(|p| p.members.iter().any(|m| m == *player_id))
                    .cloned()
            } else {
                discover_all_parties()
                    .into_iter()
                    .find(|p| p.members.iter().any(|m| m == *player_id))
            };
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
                return remove_member_from_party(
                    &id,
                    player_id,
                    &local_pid,
                    *player_id != local_pid,
                );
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

mod party;
use party::remove_member_from_party;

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
            let default = PresenceRec::default();
            let rec = st.presence.get(*player_id).unwrap_or(&default);
            (200, presence_json(player_id, rec).to_string())
        }
        ("PUT", ["api", "players", player_id, "presence"]) => {
            let now = iso_utc(unix_secs());
            let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
            let entry = st.presence_entry_mut(player_id);
            entry.online = true;
            entry.last_online = now;
            (200, "{}".to_string())
        }
        ("PUT", ["api", "players", player_id, "presence", "status"]) => {
            let status: String = parsed
                .get_str("status")
                .filter(|s| !s.is_empty())
                .unwrap_or("Visible")
                .chars()
                .take(64)
                .collect();
            let desc: String = parsed
                .get_str("description")
                .unwrap_or("")
                .chars()
                .take(512)
                .collect();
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
                st.insert_presence((*player_id).to_string(), rec.clone());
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
            let default = PresenceRec::default();
            let mut out = Vec::new();
            for item in parsed.get("playerIds").as_arr().iter().take(MAX_PRESENCE) {
                if let Some(pid) = item.as_str() {
                    let rec = st.presence.get(pid).unwrap_or(&default);
                    out.push(presence_json(pid, rec));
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
                let mut buf = [0u8; 20];
                for (peer_id, _) in lan.peers() {
                    let pt = format_i64_stack(gamer_tag_of(peer_id), &mut buf);
                    if pt != local_pid.as_str() && !blocked_ids.contains(pt) {
                        friend_ids.insert(pt.to_string());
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
            let name: String = parsed
                .get_str("roomName")
                .or_else(|| parsed.get_str("name"))
                .unwrap_or("LAN Chat")
                .chars()
                .take(128)
                .collect();
            let keep = parsed.get_bool("keepSubscribed").unwrap_or(true);
            let mut players: Vec<i64> = parsed
                .get("players")
                .as_arr()
                .iter()
                .take(128)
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
                st.insert_chat_room(id, rec);
            }
            (200, Json::obj(vec![("room", room_json)]).to_string())
        }
        ("DELETE", ["object", "chatV2" | "chatv2", _, "rooms"]) => {
            if let Some(id) = parsed.get_str("roomId") {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                st.remove_chat_room(id);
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
                for peer_id in lan.peer_ids() {
                    if peer_id != lan.me() {
                        let _ = lan.send(
                            peer_id,
                            CHAT_SOCK,
                            0,
                            msg_str.as_bytes(),
                            peerparty_core::SendOpts::RELIABLE,
                        );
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
mod tests;
