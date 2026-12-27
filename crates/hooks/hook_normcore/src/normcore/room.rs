//! Normcore room registry, Quickmatch room groups, and PeerParty LAN room backing.
//!
//! Rooms discovered via `lan.search` keep their `Lobby` struct so remote joins can
//! pass it directly to `lan.join(&lobby)` (falling back to `lan.join_by_id`).
//! Updates to LAN lobbies are strictly guarded by `lan.is_owner`, and leaving a
//! multi-player room invokes `lan.leave`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, PeerId, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::{ROOM_NS, ws};

const MAX_ROOMS: usize = 128;
const MAX_ROOM_NAME_LEN: usize = 511;
const MAX_MEMBERS: usize = 500;
const SEARCH_TIMEOUT: Duration = Duration::from_millis(600);
const ROOM_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const ROOM_CODE_LEN: usize = 6;

/// Canonical Normcore region list documented at `https://docs.normcore.io/guides/regions`.
pub const CANONICAL_REGIONS: &[(&str, &str)] = &[
    ("us-east", "US East"),
    ("us-central", "US Central"),
    ("us-west", "US West"),
    ("europe-west", "Europe"),
    ("me-central", "Middle East"),
    ("asia-southeast", "Asia Southeast"),
    ("asia-east", "Asia East"),
    ("oceania", "Oceania"),
    ("africa-south", "South Africa"),
    ("southamerica-east", "South America"),
    ("asia-south", "India"),
];

/// Current Unix epoch timestamp in seconds.
pub fn unix_secs() -> u64 {
    crate::util::time::unix_u64()
}

/// Deterministic positive client ID derived from a PeerParty `PeerId`.
pub fn client_id_of(peer: PeerId) -> i32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in peer.0 {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    ((h & 0x3FFF_FFFF) as i32).max(1)
}

/// Returns `(local_peer_id, local_client_id, display_name)`.
pub fn local_identity() -> (PeerId, i32, String) {
    let (peer, name) = if let Some(lan) = crate::net::lan() {
        (lan.me(), lan.name().to_string())
    } else {
        (PeerId([0x4e; 16]), "Player".to_string())
    };
    let cid = client_id_of(peer);
    let display = if name.trim().is_empty() {
        format!("Player{}", cid % 10_000)
    } else {
        name
    };
    (peer, cid, display)
}

/// Validates a Normcore Quickmatch room group name:
/// 1-32 chars, starts with ASCII letter, contains only letters, digits, `-`, and `_`.
pub fn valid_room_group_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
}

/// Validates a Normcore room name (`1..=511` bytes).
pub fn valid_room_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed.len() <= MAX_ROOM_NAME_LEN
}

/// A Normcore room tracked locally and mirrored over PeerParty LAN.
#[derive(Clone, Debug)]
pub struct RoomRec {
    pub room_name: String,
    pub region: String,
    pub app_key: String,
    pub quickmatch_group: String,
    pub quickmatch_code: String,
    pub capacity: usize,
    pub created_at: u64,
    pub members: Vec<i32>,
    pub lan_id: Option<String>,
    pub lan_lobby: Option<Lobby>,
    pub owner_client_id: i32,
}

impl RoomRec {
    pub fn is_quickmatch(&self) -> bool {
        !self.quickmatch_group.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.members.len() >= self.capacity.max(1)
    }

    pub fn to_json(&self, host: &str) -> Json {
        let mut fields = vec![
            ("roomName", Json::str(&self.room_name)),
            ("name", Json::str(&self.room_name)),
            ("region", Json::str(&self.region)),
            ("address", Json::str("127.0.0.1")),
            ("host", Json::str(host)),
            ("port", Json::int(443)),
            ("capacity", Json::int(self.capacity as i64)),
            ("playerCount", Json::int(self.members.len() as i64)),
            ("createdAt", Json::int(self.created_at as i64)),
            (
                "members",
                Json::Arr(
                    self.members
                        .iter()
                        .map(|m| Json::int(i64::from(*m)))
                        .collect(),
                ),
            ),
            ("quickmatchRoom", Json::Bool(self.is_quickmatch())),
        ];
        if self.is_quickmatch() {
            fields.push(("quickmatchRoomGroupName", Json::str(&self.quickmatch_group)));
            fields.push(("quickmatchRoomCode", Json::str(&self.quickmatch_code)));
            fields.push(("quickmatchRoomCapacity", Json::int(self.capacity as i64)));
        }
        Json::obj(fields)
    }

