//! GameServers and legacy matchmaker endpoints for the coherence 2.x local LAN stand-in.

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::bounded_fifo_insert;
use crate::util::encoding::uuid;
use crate::util::json::Json;

use super::super::auth::{error_json, local_identity};
use super::super::rs;
use super::{DEFAULT_REGION, MAX_ROOMS};

#[derive(Clone)]
struct GameServerRecord {
    id: String,
    region: String,
    ip: String,
    port: u16,
    status: String,
    tags: Vec<String>,
    kv: HashMap<String, String>,
}

#[derive(Default)]
struct GameServersState {
    gameservers: HashMap<String, GameServerRecord>,
    gameserver_order: VecDeque<String>,
}

impl GameServersState {
    fn insert_gameserver(&mut self, id: String, rec: GameServerRecord) {
        bounded_fifo_insert(
            &mut self.gameservers,
            &mut self.gameserver_order,
            id,
            rec,
            MAX_ROOMS,
            false,
        );
    }

    fn remove_gameserver(&mut self, id: &str) -> Option<GameServerRecord> {
        let removed = self.gameservers.remove(id);
        if removed.is_some() {
            self.gameserver_order.retain(|k| k != id);
        }
        removed
    }
}

fn gs_state() -> &'static Mutex<GameServersState> {
    static STATE: OnceLock<Mutex<GameServersState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.gameservers", GameServersState::default()))
}

fn gs_to_json(gs: &GameServerRecord) -> Json {
    Json::obj(vec![
        ("id", Json::str(&gs.id)),
        ("region", Json::str(&gs.region)),
        ("ip", Json::str(&gs.ip)),
        ("port", Json::int(i64::from(gs.port))),
        ("status", Json::str(&gs.status)),
        ("tags", Json::Arr(gs.tags.iter().map(Json::str).collect())),
        (
            "kv",
            Json::Obj(
                gs.kv
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::str(v)))
                    .collect(),
            ),
        ),
    ])
}

/// Handles `/gameservers*` endpoints.
pub fn handle_gameservers(method: &str, raw_path: &str, body: &str) -> (u16, String) {
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let mut segs = clean.split('/').filter(|s| !s.is_empty());
    let parsed = Json::parse(body);

    match (method, (segs.next(), segs.next(), segs.next(), segs.next())) {
        ("GET", (Some("gameservers"), None, None, None)) => {
            let st = lock_ordered(gs_state(), LockLevel::SdkState, "coherence.gameservers");
            let list: Vec<Json> = st.gameservers.values().map(gs_to_json).collect();
            (
                200,
                Json::obj(vec![("gameservers", Json::Arr(list))]).to_string(),
            )
        }
        ("POST", (Some("gameservers"), None | Some("match"), None, None)) => {
            let (ip, port) = rs::rs_endpoint();
            let id = uuid();
            let region = parsed
                .as_ref()
                .and_then(|o| o.get_str("region"))
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_REGION)
                .to_string();
            let rec = GameServerRecord {
                id: id.clone(),
                region,
                ip,
                port,
                status: "ready".to_string(),
                tags: Vec::new(),
                kv: HashMap::new(),
            };
            let mut st = lock_ordered(gs_state(), LockLevel::SdkState, "coherence.gameservers");
            st.insert_gameserver(id, rec.clone());
            (200, gs_to_json(&rec).to_string())
        }
        ("GET", (Some("gameservers"), Some(id), None, None)) => {
            let st = lock_ordered(gs_state(), LockLevel::SdkState, "coherence.gameservers");
            match st.gameservers.get(id) {
                Some(rec) => (200, gs_to_json(rec).to_string()),
                None => (404, error_json("ERR_NOT_FOUND", "gameserver not found")),
            }
        }
        ("PATCH" | "POST", (Some("gameservers"), Some(id), Some("status"), None)) => {
            let mut st = lock_ordered(gs_state(), LockLevel::SdkState, "coherence.gameservers");
            let Some(rec) = st.gameservers.get_mut(id) else {
                return (404, error_json("ERR_NOT_FOUND", "gameserver not found"));
            };
            if let Some(status) = parsed.as_ref().and_then(|o| o.get_str("status")) {
                rec.status = status.chars().take(64).collect();
            }
            (200, gs_to_json(rec).to_string())
        }
        ("DELETE", (Some("gameservers"), Some(id), None, None)) => {
            lock_ordered(gs_state(), LockLevel::SdkState, "coherence.gameservers")
                .remove_gameserver(id);
            (200, "{}".to_string())
        }
        _ => (
            404,
            error_json("ERR_NOT_FOUND", "gameserver route not found"),
        ),
    }
}

/// Handles legacy `POST /match` matchmaker endpoint.
pub fn handle_legacy_match() -> (u16, String) {
    let (pid, _) = local_identity();
    let resp = Json::obj(vec![
        ("match_id", Json::str(uuid())),
        ("players", Json::Arr(vec![Json::str(pid)])),
    ]);
    (200, resp.to_string())
}
