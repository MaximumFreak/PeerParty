//! Local disk-backed entities, global entities, leaderboards, statistics, files,
//! and safe cloud-script stubs for the brainCloud LAN stand-in.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::{
    REASON_FORBIDDEN, REASON_NOT_FOUND, err_response, local_profile_id, now_ms, ok_response,
};
use super::errors::{MAX_DISK_BYTES, StoragePersistError};

mod entities;
mod leaderboards;

const MAX_ENTITIES: usize = 512;
const MAX_GLOBAL_ENTITIES: usize = 512;
const MAX_LEADERBOARDS: usize = 64;
const MAX_SCORES_PER_LB: usize = 128;
const MAX_STATS: usize = 256;
const MAX_ENTITY_BYTES: usize = 64 * 1024;

#[derive(Clone)]
struct StoredEntity {
    entity_id: String,
    entity_type: String,
    indexed_id: String,
    owner_id: String,
    version: i64,
    data: Json,
    acl: Json,
    created_at: i64,
    updated_at: i64,
}

#[derive(Clone)]
struct ScoreEntry {
    player_id: String,
    name: String,
    score: i64,
    data: Json,
    created_at: i64,
    updated_at: i64,
}

#[derive(Clone, Default)]
struct StorageState {
    loaded: bool,
    rev: u64,
    entities: HashMap<String, StoredEntity>,
    global_entities: HashMap<String, StoredEntity>,
    leaderboards: HashMap<String, Vec<ScoreEntry>>,
    player_stats: HashMap<String, i64>,
    global_stats: HashMap<String, i64>,
}

fn state() -> &'static Mutex<StorageState> {
    static STATE: OnceLock<Mutex<StorageState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("braincloud.storage", StorageState::default()))
}

fn disk_lock() -> &'static Mutex<u64> {
    static LOCK: OnceLock<Mutex<u64>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new("braincloud.storage.disk", 0))
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn disk_path() -> PathBuf {
    super::config::storage_dir().join("storage.json")
}

fn load_from_disk() -> StorageState {
    let mut loaded = StorageState {
        loaded: true,
        rev: 0,
        ..StorageState::default()
    };
    let path = disk_path();
    let Ok(text) = crate::util::local_store::read_to_string_bounded(&path, MAX_DISK_BYTES as u64)
    else {
        return loaded;
    };
    let Some(root) = Json::parse(&text) else {
        return loaded;
    };

    for item in root.get("entities").as_arr().iter().take(MAX_ENTITIES) {
        if let Some(ent) = parse_entity(item) {
            loaded.entities.insert(ent.entity_id.clone(), ent);
        }
    }
    for item in root
        .get("globalEntities")
        .as_arr()
        .iter()
        .take(MAX_GLOBAL_ENTITIES)
    {
        if let Some(ent) = parse_entity(item) {
            loaded.global_entities.insert(ent.entity_id.clone(), ent);
        }
    }
    if let Json::Obj(stats) = root.get("playerStats") {
        for (k, v) in stats.iter().take(MAX_STATS) {
            if let Some(n) = v.as_i64() {
                loaded.player_stats.insert(k.clone(), n);
            }
        }
    }
    if let Json::Obj(stats) = root.get("globalStats") {
        for (k, v) in stats.iter().take(MAX_STATS) {
            if let Some(n) = v.as_i64() {
                loaded.global_stats.insert(k.clone(), n);
            }
        }
    }
    if let Json::Obj(boards) = root.get("leaderboards") {
        for (lb_id, entries) in boards.iter().take(MAX_LEADERBOARDS) {
            let mut list = Vec::new();
            for item in entries.as_arr().iter().take(MAX_SCORES_PER_LB) {
                if let Some(pid) = item.get_str("playerId") {
                    list.push(ScoreEntry {
                        player_id: pid.to_string(),
                        name: item.get_str("name").unwrap_or("Player").to_string(),
                        score: item.get("score").as_i64().unwrap_or(0),
                        data: item.get("data").clone(),
                        created_at: item.get("createdAt").as_i64().unwrap_or_else(now_ms),
                        updated_at: item.get("updatedAt").as_i64().unwrap_or_else(now_ms),
                    });
                }
            }
            list.sort_by_key(|a| std::cmp::Reverse(a.score));
            loaded.leaderboards.insert(lb_id.clone(), list);
        }
    }
    loaded
}