    pub fn from_lan_lobby(l: &Lobby) -> Option<Self> {
        let room_name = attr_str(l, "nc_room_name")?;
        if room_name.is_empty() {
            return None;
        }
        let region = attr_str(l, "nc_region").unwrap_or_else(|| "us-east".to_string());
        let app_key = attr_str(l, "nc_app_key").unwrap_or_default();
        let quickmatch_group = attr_str(l, "nc_qm_group").unwrap_or_default();
        let quickmatch_code = attr_str(l, "nc_qm_code").unwrap_or_default();
        let capacity = attr_str(l, "nc_capacity")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(l.max_members.max(1) as usize)
            .clamp(1, MAX_MEMBERS);
        let created_at = attr_str(l, "nc_created_at")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let owner_client_id = attr_str(l, "nc_owner")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or_else(|| client_id_of(l.owner));

        // When live PeerParty LAN lobby membership is present, use it as the authoritative
        // member list so departed peers are removed immediately; otherwise fall back to
        // serialized `nc_members` (or owner).
        let mut members: Vec<i32> = if !l.members.is_empty() {
            let mut live = Vec::with_capacity(l.members.len().min(MAX_MEMBERS));
            for peer in &l.members {
                let cid = client_id_of(peer.id);
                if !live.contains(&cid) && live.len() < MAX_MEMBERS {
                    live.push(cid);
                }
            }
            live
        } else {
            attr_str(l, "nc_members")
                .and_then(|s| Json::parse(&s))
                .map(|j| {
                    j.as_arr()
                        .iter()
                        .filter_map(|v| v.as_i64().map(|n| n as i32))
                        .take(MAX_MEMBERS)
                        .collect()
                })
                .unwrap_or_default()
        };
        if members.is_empty() && owner_client_id > 0 {
            members.push(owner_client_id);
        }

        Some(Self {
            room_name,
            region,
            app_key,
            quickmatch_group,
            quickmatch_code,
            capacity,
            created_at,
            members,
            lan_id: Some(l.id.clone()),
            lan_lobby: Some(l.clone()),
            owner_client_id,
        })
    }
}

#[derive(Default)]
struct RoomState {
    rooms: HashMap<String, RoomRec>,
    room_order: VecDeque<String>,
}

impl RoomState {
    fn insert_room(&mut self, rec: RoomRec) {
        let key = rec.room_name.clone();
        if !self.rooms.contains_key(&key) {
            while self.rooms.len() >= MAX_ROOMS {
                let Some(oldest_key) = self.room_order.pop_front() else {
                    break;
                };
                self.rooms.remove(&oldest_key);
            }
            self.room_order.push_back(key.clone());
        }
        self.rooms.insert(key, rec);
    }
}

fn state() -> &'static Mutex<RoomState> {
    static STATE: OnceLock<Mutex<RoomState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("normcore.room", RoomState::default()))
}

use crate::util::baas::{attr_string as attr_str, pub_attr};

