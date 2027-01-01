//! Xbox Live Multiplayer Activity (`multiplayeractivity.xboxlive.com`) on LAN presence.
//!
//! Modern GDK titles publish a lightweight joinable activity (`connectionString`,
//! `joinRestriction`, `maxPlayers`, `currentPlayers`, `groupId`, `platform`) instead of
//! full MPSD sessions, query their friends' activities, and send invites through MPA.
//!
//! Each copy publishes its own activity in PeerParty LAN presence under
//! `peerparty:xbl_mpa` so every LAN peer can answer `POST /titles/{titleId}/activities/query`
//! immediately without extra round-trips. `POST /titles/{titleId}/invites` delivers a
//! PeerParty invite carrying the connection string to each targeted LAN peer.
//!
//! Wire format: XSAPI MultiplayerActivity (`github.com/microsoft/xbox-live-api`, MIT;
//! `Source/Services/MultiplayerActivity/multiplayer_activity_service.cpp` and
//! `multiplayer_activity_info.cpp`).

use peerparty_core::sync::traced::Mutex;
use std::collections::HashMap;

use crate::log;
use crate::net;
use crate::util::json::Json;

const MPA_PRESENCE_KEY: &str = "peerparty:xbl_mpa";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Activity {
    pub title_id: u32,
    pub connection_string: String,
    pub join_restriction: String,
    pub max_players: u64,
    pub current_players: u64,
    pub group_id: String,
    pub platform: String,
    pub sequence_number: u64,
}