fn lock_loaded() -> crate::sys::lock_order::OrderedGuard<
    peerparty_core::sync::traced::MutexGuard<'static, StorageState>,
> {
    let needs_load = {
        let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.storage");
        !st.loaded
    };
    let loaded = needs_load.then(load_from_disk);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.storage");
    if !st.loaded {
        *st = loaded.unwrap_or_else(|| StorageState {
            loaded: true,
            ..StorageState::default()
        });
    }
    st
}

fn persist_snapshot(rev: u64, snapshot: String) -> Result<(), StoragePersistError> {
    if snapshot.len() > MAX_DISK_BYTES {
        let err = StoragePersistError::TooLarge(snapshot.len());
        peerparty_hook_rt::log!("braincloud storage: {err}");
        return Err(err);
    }
    let path = disk_path();
    crate::util::local_store::write_json_rev_atomic(
        &path,
        disk_lock(),
        "braincloud.storage.disk",
        rev,
        snapshot.as_bytes(),
        MAX_DISK_BYTES as u64,
    )
    .map(|_| ())
    .map_err(|e| {
        let err = StoragePersistError::Write(e);
        peerparty_hook_rt::log!("braincloud storage: {err}");
        err
    })
}

fn serialize_state(st: &StorageState) -> String {
    let entities: Vec<Json> = st.entities.values().map(entity_to_json).collect();
    let global_entities: Vec<Json> = st.global_entities.values().map(entity_to_json).collect();
    let p_stats: Vec<(String, Json)> = st
        .player_stats
        .iter()
        .map(|(k, v)| (k.clone(), Json::int(*v)))
        .collect();
    let g_stats: Vec<(String, Json)> = st
        .global_stats
        .iter()
        .map(|(k, v)| (k.clone(), Json::int(*v)))
        .collect();
    let lbs: Vec<(String, Json)> = st
        .leaderboards
        .iter()
        .map(|(k, entries)| {
            let arr = entries
                .iter()
                .map(|e| {
                    Json::obj(vec![
                        ("playerId", Json::str(&e.player_id)),
                        ("name", Json::str(&e.name)),
                        ("score", Json::int(e.score)),
                        ("data", e.data.clone()),
                        ("createdAt", Json::int(e.created_at)),
                        ("updatedAt", Json::int(e.updated_at)),
                    ])
                })
                .collect();
            (k.clone(), Json::Arr(arr))
        })
        .collect();

    Json::obj(vec![
        ("entities", Json::Arr(entities)),
        ("globalEntities", Json::Arr(global_entities)),
        ("playerStats", Json::Obj(p_stats)),
        ("globalStats", Json::Obj(g_stats)),
        ("leaderboards", Json::Obj(lbs)),
    ])
    .to_string()
}

fn parse_entity(j: &Json) -> Option<StoredEntity> {
    let entity_id = j.get_str("entityId")?.to_string();
    let entity_type = j.get_str("entityType").unwrap_or("default").to_string();
    let indexed_id = j.get_str("entityIndexedId").unwrap_or("").to_string();
    let owner_id = j
        .get_str("ownerId")
        .map(String::from)
        .unwrap_or_else(local_profile_id);
    let version = j.get("version").as_i64().unwrap_or(1);
    let created_at = j.get("createdAt").as_i64().unwrap_or_else(now_ms);
    let updated_at = j.get("updatedAt").as_i64().unwrap_or(created_at);
    Some(StoredEntity {
        entity_id,
        entity_type,
        indexed_id,
        owner_id,
        version,
        data: j.get("data").clone(),
        acl: j.get("acl").clone(),
        created_at,
        updated_at,
    })
}