fn room_attrs(rec: &RoomRec) -> Vec<Attr> {
    let members_json = Json::Arr(
        rec.members
            .iter()
            .map(|m| Json::int(i64::from(*m)))
            .collect(),
    )
    .to_string();
    vec![
        pub_attr("nc_room_name", &rec.room_name),
        pub_attr("nc_region", &rec.region),
        pub_attr("nc_app_key", &rec.app_key),
        pub_attr("nc_qm_group", &rec.quickmatch_group),
        pub_attr("nc_qm_code", &rec.quickmatch_code),
        pub_attr("nc_capacity", &rec.capacity.to_string()),
        pub_attr("nc_created_at", &rec.created_at.to_string()),
        pub_attr("nc_owner", &rec.owner_client_id.to_string()),
        pub_attr("nc_members", &members_json),
    ]
}

fn publish_room_to_lan(rec: &mut RoomRec) {
    let Some(lan) = crate::net::lan() else {
        return;
    };
    let mut lob = Lobby::new(ROOM_NS);
    lob.id = rec.lan_id.clone().unwrap_or_else(uuid);
    lob.max_members = rec.capacity.clamp(1, MAX_MEMBERS) as u32;
    lob.permission = Permission::Public;
    lob.attrs = room_attrs(rec);

    if let Some(existing_id) = rec.lan_id.as_deref() {
        if lan.is_owner(existing_id) {
            let _ = lan.update(existing_id, Some(&lob), &[], &[]);
        }
        return;
    }
    if let Ok(created) = lan.create_lobby(lob) {
        rec.lan_id = Some(created.id.clone());
        rec.lan_lobby = Some(created);
    }
}

/// Removes cached remote (non-owned) rooms whose backing LAN lobby no longer appears in
/// the latest LAN search results.
fn prune_stale_remote_rooms<F>(
    rooms: &mut HashMap<String, RoomRec>,
    live_lan_ids: &HashSet<String>,
    is_owned: F,
) where
    F: Fn(&str) -> bool,
{
    rooms.retain(|_, rec| match rec.lan_id.as_deref() {
        Some(id) if !is_owned(id) => live_lan_ids.contains(id),
        _ => true,
    });
}

/// Discovers all Normcore rooms across local state and PeerParty LAN.
/// Remote (non-owned) rooms are refreshed from LAN search results and vanished remote
/// lobbies are pruned so Quickmatch never picks dead rooms.
pub fn discover_rooms() -> Vec<RoomRec> {
    let mut by_name: HashMap<String, RoomRec> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "normcore.room");
        st.rooms.clone()
    };

    if let Some(lan) = crate::net::lan() {
        let sid = lan.search(Query::new(ROOM_NS));
        let waiter = ws::register_search_waiter(sid);
        if let Ok(found) = waiter.recv_timeout(SEARCH_TIMEOUT) {
            let mut live_ids: HashSet<String> = HashSet::with_capacity(found.len());
            let mut refreshed = Vec::new();
            for lobby in found {
                live_ids.insert(lobby.id.clone());
                if let Some(rec) = RoomRec::from_lan_lobby(&lobby) {
                    let is_owned = lan.is_owner(&lobby.id);
                    if !is_owned || !by_name.contains_key(&rec.room_name) {
                        refreshed.push(rec.clone());
                        by_name.insert(rec.room_name.clone(), rec);
                    }
                }
            }
            prune_stale_remote_rooms(&mut by_name, &live_ids, |id| lan.is_owner(id));
            let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.room");
            let st = &mut *st;
            prune_stale_remote_rooms(&mut st.rooms, &live_ids, |id| lan.is_owner(id));
            st.room_order.retain(|k| st.rooms.contains_key(k));
            for rec in refreshed {
                st.insert_room(rec);
            }
        }
    }

    by_name.into_values().collect()
}

/// Picks the preferred region from a list of requested regions, falling back to `"us-east"`.
pub fn select_region(preferred: &[String]) -> String {
    for p in preferred {
        let trimmed = p.trim();
        if let Some((code, _)) = CANONICAL_REGIONS
            .iter()
            .find(|(c, _)| c.eq_ignore_ascii_case(trimmed))
        {
            return (*code).to_string();
        }
    }
    "us-east".to_string()
}

