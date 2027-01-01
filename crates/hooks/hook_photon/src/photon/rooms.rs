//! Local and hosted Photon room tracking and peer address resolution.

use std::net::SocketAddr;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use super::lock_sdk;

/// Whether `name` looks like a Photon Voice secondary room rather than the primary
/// gameplay room.
pub(super) fn is_voice_room(name: &str) -> bool {
    let b = name.as_bytes();
    b.last_chunk::<7>()
        .is_some_and(|s| s.eq_ignore_ascii_case(b"_voice_"))
        || b.last_chunk::<6>()
            .is_some_and(|s| s.eq_ignore_ascii_case(b"_voice"))
}

/// The active rooms this PC's own game is in on PeerParty's Photon servers, as
/// `(app_id, room_name, actor_nr)` triples. Photon has no invites: the overlay says how
/// players join it instead.
static LOCAL_ROOMS: Mutex<Vec<(String, String, i32)>> =
    Mutex::new("photon.local_rooms", Vec::new());

/// Picks the room to surface from `LOCAL_ROOMS`: prefer the most recently joined
/// non-voice room so a Photon Voice secondary room doesn't clobber the gameplay room.
pub(super) fn pick_local_room(rooms: &[(String, String, i32)]) -> Option<String> {
    rooms
        .iter()
        .rev()
        .find(|(_, r, _)| !is_voice_room(r))
        .or_else(|| rooms.last())
        .map(|(_, r, _)| r.clone())
}

/// The room this PC's game is in on PeerParty's Photon servers, if any.
pub fn local_room() -> Option<String> {
    let rooms = lock_sdk(&LOCAL_ROOMS, "photon.local_rooms");
    pick_local_room(&rooms)
}

/// Whether a client is this PC's own game: from loopback, and not another PC's
/// traffic the forwarder delivers from there or another split-screen copy's virtual LAN
/// backing address.
pub(crate) fn from_this_pc(addr: SocketAddr) -> bool {
    addr.ip().is_loopback()
        && crate::net::ipfwd::forwarded_peer(addr).is_none()
        && crate::net::vlan::other_slot_peer_for_backing(addr.ip()).is_none()
}

/// A client from this PC (loopback) joined `(app_id, room)` as actor `nr` (server.rs).
pub(crate) fn joined_locally(app_id: &str, room: &str, nr: i32) {
    let mut rooms = lock_sdk(&LOCAL_ROOMS, "photon.local_rooms");
    rooms.retain(|(app, name, actor)| !(app == app_id && name == room && *actor == nr));
    rooms.push((app_id.to_string(), room.to_string(), nr));
}

/// Actor `nr` left `(app_id, room)` (server.rs): remove only that entry so leaving a
/// secondary (e.g. voice) room—even one sharing the same room name under another
/// AppId—does not wipe the active gameplay room.
pub(crate) fn left(app_id: &str, room: &str, nr: i32) {
    let mut rooms = lock_sdk(&LOCAL_ROOMS, "photon.local_rooms");
    rooms.retain(|(app, name, actor)| !(app == app_id && name == room && *actor == nr));
}

/// A room with players on this PC's Photon servers: where its players connect from.
#[derive(Clone)]
pub(super) struct RoomSnap {
    pub(super) app_id: String,
    pub(super) code: String,
    pub(super) addrs: Vec<SocketAddr>,
    pub(super) max: u8,
}

static ROOMS: Mutex<Vec<RoomSnap>> = Mutex::new("photon.rooms", Vec::new());

/// The presence key that tells the other copies who is in the room we host
/// (`code|max|peer,peer`), so a player who joined from another PC sees its room too.
const ROOM_PRESENCE: &str = "photon_room";

/// A room the player is in, on whichever PC hosts Photon.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomView {
    /// Room code or name.
    pub code: String,
    /// 0 = no limit.
    pub max: u32,
    /// Peer currently hosting the room.
    pub host: PeerId,
    /// Peers currently in the room.
    pub members: Vec<PeerId>,
}