fn entity_to_json(e: &StoredEntity) -> Json {
    Json::obj(vec![
        ("entityId", Json::str(&e.entity_id)),
        ("entityType", Json::str(&e.entity_type)),
        ("entityIndexedId", Json::str(&e.indexed_id)),
        ("ownerId", Json::str(&e.owner_id)),
        ("version", Json::int(e.version)),
        ("data", e.data.clone()),
        ("acl", e.acl.clone()),
        ("createdAt", Json::int(e.created_at)),
        ("updatedAt", Json::int(e.updated_at)),
    ])
}

/// Dispatches `entity`, `globalEntity`, `leaderboard`, `socialLeaderboard`,
/// `playerStatistics`, `globalStatistics`, `playerStatisticsEvent`, `file`,
/// `globalFileV3`, `userItems` (read-only), and `script` services.
pub fn handle_message(service: &str, operation: &str, data: &Json) -> Json {
    let op = operation.trim().to_ascii_uppercase();
    match service.trim() {
        "entity" => entities::handle_entity(&op, data, false),
        "globalEntity" => entities::handle_entity(&op, data, true),
        "leaderboard" | "socialLeaderboard" => leaderboards::handle_leaderboard(&op, data),
        "playerStatistics" => leaderboards::handle_stats(&op, data, false),
        "globalStatistics" => leaderboards::handle_stats(&op, data, true),
        "playerStatisticsEvent" => ok_response(Json::obj(vec![
            ("statistics", Json::obj(vec![])),
            ("rewards", Json::obj(vec![])),
        ])),
        "file" | "globalFileV3" => handle_files(&op),
        "userItems" => ok_response(Json::obj(vec![
            ("items", Json::obj(vec![])),
            (
                "results",
                Json::obj(vec![
                    ("count", Json::int(0)),
                    ("page", Json::int(1)),
                    ("items", Json::Arr(Vec::new())),
                    ("moreAfter", Json::Bool(false)),
                    ("moreBefore", Json::Bool(false)),
                ]),
            ),
        ])),
        "script" => handle_script(&op, data),
        _ => err_response(404, REASON_NOT_FOUND, "unsupported storage service"),
    }
}

fn handle_files(op: &str) -> Json {
    match op {
        "LIST_USER_FILES" | "GET_GLOBAL_FILE_LIST" => {
            ok_response(Json::obj(vec![("fileList", Json::Arr(Vec::new()))]))
        }
        "GET_CDN_URL" | "GET_FILE_INFO" | "GET_FILE_INFO_SIMPLE" => {
            err_response(404, REASON_NOT_FOUND, "file not found")
        }
        "DELETE_USER_FILE" | "DELETE_USER_FILES" => ok_response(Json::obj(vec![])),
        _ => err_response(404, REASON_NOT_FOUND, "unsupported file operation"),
    }
}

fn handle_script(op: &str, data: &Json) -> Json {
    let script_name = data
        .get_str("scriptName")
        .unwrap_or("")
        .to_ascii_lowercase();
    const REFUSED_SCRIPTS: &[&str] = &[
        "purchase",
        "store",
        "billing",
        "currency",
        "wallet",
        "entitlement",
        "redeem",
        "grant",
        "admin",
        "iap",
        "receipt",
        "promo",
        "redemption",
        "catalog",
        "sales",
        "credit",
        "debit",
        "award",
    ];
    if REFUSED_SCRIPTS.iter().any(|s| script_name.contains(s)) {
        return err_response(
            403,
            REASON_FORBIDDEN,
            "commerce, currency, entitlement, and admin scripts are disabled in local LAN play",
        );
    }
    match op {
        "RUN" | "RUN_SCRIPT" | "RUN_PARENT_SCRIPT" | "RUN_PEER_SCRIPT" => {
            ok_response(Json::obj(vec![
                ("response", Json::obj(vec![])),
                ("success", Json::Bool(true)),
            ]))
        }
        _ => err_response(404, REASON_NOT_FOUND, "unsupported script operation"),
    }
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