/// Joins an existing room or creates a new one if absent.
pub fn connect_to_room(
    room_name: &str,
    app_key: &str,
    preferred_regions: &[String],
    quickmatch_group: &str,
    quickmatch_code: &str,
    capacity: usize,
) -> Result<(RoomRec, i32), (&'static str, &'static str)> {
    if !valid_room_name(room_name) {
        return Err(("InvalidRoomName", "Room name must be 1 to 511 characters."));
    }
    let discovered = discover_rooms();
    connect_to_room_in(
        discovered,
        room_name,
        app_key,
        preferred_regions,
        quickmatch_group,
        quickmatch_code,
        capacity,
    )
}

fn connect_to_room_in(
    discovered: Vec<RoomRec>,
    room_name: &str,
    app_key: &str,
    preferred_regions: &[String],
    quickmatch_group: &str,
    quickmatch_code: &str,
    capacity: usize,
) -> Result<(RoomRec, i32), (&'static str, &'static str)> {
    if !valid_room_name(room_name) {
        return Err(("InvalidRoomName", "Room name must be 1 to 511 characters."));
    }
    let (_, local_cid, _) = local_identity();

    let mut rec = if let Some(existing) = discovered.into_iter().find(|r| r.room_name == room_name)
    {
        if existing.is_full() && !existing.members.contains(&local_cid) {
            return Err(("QuickmatchRoomFull", "Room is at capacity."));
        }
        existing
    } else {
        RoomRec {
            room_name: room_name.to_string(),
            region: select_region(preferred_regions),
            app_key: app_key.to_string(),
            quickmatch_group: quickmatch_group.to_string(),
            quickmatch_code: quickmatch_code.to_string(),
            capacity: capacity.clamp(1, MAX_MEMBERS),
            created_at: unix_secs(),
            members: vec![local_cid],
            lan_id: None,
            lan_lobby: None,
            owner_client_id: local_cid,
        }
    };

    if !rec.members.contains(&local_cid) {
        rec.members.push(local_cid);
    }

    if let Some(lan) = crate::net::lan() {
        let is_owner = rec.lan_id.as_deref().is_some_and(|id| lan.is_owner(id));
        if !is_owner {
            if let Some(target) = rec.lan_lobby.as_ref() {
                if let Err(e) = lan.join(target) {
                    crate::log!("normcore: lan.join failed for '{}': {e:?}", rec.room_name);
                    return Err(("QuickmatchRoomNotFound", "Failed to join room lobby."));
                }
            } else if let Some(lan_id) = rec.lan_id.as_deref()
                && let Err(e) = lan.join_by_id(ROOM_NS, lan_id)
            {
                crate::log!(
                    "normcore: lan.join_by_id failed for '{}': {e:?}",
                    rec.room_name
                );
                return Err(("QuickmatchRoomNotFound", "Failed to join room lobby."));
            }
        }
    }

    publish_room_to_lan(&mut rec);

    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.room");
        st.insert_room(rec.clone());
    }

    Ok((rec, local_cid))
}

/// Selects the best available Quickmatch room per Normcore's documented rule:
/// room with the most players that still has space; tie-break by most recently created.
pub fn pick_quickmatch_candidate<'a>(
    rooms: &'a [RoomRec],
    group: &str,
    excluded: &[String],
) -> Option<&'a RoomRec> {
    rooms
        .iter()
        .filter(|r| {
            r.quickmatch_group == group
                && !r.is_full()
                && !excluded.iter().any(|e| e == &r.room_name)
        })
        .max_by_key(|r| (r.members.len(), r.created_at))
}