/// The player behind a client address on our servers: this PC (loopback), another
/// split-screen copy's virtual LAN backing address, an internet player (through the
/// forwarder), or a LAN peer by its address.
pub(super) fn peer_at(lan: &peerparty_core::Lan, addr: SocketAddr) -> Option<PeerId> {
    // First: the forwarder's deliveries and other split-screen slots come from loopback too.
    if let Some(p) = crate::net::ipfwd::forwarded_peer(addr) {
        return Some(p);
    }
    if let Some(p) = crate::net::vlan::other_slot_peer_for_backing(addr.ip()) {
        return Some(p);
    }
    if addr.ip().is_loopback() {
        return Some(lan.me());
    }
    lan.peers()
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| lan.peer_has_ip(*p, addr.ip()))
}

/// Who is in a room of ours now (server.rs). Empty `addrs`: the room is gone.
pub(crate) fn room_changed(app_id: &str, code: &str, addrs: Vec<SocketAddr>, max: u8) {
    {
        let mut r = lock_sdk(&ROOMS, "photon.rooms");
        r.retain(|x| !(x.app_id == app_id && x.code == code));
        if !addrs.is_empty() {
            r.push(RoomSnap {
                app_id: app_id.to_string(),
                code: code.to_string(),
                addrs,
                max,
            });
        }
    }
    publish_room();
}

fn members_of(lan: &peerparty_core::Lan, r: &RoomSnap) -> Vec<PeerId> {
    let mut m: Vec<PeerId> = Vec::new();
    for a in &r.addrs {
        if let Some(p) = peer_at(lan, *a)
            && !m.contains(&p)
        {
            m.push(p);
        }
    }
    m
}

/// Picks the room to show/publish: prefer a non-voice room with `me` in it, then any
/// non-voice room, and only fall back to a voice room when no non-voice room exists.
pub(super) fn select_hosted_room(
    all: &[(RoomSnap, Vec<PeerId>)],
    me: PeerId,
) -> Option<(RoomSnap, Vec<PeerId>)> {
    all.iter()
        .find(|(r, m)| !is_voice_room(&r.code) && m.contains(&me))
        .or_else(|| all.iter().find(|(r, _)| !is_voice_room(&r.code)))
        .or_else(|| all.iter().find(|(_, m)| m.contains(&me)))
        .or_else(|| all.first())
        .cloned()
}

/// The room to show: ours with this PC's game in it, else any of ours.
fn hosted_room(lan: &peerparty_core::Lan) -> Option<(RoomSnap, Vec<PeerId>)> {
    let rooms = lock_sdk(&ROOMS, "photon.rooms").clone();
    let all: Vec<(RoomSnap, Vec<PeerId>)> = rooms
        .into_iter()
        .map(|r| {
            let m = members_of(lan, &r);
            (r, m)
        })
        .collect();
    select_hosted_room(&all, lan.me())
}

fn publish_room() {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let text = hosted_room(lan).map(|(r, m)| {
        let ids: Vec<String> = m.iter().map(|p| p.hex()).collect();
        format!("{}|{}|{}", r.code, r.max, ids.join(","))
    });
    crate::net::set_presence(
        "photon_room",
        text.map(|t| vec![(ROOM_PRESENCE.to_string(), t)])
            .unwrap_or_default(),
    );
}

/// The Photon room this PC's game is in, if it is in one: hosted here, or on the
/// PC that hosts (which says who is in its room). Never starts the LAN.
pub fn room_view() -> Option<RoomView> {
    let lan = crate::net::lan_if_started()?;
    let me = lan.me();
    if let Some((r, members)) = hosted_room(lan)
        && members.contains(&me)
    {
        return Some(RoomView {
            code: r.code,
            max: r.max as u32,
            host: me,
            members,
        });
    }
    for (peer, _) in lan.peers() {
        let Some(v) = lan.presence_value(peer, ROOM_PRESENCE) else {
            continue;
        };
        let mut it = v.splitn(3, '|');
        let (Some(code), Some(max), Some(ids)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let members: Vec<PeerId> = ids.split(',').filter_map(PeerId::from_hex).collect();
        if members.contains(&me) {
            return Some(RoomView {
                code: code.to_string(),
                max: max.parse().unwrap_or(0),
                host: peer,
                members,
            });
        }
    }
    None
}