impl Activity {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("titleId", Json::u64(u64::from(self.title_id))),
            (
                "connectionString",
                Json::str(self.connection_string.clone()),
            ),
            ("joinRestriction", Json::str(self.join_restriction.clone())),
            ("maxPlayers", Json::u64(self.max_players)),
            ("currentPlayers", Json::u64(self.current_players)),
            ("groupId", Json::str(self.group_id.clone())),
            ("platform", Json::str(self.platform.clone())),
            ("sequenceNumber", Json::u64(self.sequence_number)),
        ])
    }

    fn from_json(j: &Json, fallback_title_id: u32) -> Option<Self> {
        let connection_string = j.get("connectionString").as_str()?.to_string();
        let title_id = j
            .get("titleId")
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(fallback_title_id);
        let join_restriction = j
            .get("joinRestriction")
            .as_str()
            .unwrap_or("public")
            .to_string();
        let max_players = j.get("maxPlayers").as_u64().unwrap_or(0);
        let current_players = j.get("currentPlayers").as_u64().unwrap_or(0);
        let group_id = j.get("groupId").as_str().unwrap_or_default().to_string();
        let platform = j
            .get("platform")
            .as_str()
            .unwrap_or("WindowsOneCore")
            .to_string();
        let sequence_number = j
            .get("sequenceNumber")
            .as_u64()
            .or_else(|| {
                j.get("sequenceNumber")
                    .as_str()
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .unwrap_or(0);
        Some(Self {
            title_id,
            connection_string,
            join_restriction,
            max_players,
            current_players,
            group_id,
            platform,
            sequence_number,
        })
    }
}

type LocalActivities = (
    HashMap<(u32, u64), Activity>,
    std::collections::VecDeque<(u32, u64)>,
);

/// Per-instance Multiplayer Activity cache (keyed by `(title_id, xuid)`).
pub(crate) struct MpaState {
    local: Mutex<LocalActivities>,
}

/// Maximum cached local multiplayer activity entries.
const MAX_MPA_ACTIVITIES: usize = 256;

impl MpaState {
    pub(crate) fn new() -> Self {
        Self {
            local: Mutex::new(
                "xboxlive.mpa.local",
                (HashMap::new(), std::collections::VecDeque::new()),
            ),
        }
    }

    pub(crate) fn set(&self, xuid: u64, activity: Activity) {
        let mut guard = super::lock_sdk(&self.local, "xboxlive.mpa.local");
        let (local, order) = &mut *guard;
        let key = (activity.title_id, xuid);
        crate::util::baas::bounded_fifo_insert(
            local,
            order,
            key,
            activity,
            MAX_MPA_ACTIVITIES,
            true,
        );
    }

    #[cfg(test)]
    pub(crate) fn clear(&self, title_id: u32, xuid: u64) {
        let mut guard = super::lock_sdk(&self.local, "xboxlive.mpa.local");
        guard.0.remove(&(title_id, xuid));
        guard.1.retain(|k| *k != (title_id, xuid));
    }

    pub(crate) fn clear_and_remaining(&self, title_id: u32, xuid: u64) -> Option<Activity> {
        let mut guard = super::lock_sdk(&self.local, "xboxlive.mpa.local");
        guard.0.remove(&(title_id, xuid));
        guard.1.retain(|k| *k != (title_id, xuid));
        guard
            .0
            .values()
            .max_by_key(|a| (a.sequence_number, a.title_id))
            .cloned()
    }

    pub(crate) fn get(&self, title_id: u32, xuid: u64) -> Option<Activity> {
        super::lock_sdk(&self.local, "xboxlive.mpa.local")
            .0
            .get(&(title_id, xuid))
            .cloned()
    }
}

fn parse_title_id(seg: &str) -> Option<u32> {
    if let Some(hex) = seg.strip_prefix("0x").or_else(|| seg.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        seg.parse().ok()
    }
}

pub(crate) fn parse_user_id(seg: &str) -> Option<u64> {
    super::api::parse_xuid(seg).or_else(|| seg.parse().ok())
}

pub(crate) fn json_xuid(j: &Json) -> Option<u64> {
    j.as_str().and_then(parse_user_id).or_else(|| j.as_u64())
}

fn xuids_from_body(v: &Json) -> Vec<u64> {
    v.as_arr().iter().filter_map(json_xuid).collect()
}

fn lan_activity(title_id: u32, xuid: u64) -> Option<Activity> {
    if let Some(local) = super::state().mpa.get(title_id, xuid) {
        return Some(local);
    }
    let lan = net::lan()?;
    let peer = super::peer_of(xuid)?;
    let raw = lan.presence_value(peer, MPA_PRESENCE_KEY)?;
    let j = Json::parse(&raw)?;
    let act = Activity::from_json(&j, title_id)?;
    (act.title_id == title_id).then_some(act)
}

/// Answers one request to `multiplayeractivity.xboxlive.com`.
pub fn handle(method: &str, path_and_query: &str, body: &Json) -> (u16, String) {
    let path = path_and_query.split('?').next().unwrap_or_default();
    let mut buf = [""; 5];
    let Some(segs) = super::split_route(path, &mut buf) else {
        return (404, String::new());
    };
    let get = method.eq_ignore_ascii_case("GET");
    let put = method.eq_ignore_ascii_case("PUT");
    let post = method.eq_ignore_ascii_case("POST");
    let delete = method.eq_ignore_ascii_case("DELETE");

    match segs {
        // GET /titles/{titleId}/users/{xuid}/activities
        ["titles", title_seg, "users", user_seg, "activities"] if get => {
            let Some(title_id) = parse_title_id(title_seg) else {
                return (400, String::new());
            };
            let Some(xuid) = parse_user_id(user_seg) else {
                return (400, String::new());
            };
            match lan_activity(title_id, xuid) {
                Some(act) => (200, act.to_json().to_string()),
                None => (404, String::new()),
            }
        }
        // PUT /titles/{titleId}/users/{xuid}/activities
        ["titles", title_seg, "users", user_seg, "activities"] if put => {
            let Some(title_id) = parse_title_id(title_seg) else {
                return (400, String::new());
            };
            let Some(xuid) = parse_user_id(user_seg) else {
                return (400, String::new());
            };
            let Some(act) = Activity::from_json(body, title_id) else {
                return (400, String::new());
            };
            let encoded = act.to_json().to_string();
            super::state().mpa.set(xuid, act);
            net::set_presence("xboxlive.mpa", vec![(MPA_PRESENCE_KEY.into(), encoded)]);
            log!("xboxlive mpa: set activity for xuid {xuid} title {title_id}");
            (200, String::new())
        }
        // DELETE /titles/{titleId}/users/{xuid}/activities
        ["titles", title_seg, "users", user_seg, "activities"] if delete => {
            let Some(title_id) = parse_title_id(title_seg) else {
                return (400, String::new());
            };
            let Some(xuid) = parse_user_id(user_seg) else {
                return (400, String::new());
            };
            let entries = super::state()
                .mpa
                .clear_and_remaining(title_id, xuid)
                .map(|act| vec![(MPA_PRESENCE_KEY.into(), act.to_json().to_string())])
                .unwrap_or_default();
            net::set_presence("xboxlive.mpa", entries);
            log!("xboxlive mpa: cleared activity for xuid {xuid} title {title_id}");
            (204, String::new())
        }
        // POST /titles/{titleId}/activities/query {"users":["<xuid>",...]}
        ["titles", title_seg, "activities", "query"] if post => {
            let Some(title_id) = parse_title_id(title_seg) else {
                return (400, String::new());
            };
            let requested = xuids_from_body(body.get("users"));
            let out = query_activities(title_id, &requested, lan_activity);
            (200, out.to_string())
        }
        // POST /titles/{titleId}/invites {"invitedUsers":["..."],"connectionString":"..."}
        ["titles", _, "invites"] if post => {
            let invited = xuids_from_body(body.get("invitedUsers"));
            let conn = body
                .get("connectionString")
                .as_str()
                .unwrap_or_default()
                .to_string();
            let mut sent = 0usize;
            for xuid in invited {
                if let Some(peer) = super::peer_of(xuid) {
                    sent += crate::invite::send(Some(peer), &conn);
                }
            }
            log!("xboxlive mpa: sent {sent} invite(s)");
            (200, String::new())
        }
        // POST /titles/{titleId}/recentplayers
        ["titles", _, "recentplayers"] if post => (200, String::new()),
        _ => (404, String::new()),
    }
}

fn query_activities(
    title_id: u32,
    requested: &[u64],
    lookup: impl Fn(u32, u64) -> Option<Activity>,
) -> Json {
    let user_activities: Vec<Json> = requested
        .iter()
        .filter_map(|&xuid| {
            let act = lookup(title_id, xuid)?;
            Some(Json::obj(vec![
                ("userId", Json::str(xuid.to_string())),
                ("activities", Json::Arr(vec![act.to_json()])),
            ]))
        })
        .collect();
    Json::obj(vec![("userActivities", Json::Arr(user_activities))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_round_trips_and_formats_for_xsapi() {
        let body = Json::parse(
            r#"{
                "sequenceNumber": 3,
                "connectionString": "join://host-1",
                "joinRestriction": "followed",
                "maxPlayers": 4,
                "currentPlayers": 2,
                "groupId": "grp-abc",
                "platform": "WindowsOneCore"
            }"#,
        )
        .unwrap();
        let act = Activity::from_json(&body, 305419896).unwrap();
        assert_eq!(act.title_id, 305419896);
        assert_eq!(act.connection_string, "join://host-1");
        assert_eq!(act.max_players, 4);
        assert_eq!(act.current_players, 2);

        let state = MpaState::new();
        state.set(2533274800000001, act);
        let res = query_activities(305419896, &[2533274800000001, 2533274800000099], |t, x| {
            state.get(t, x)
        });
        let users = res.get("userActivities").as_arr();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].get("userId").as_str(), Some("2533274800000001"));
        let acts = users[0].get("activities").as_arr();
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].get("titleId").as_u64(), Some(305419896));
        assert_eq!(
            acts[0].get("connectionString").as_str(),
            Some("join://host-1")
        );
        assert_eq!(acts[0].get("groupId").as_str(), Some("grp-abc"));
        assert_eq!(acts[0].get("maxPlayers").as_u64(), Some(4));

        state.clear(305419896, 2533274800000001);
        assert!(state.get(305419896, 2533274800000001).is_none());

        // Official MPA SetActivityRequest sends sequenceNumber as a stringified u64.
        let str_seq =
            Json::parse(r#"{"sequenceNumber":"1734512345","connectionString":"join://host-2"}"#)
                .unwrap();
        let act2 = Activity::from_json(&str_seq, 305419896).unwrap();
        assert_eq!(act2.sequence_number, 1734512345);
    }

    #[test]
    fn parses_decimal_and_hex_title_ids() {
        assert_eq!(parse_title_id("305419896"), Some(0x12345678));
        assert_eq!(parse_title_id("0x12345678"), Some(0x12345678));
        assert_eq!(parse_user_id("2533274800000001"), Some(2533274800000001));
        assert_eq!(
            parse_user_id("xuid(2533274800000001)"),
            Some(2533274800000001)
        );
    }

    #[test]
    fn clear_and_remaining_preserves_other_title_activities() {
        let state = MpaState::new();
        let xuid = 2533274800000001;
        let a1 = Activity {
            title_id: 100,
            connection_string: "join://t1".into(),
            join_restriction: "public".into(),
            max_players: 4,
            current_players: 1,
            group_id: "g1".into(),
            platform: "WindowsOneCore".into(),
            sequence_number: 1,
        };
        let a2 = Activity {
            title_id: 200,
            connection_string: "join://t2".into(),
            join_restriction: "public".into(),
            max_players: 4,
            current_players: 1,
            group_id: "g2".into(),
            platform: "WindowsOneCore".into(),
            sequence_number: 2,
        };
        state.set(xuid, a1.clone());
        state.set(xuid, a2);

        let rem = state.clear_and_remaining(200, xuid);
        assert_eq!(rem, Some(a1));
        assert!(state.get(200, xuid).is_none());
        assert!(state.get(100, xuid).is_some());

        assert_eq!(state.clear_and_remaining(100, xuid), None);
    }
}