/// Joins the next available Quickmatch room in `group`, or creates one with a fresh room code.
pub fn connect_quickmatch_next(
    group: &str,
    capacity: usize,
    app_key: &str,
    preferred_regions: &[String],
    excluded: &[String],
) -> Result<(RoomRec, i32), (&'static str, &'static str)> {
    if !valid_room_group_name(group) {
        return Err((
            "QuickmatchRoomGroupNameInvalid",
            "Room group name must be 1-32 characters, start with a letter, and contain only letters, numbers, hyphens, and underscores.",
        ));
    }
    let cap = capacity.clamp(1, MAX_MEMBERS);
    let rooms = discover_rooms();
    if let Some(best) = pick_quickmatch_candidate(&rooms, group, excluded).cloned() {
        return connect_to_room_in(
            rooms,
            &best.room_name,
            app_key,
            preferred_regions,
            group,
            &best.quickmatch_code,
            best.capacity,
        );
    }

    let code = random_text(ROOM_CODE_LEN, ROOM_CODE_ALPHABET);
    let room_name = format!("{group}-{code}");
    connect_to_room_in(
        rooms,
        &room_name,
        app_key,
        preferred_regions,
        group,
        &code,
        cap,
    )
}

/// Connects directly to a Quickmatch room by `(group, room_code)`.
pub fn connect_quickmatch_direct(
    group: &str,
    room_code: &str,
    app_key: &str,
    preferred_regions: &[String],
) -> Result<(RoomRec, i32), (&'static str, &'static str)> {
    if !valid_room_group_name(group) {
        return Err((
            "QuickmatchRoomGroupNameInvalid",
            "Invalid Quickmatch room group name.",
        ));
    }
    let code = room_code.trim().to_ascii_uppercase();
    if code.is_empty() {
        return Err(("QuickmatchRoomNotFound", "Room code is required."));
    }
    let rooms = discover_rooms();
    let Some(found) = rooms
        .iter()
        .find(|r| r.quickmatch_group == group && r.quickmatch_code.eq_ignore_ascii_case(&code))
        .cloned()
    else {
        return Err(("QuickmatchRoomNotFound", "Quickmatch room not found."));
    };
    connect_to_room_in(
        rooms,
        &found.room_name,
        app_key,
        preferred_regions,
        group,
        &found.quickmatch_code,
        found.capacity,
    )
}

fn remove_room_if_unchanged(
    st: &mut RoomState,
    room_name: &str,
    lan_id: &Option<String>,
    created_at: u64,
    local_cid: i32,
) -> bool {
    let unchanged = st.rooms.get(room_name).is_some_and(|cur| {
        cur.lan_id == *lan_id && cur.created_at == created_at && !cur.members.contains(&local_cid)
    });
    if unchanged {
        st.room_order.retain(|k| k != room_name);
        st.rooms.remove(room_name);
    }
    unchanged
}

/// Leaves a room and departs its backing PeerParty LAN lobby if still present.
pub fn leave_room(room_name: &str) -> bool {
    let (_, local_cid, _) = local_identity();
    let removed = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.room");
        let Some(rec) = st.rooms.get_mut(room_name) else {
            return false;
        };
        rec.members.retain(|m| *m != local_cid);
        if rec.members.is_empty() {
            st.room_order.retain(|k| k != room_name);
            st.rooms.remove(room_name)
        } else {
            let mut copy = rec.clone();
            drop(st);
            if let Some(lan) = crate::net::lan()
                && let Some(lan_id) = copy.lan_id.clone()
            {
                if lan.is_owner(&lan_id) {
                    publish_room_to_lan(&mut copy);
                }
                let _ = lan.leave(&lan_id);
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.room");
            remove_room_if_unchanged(&mut st, room_name, &copy.lan_id, copy.created_at, local_cid);
            return true;
        }
    };

    if let Some(rec) = removed {
        if let Some(lan) = crate::net::lan()
            && let Some(lan_id) = rec.lan_id.as_deref()
        {
            let _ = lan.leave(lan_id);
        }
        return true;
    }
    false
}

/// Returns the JSON payload for `GetRegionsList`.
pub fn regions_response_json() -> Json {
    let regions: Vec<Json> = CANONICAL_REGIONS
        .iter()
        .map(|(code, display)| {
            Json::obj(vec![
                ("name", Json::str(*code)),
                ("displayName", Json::str(*display)),
                ("address", Json::str("127.0.0.1")),
                ("ping", Json::int(1)),
            ])
        })
        .collect();
    Json::obj(vec![
        (
            "client",
            Json::obj(vec![
                ("address", Json::str("127.0.0.1")),
                (
                    "location",
                    Json::obj(vec![
                        ("latitude", Json::int(0)),
                        ("longitude", Json::int(0)),
                    ]),
                ),
            ]),
        ),
        ("regions", Json::Arr(regions)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_quickmatch_group_names() {
        assert!(valid_room_group_name("lobby"));
        assert!(valid_room_group_name("game-2v2_ranked"));
        assert!(!valid_room_group_name(""));
        assert!(!valid_room_group_name("123invalid"));
        assert!(!valid_room_group_name("bad space"));
        assert!(!valid_room_group_name(&"a".repeat(33)));
    }

    #[test]
    fn quickmatch_picks_most_populated_then_newest() {
        let rooms = vec![
            RoomRec {
                room_name: "lobby-A".into(),
                region: "us-east".into(),
                app_key: "k".into(),
                quickmatch_group: "lobby".into(),
                quickmatch_code: "AAAAAA".into(),
                capacity: 4,
                created_at: 100,
                members: vec![1, 2],
                lan_id: None,
                lan_lobby: None,
                owner_client_id: 1,
            },
            RoomRec {
                room_name: "lobby-B".into(),
                region: "us-east".into(),
                app_key: "k".into(),
                quickmatch_group: "lobby".into(),
                quickmatch_code: "BBBBBB".into(),
                capacity: 4,
                created_at: 200,
                members: vec![3, 4],
                lan_id: None,
                lan_lobby: None,
                owner_client_id: 3,
            },
            RoomRec {
                room_name: "lobby-FULL".into(),
                region: "us-east".into(),
                app_key: "k".into(),
                quickmatch_group: "lobby".into(),
                quickmatch_code: "CCCCCC".into(),
                capacity: 2,
                created_at: 300,
                members: vec![5, 6],
                lan_id: None,
                lan_lobby: None,
                owner_client_id: 5,
            },
        ];

        let picked = pick_quickmatch_candidate(&rooms, "lobby", &[]).map(|r| r.room_name.as_str());
        assert_eq!(picked, Some("lobby-B"));

        let excl = vec!["lobby-B".to_string()];
        let picked2 =
            pick_quickmatch_candidate(&rooms, "lobby", &excl).map(|r| r.room_name.as_str());
        assert_eq!(picked2, Some("lobby-A"));
    }

    #[test]
    fn from_lan_lobby_prefers_live_members_over_stale_attr() {
        let peer_a = PeerId([1; 16]);
        let peer_b = PeerId([2; 16]);
        let cid_a = client_id_of(peer_a);
        let cid_b = client_id_of(peer_b);

        let mut lobby = Lobby::new(ROOM_NS);
        lobby.id = "lan-1".into();
        lobby.owner = peer_a;
        lobby.max_members = 4;
        lobby.members.push(peerparty_core::Member {
            id: peer_a,
            attrs: Vec::new(),
        });
        lobby.attrs = vec![
            pub_attr("nc_room_name", "coop-1"),
            pub_attr("nc_capacity", "4"),
            pub_attr("nc_members", &format!("[{cid_a},{cid_b}]")),
        ];

        let rec = RoomRec::from_lan_lobby(&lobby).expect("valid room");
        assert_eq!(rec.members, vec![cid_a]);
        assert!(!rec.members.contains(&cid_b));
    }

    #[test]
    fn prune_stale_remote_rooms_drops_vanished_non_owned_only() {
        let mut rooms = HashMap::new();
        let make = |name: &str, lan_id: Option<&str>| RoomRec {
            room_name: name.into(),
            region: "us-east".into(),
            app_key: String::new(),
            quickmatch_group: String::new(),
            quickmatch_code: String::new(),
            capacity: 4,
            created_at: 1,
            members: vec![1],
            lan_id: lan_id.map(String::from),
            lan_lobby: None,
            owner_client_id: 1,
        };
        rooms.insert("owned".into(), make("owned", Some("id-owned")));
        rooms.insert("live-remote".into(), make("live-remote", Some("id-live")));
        rooms.insert("dead-remote".into(), make("dead-remote", Some("id-dead")));
        rooms.insert("local-only".into(), make("local-only", None));

        let live: HashSet<String> = ["id-live".to_string()].into_iter().collect();
        prune_stale_remote_rooms(&mut rooms, &live, |id| id == "id-owned");

        assert!(rooms.contains_key("owned"));
        assert!(rooms.contains_key("live-remote"));
        assert!(rooms.contains_key("local-only"));
        assert!(!rooms.contains_key("dead-remote"));
    }

    #[test]
    fn insert_room_evicts_oldest_in_fifo_order() {
        let mut st = RoomState::default();
        let make = |name: &str| RoomRec {
            room_name: name.into(),
            region: "us".into(),
            app_key: "app".into(),
            quickmatch_group: String::new(),
            quickmatch_code: String::new(),
            capacity: 4,
            created_at: 1,
            members: vec![1],
            lan_id: None,
            lan_lobby: None,
            owner_client_id: 1,
        };
        for i in 0..MAX_ROOMS {
            st.insert_room(make(&format!("room-{i}")));
        }
        st.insert_room(make("room-overflow"));
        assert_eq!(st.rooms.len(), MAX_ROOMS);
        assert!(!st.rooms.contains_key("room-0"));
        assert!(st.rooms.contains_key("room-1"));
        assert!(st.rooms.contains_key("room-overflow"));
    }

    #[test]
    fn remove_room_if_unchanged_preserves_rejoined_or_replaced_room() {
        let make = |lan_id: Option<&str>, created_at: u64, members: Vec<i32>| RoomRec {
            room_name: "coop".into(),
            region: "us".into(),
            app_key: "app".into(),
            quickmatch_group: String::new(),
            quickmatch_code: String::new(),
            capacity: 4,
            created_at,
            members,
            lan_id: lan_id.map(String::from),
            lan_lobby: None,
            owner_client_id: 2,
        };

        // Concurrently re-joined by local_cid (1) -> must NOT remove.
        let mut st = RoomState::default();
        st.insert_room(make(Some("lan-1"), 10, vec![2, 1]));
        assert!(!remove_room_if_unchanged(
            &mut st,
            "coop",
            &Some("lan-1".into()),
            10,
            1
        ));
        assert!(st.rooms.contains_key("coop"));

        // Concurrently replaced with a new room instance -> must NOT remove.
        let mut st = RoomState::default();
        st.insert_room(make(Some("lan-2"), 20, vec![2]));
        assert!(!remove_room_if_unchanged(
            &mut st,
            "coop",
            &Some("lan-1".into()),
            10,
            1
        ));
        assert!(st.rooms.contains_key("coop"));

        // Unchanged and local_cid still absent -> removed.
        let mut st = RoomState::default();
        st.insert_room(make(Some("lan-1"), 10, vec![2]));
        assert!(remove_room_if_unchanged(
            &mut st,
            "coop",
            &Some("lan-1".into()),
            10,
            1
        ));
        assert!(!st.rooms.contains_key("coop"));
    }

    #[test]
    fn select_region_matches_case_insensitively_and_trims() {
        assert_eq!(
            select_region(&[
                "  UNKNOWN ".into(),
                " EUROPE-WEST ".into(),
                "us-east".into()
            ]),
            "europe-west"
        );
        assert_eq!(select_region(&["unknown".into()]), "us-east");
        assert_eq!(select_region(&[]), "us-east");
    }
}
