//! Local disk-backed entities, global entities, leaderboards, statistics, files,
//! and safe cloud-script stubs for the brainCloud LAN stand-in.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::{
    REASON_BAD_REQUEST, REASON_FORBIDDEN, REASON_NOT_FOUND, err_response, local_player_name,
    local_profile_id, now_ms, ok_response, truncate_utf8,
};

const MAX_ENTITIES: usize = 512;
const MAX_GLOBAL_ENTITIES: usize = 512;
const MAX_LEADERBOARDS: usize = 64;
const MAX_SCORES_PER_LB: usize = 128;
const MAX_STATS: usize = 256;
const MAX_ENTITY_BYTES: usize = 64 * 1024;
pub(super) const MAX_DISK_BYTES: usize = 2 * 1024 * 1024;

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

use super::errors::StoragePersistError;

fn persist_snapshot(rev: u64, snapshot: String) -> Result<(), StoragePersistError> {
    if snapshot.len() > MAX_DISK_BYTES {
        let err = StoragePersistError::TooLarge(snapshot.len());
        peerparty_hook_rt::log!("braincloud storage: {err}");
        return Err(err);
    }
    let mut last_rev = lock_ordered(disk_lock(), LockLevel::SdkState, "braincloud.storage.disk");
    if rev <= *last_rev {
        return Ok(());
    }
    let path = disk_path();
    crate::util::local_store::write_atomic(&path, snapshot.as_bytes()).map_err(|e| {
        let err = StoragePersistError::Write(e);
        peerparty_hook_rt::log!("braincloud storage: {err}");
        err
    })?;
    *last_rev = rev;
    Ok(())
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
        "entity" => handle_entity(&op, data, false),
        "globalEntity" => handle_entity(&op, data, true),
        "leaderboard" | "socialLeaderboard" => handle_leaderboard(&op, data),
        "playerStatistics" => handle_stats(&op, data, false),
        "globalStatistics" => handle_stats(&op, data, true),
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

fn handle_entity(op: &str, data: &Json, global: bool) -> Json {
    let mut pending: Option<(u64, String, StorageState)> = None;
    let resp = {
        let mut st = lock_loaded();
        let cap = if global {
            MAX_GLOBAL_ENTITIES
        } else {
            MAX_ENTITIES
        };
        match op {
            "CREATE_ENTITY"
            | "CREATE_ENTITY_WITH_INDEXED_ID"
            | "UPDATE_ENTITY"
            | "UPDATE_SHARED_ENTITY"
            | "UPDATE_SINGLETON" => {
                handle_entity_upsert(&mut st, op, data, global, cap, &mut pending)
            }
            "DELETE_ENTITY"
            | "DELETE_SINGLETON"
            | "INCREMENT_USER_ENTITY_DATA"
            | "INCREMENT_GLOBAL_ENTITY_DATA" => {
                handle_entity_mutate(&mut st, op, data, global, &mut pending)
            }
            _ => handle_entity_read(&st, op, data, global),
        }
    };
    if let Some((my_rev, s, prev)) = pending
        && let Err(e) = persist_snapshot(my_rev, s)
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.storage");
        if st.rev == my_rev {
            *st = prev;
        }
        return err_response(500, REASON_BAD_REQUEST, &e.to_string());
    }
    resp
}

fn handle_entity_upsert(
    st: &mut StorageState,
    op: &str,
    data: &Json,
    global: bool,
    cap: usize,
    pending: &mut Option<(u64, String, StorageState)>,
) -> Json {
    match op {
        "CREATE_ENTITY" | "CREATE_ENTITY_WITH_INDEXED_ID" => {
            let len = if global {
                st.global_entities.len()
            } else {
                st.entities.len()
            };
            if len >= cap {
                return err_response(400, REASON_BAD_REQUEST, "entity storage limit reached");
            }
            let entity_type =
                truncate_utf8(data.get_str("entityType").unwrap_or("default"), 128).to_string();
            let indexed_id =
                truncate_utf8(data.get_str("indexedId").unwrap_or(""), 128).to_string();
            let payload = data.get("data").clone();
            if payload.to_string().len() > MAX_ENTITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "entity payload too large");
            }
            let prev = st.clone();
            let id = format!("bc-{}-{}", if global { "gent" } else { "ent" }, next_id());
            let now = now_ms();
            let acl = match data.get("acl") {
                Json::Null => Json::obj(vec![("other", Json::int(0))]),
                other => other.clone(),
            };
            let ent = StoredEntity {
                entity_id: id.clone(),
                entity_type,
                indexed_id,
                owner_id: local_profile_id(),
                version: 1,
                data: payload,
                acl,
                created_at: now,
                updated_at: now,
            };
            let out = entity_to_json(&ent);
            if global {
                st.global_entities.insert(id, ent);
            } else {
                st.entities.insert(id, ent);
            }
            st.rev = st.rev.saturating_add(1);
            *pending = Some((st.rev, serialize_state(st), prev));
            ok_response(out)
        }
        "UPDATE_ENTITY" | "UPDATE_SHARED_ENTITY" => {
            let entity_id = data.get_str("entityId").unwrap_or("");
            let payload = data.get("data").clone();
            if payload.to_string().len() > MAX_ENTITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "entity payload too large");
            }
            let exists = if global {
                st.global_entities.contains_key(entity_id)
            } else {
                st.entities.contains_key(entity_id)
            };
            if !exists {
                return err_response(404, REASON_NOT_FOUND, "entity not found");
            }
            let prev = st.clone();
            let map = if global {
                &mut st.global_entities
            } else {
                &mut st.entities
            };
            let Some(ent) = map.get_mut(entity_id) else {
                return err_response(404, REASON_NOT_FOUND, "entity not found");
            };
            ent.data = payload;
            ent.version += 1;
            ent.updated_at = now_ms();
            if let Some(et) = data.get_str("entityType")
                && !et.is_empty()
            {
                ent.entity_type = truncate_utf8(et, 128).to_string();
            }
            let out = entity_to_json(ent);
            st.rev = st.rev.saturating_add(1);
            *pending = Some((st.rev, serialize_state(st), prev));
            ok_response(out)
        }
        _ => {
            let entity_type =
                truncate_utf8(data.get_str("entityType").unwrap_or("singleton"), 128).to_string();
            let payload = data.get("data").clone();
            if payload.to_string().len() > MAX_ENTITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "entity payload too large");
            }
            let (existing_id, len) = {
                let map = if global {
                    &st.global_entities
                } else {
                    &st.entities
                };
                (
                    map.values()
                        .find(|e| e.entity_type == entity_type)
                        .map(|e| e.entity_id.clone()),
                    map.len(),
                )
            };
            if existing_id.is_none() && len >= cap {
                return err_response(400, REASON_BAD_REQUEST, "entity storage limit reached");
            }
            let prev = st.clone();
            let now = now_ms();
            let map = if global {
                &mut st.global_entities
            } else {
                &mut st.entities
            };
            let out = if let Some(eid) = existing_id
                && let Some(ent) = map.get_mut(&eid)
            {
                ent.data = payload;
                ent.version += 1;
                ent.updated_at = now;
                entity_to_json(ent)
            } else {
                let id = format!("bc-singleton-{}", next_id());
                let ent = StoredEntity {
                    entity_id: id.clone(),
                    entity_type,
                    indexed_id: String::new(),
                    owner_id: local_profile_id(),
                    version: 1,
                    data: payload,
                    acl: Json::obj(vec![("other", Json::int(0))]),
                    created_at: now,
                    updated_at: now,
                };
                let j = entity_to_json(&ent);
                map.insert(id, ent);
                j
            };
            st.rev = st.rev.saturating_add(1);
            *pending = Some((st.rev, serialize_state(st), prev));
            ok_response(out)
        }
    }
}

fn handle_entity_read(st: &StorageState, op: &str, data: &Json, global: bool) -> Json {
    let map = if global {
        &st.global_entities
    } else {
        &st.entities
    };
    match op {
        "GET_ENTITY" | "READ_ENTITY" | "GET_SHARED_ENTITY_FOR_PROFILE_ID" => {
            let entity_id = data.get_str("entityId").unwrap_or("");
            if let Some(ent) = map.get(entity_id) {
                ok_response(entity_to_json(ent))
            } else {
                err_response(404, REASON_NOT_FOUND, "entity not found")
            }
        }
        "GET_SINGLETON" => {
            let entity_type = data.get_str("entityType").unwrap_or("");
            if let Some(ent) = map.values().find(|e| e.entity_type == entity_type) {
                ok_response(entity_to_json(ent))
            } else {
                ok_response(Json::obj(vec![]))
            }
        }
        "GET_ENTITIES_BY_TYPE"
        | "READ_BY_TYPE"
        | "GET_LIST"
        | "GET_LIST_BY_INDEXED_ID"
        | "GET_SHARED_ENTITIES_FOR_PROFILE_ID"
        | "GET_SHARED_ENTITIES_LIST_FOR_PROFILE_ID" => {
            let filter_type = data
                .get_str("entityType")
                .or_else(|| data.get("where").get_str("entityType"));
            let filter_indexed = data.get_str("entityIndexedId");
            let items: Vec<Json> = map
                .values()
                .filter(|e| {
                    filter_type.is_none_or(|t| t.is_empty() || e.entity_type == t)
                        && filter_indexed.is_none_or(|i| i.is_empty() || e.indexed_id == i)
                })
                .map(entity_to_json)
                .collect();
            let count = items.len() as i64;
            ok_response(Json::obj(vec![
                ("entities", Json::Arr(items.clone())),
                ("entityList", Json::Arr(items)),
                ("entityListCount", Json::int(count)),
            ]))
        }
        "GET_LIST_COUNT" => {
            let filter_type = data.get("where").get_str("entityType");
            let count = map
                .values()
                .filter(|e| filter_type.is_none_or(|t| t.is_empty() || e.entity_type == t))
                .count();
            ok_response(Json::obj(vec![(
                "entityListCount",
                Json::int(count as i64),
            )]))
        }
        "GET_PAGE" | "GET_PAGE_OFFSET" => {
            let items: Vec<Json> = map.values().map(entity_to_json).collect();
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
        _ => err_response(404, REASON_NOT_FOUND, "unsupported entity operation"),
    }
}

fn handle_entity_mutate(
    st: &mut StorageState,
    op: &str,
    data: &Json,
    global: bool,
    pending: &mut Option<(u64, String, StorageState)>,
) -> Json {
    match op {
        "DELETE_ENTITY" => {
            let entity_id = data.get_str("entityId").unwrap_or("");
            let exists = if global {
                st.global_entities.contains_key(entity_id)
            } else {
                st.entities.contains_key(entity_id)
            };
            if exists {
                let prev = st.clone();
                if global {
                    st.global_entities.remove(entity_id);
                } else {
                    st.entities.remove(entity_id);
                }
                st.rev = st.rev.saturating_add(1);
                *pending = Some((st.rev, serialize_state(st), prev));
            }
            ok_response(Json::obj(vec![]))
        }
        "DELETE_SINGLETON" => {
            let entity_type = data.get_str("entityType").unwrap_or("");
            let exists = if global {
                st.global_entities
                    .values()
                    .any(|e| e.entity_type == entity_type)
            } else {
                st.entities.values().any(|e| e.entity_type == entity_type)
            };
            if exists {
                let prev = st.clone();
                let map = if global {
                    &mut st.global_entities
                } else {
                    &mut st.entities
                };
                map.retain(|_, e| e.entity_type != entity_type);
                st.rev = st.rev.saturating_add(1);
                *pending = Some((st.rev, serialize_state(st), prev));
            }
            ok_response(Json::obj(vec![]))
        }
        _ => {
            let entity_id = data.get_str("entityId").unwrap_or("");
            let map = if global {
                &st.global_entities
            } else {
                &st.entities
            };
            let Some(existing_ent) = map.get(entity_id) else {
                return err_response(404, REASON_NOT_FOUND, "entity not found");
            };
            let mut candidate = existing_ent.data.clone();
            if let (Json::Obj(target), Json::Obj(deltas)) = (&mut candidate, data.get("data")) {
                for (k, dv) in deltas.iter().take(MAX_STATS) {
                    if let Some(delta) = dv.as_i64() {
                        if let Some((_, existing)) = target.iter_mut().find(|(tk, _)| tk == k) {
                            let cur = existing.as_i64().unwrap_or(0);
                            *existing = Json::int(cur.saturating_add(delta));
                        } else {
                            target.push((k.clone(), Json::int(delta)));
                        }
                    }
                }
            }
            if candidate.to_string().len() > MAX_ENTITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "entity payload too large");
            }
            let prev = st.clone();
            let map = if global {
                &mut st.global_entities
            } else {
                &mut st.entities
            };
            let Some(ent) = map.get_mut(entity_id) else {
                return err_response(404, REASON_NOT_FOUND, "entity not found");
            };
            ent.data = candidate;
            ent.version += 1;
            ent.updated_at = now_ms();
            let out = entity_to_json(ent);
            st.rev = st.rev.saturating_add(1);
            *pending = Some((st.rev, serialize_state(st), prev));
            ok_response(out)
        }
    }
}

fn handle_leaderboard(op: &str, data: &Json) -> Json {
    let pname = local_player_name();
    let mut pending: Option<(u64, String, StorageState)> = None;
    let resp = {
        let mut st = lock_loaded();

        match op {
            "POST_SCORE_TO_LEADERBOARD"
            | "POST_SCORE_TO_DYNAMIC_LEADERBOARD"
            | "POST_SCORE_TO_DYNAMIC_LEADERBOARD_UTC"
            | "POST_SCORE_TO_GROUP_LEADERBOARD" => {
                let lb_id = truncate_utf8(data.get_str("leaderboardId").unwrap_or("default"), 128)
                    .to_string();
                let score = data.get("score").as_i64().unwrap_or(0);
                let extra = data.get("data").clone();
                let pid = local_profile_id();
                let now = now_ms();

                if st.leaderboards.len() >= MAX_LEADERBOARDS
                    && !st.leaderboards.contains_key(&lb_id)
                {
                    err_response(400, REASON_BAD_REQUEST, "leaderboard limit reached")
                } else {
                    let prev = st.clone();
                    let board = st.leaderboards.entry(lb_id).or_default();
                    if let Some(existing) = board.iter_mut().find(|e| e.player_id == pid) {
                        existing.score = score;
                        existing.name = pname;
                        existing.data = extra;
                        existing.updated_at = now;
                    } else if board.len() < MAX_SCORES_PER_LB {
                        board.push(ScoreEntry {
                            player_id: pid,
                            name: pname,
                            score,
                            data: extra,
                            created_at: now,
                            updated_at: now,
                        });
                    }
                    board.sort_by_key(|a| std::cmp::Reverse(a.score));
                    st.rev = st.rev.saturating_add(1);
                    pending = Some((st.rev, serialize_state(&st), prev));
                    ok_response(Json::obj(vec![]))
                }
            }
            "GET_GLOBAL_LEADERBOARD_PAGE"
            | "GET_GLOBAL_LEADERBOARD_VIEW"
            | "GET_SOCIAL_LEADERBOARD"
            | "GET_SOCIAL_LEADERBOARD_BY_VERSION"
            | "GET_GROUP_SOCIAL_LEADERBOARD"
            | "GET_PLAYERS_SOCIAL_LEADERBOARD" => {
                let lb_id = data.get_str("leaderboardId").unwrap_or("default");
                let entries: &[ScoreEntry] = st.leaderboards.get(lb_id).map_or(&[], Vec::as_slice);
                let list: Vec<Json> = entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        Json::obj(vec![
                            ("playerId", Json::str(&e.player_id)),
                            ("name", Json::str(&e.name)),
                            ("score", Json::int(e.score)),
                            ("rank", Json::int((i + 1) as i64)),
                            ("data", e.data.clone()),
                            ("createdAt", Json::int(e.created_at)),
                            ("updatedAt", Json::int(e.updated_at)),
                        ])
                    })
                    .collect();
                ok_response(Json::obj(vec![
                    ("leaderboard", Json::Arr(list.clone())),
                    ("social_leaderboard", Json::Arr(list)),
                    ("server_time", Json::int(now_ms())),
                    ("timeBeforeReset", Json::int(86_400_000)),
                    ("moreBefore", Json::Bool(false)),
                    ("moreAfter", Json::Bool(false)),
                ]))
            }
            "GET_PLAYER_SCORE" => {
                let lb_id = data.get_str("leaderboardId").unwrap_or("default");
                let pid = local_profile_id();
                let score_json = st
                    .leaderboards
                    .get(lb_id)
                    .and_then(|b| b.iter().find(|e| e.player_id == pid))
                    .map(|e| {
                        Json::obj(vec![
                            ("leaderboardId", Json::str(lb_id)),
                            ("score", Json::int(e.score)),
                            ("data", e.data.clone()),
                            ("createdAt", Json::int(e.created_at)),
                            ("updatedAt", Json::int(e.updated_at)),
                        ])
                    })
                    .unwrap_or(Json::Null);
                ok_response(Json::obj(vec![("score", score_json)]))
            }
            "GET_PLAYER_SCORES_FROM_LEADERBOARDS" => {
                let pid = local_profile_id();
                let mut scores = Vec::new();
                for item in data
                    .get("leaderboardIds")
                    .as_arr()
                    .iter()
                    .take(MAX_LEADERBOARDS)
                {
                    if let Some(lb_id) = item.as_str()
                        && let Some(board) = st.leaderboards.get(lb_id)
                        && let Some(e) = board.iter().find(|e| e.player_id == pid)
                    {
                        scores.push(Json::obj(vec![
                            ("leaderboardId", Json::str(lb_id)),
                            ("score", Json::int(e.score)),
                            ("data", e.data.clone()),
                        ]));
                    }
                }
                ok_response(Json::obj(vec![("scores", Json::Arr(scores))]))
            }
            "LIST_ALL_LEADERBOARDS" => {
                let list: Vec<Json> = st
                    .leaderboards
                    .keys()
                    .map(|k| Json::obj(vec![("leaderboardId", Json::str(k))]))
                    .collect();
                ok_response(Json::obj(vec![("leaderboardList", Json::Arr(list))]))
            }
            "REMOVE_PLAYER_SCORE" => {
                let lb_id = data.get_str("leaderboardId").unwrap_or("default");
                let pid = local_profile_id();
                if st
                    .leaderboards
                    .get(lb_id)
                    .is_some_and(|b| b.iter().any(|e| e.player_id == pid))
                {
                    let prev = st.clone();
                    if let Some(board) = st.leaderboards.get_mut(lb_id) {
                        board.retain(|e| e.player_id != pid);
                    }
                    st.rev = st.rev.saturating_add(1);
                    pending = Some((st.rev, serialize_state(&st), prev));
                }
                ok_response(Json::obj(vec![]))
            }
            _ => err_response(404, REASON_NOT_FOUND, "unsupported leaderboard operation"),
        }
    };
    if let Some((my_rev, s, prev)) = pending
        && let Err(e) = persist_snapshot(my_rev, s)
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.storage");
        if st.rev == my_rev {
            *st = prev;
        }
        return err_response(500, REASON_BAD_REQUEST, &e.to_string());
    }
    resp
}

fn handle_stats(op: &str, data: &Json, global: bool) -> Json {
    let mut pending: Option<(u64, String, StorageState)> = None;
    let resp = {
        let mut st = lock_loaded();

        match op {
            "READ" | "READ_SUBSET" | "READ_FOR_CATEGORY" => {
                let subset: HashSet<&str> = data
                    .get("statistics")
                    .as_arr()
                    .iter()
                    .take(MAX_STATS)
                    .filter_map(|v| v.as_str())
                    .collect();
                let map = if global {
                    &st.global_stats
                } else {
                    &st.player_stats
                };
                let pairs: Vec<(String, Json)> = map
                    .iter()
                    .filter(|(k, _)| subset.is_empty() || subset.contains(k.as_str()))
                    .map(|(k, v)| (k.clone(), Json::int(*v)))
                    .collect();
                ok_response(Json::obj(vec![("statistics", Json::Obj(pairs))]))
            }
            "UPDATE_INCREMENT" | "INCREMENT_USER_STATS" | "PROCESS_STATISTICS" => {
                let prev = st.clone();
                let map = if global {
                    &mut st.global_stats
                } else {
                    &mut st.player_stats
                };
                if let Json::Obj(entries) = data.get("statistics") {
                    for (k, v) in entries.iter().take(MAX_STATS) {
                        let key = truncate_utf8(k, 128);
                        if let Some(entry) = map.get_mut(key) {
                            if let Some(delta) = v.as_i64() {
                                *entry = entry.saturating_add(delta);
                            }
                            continue;
                        }
                        if map.len() >= MAX_STATS {
                            break;
                        }
                        if let Some(delta) = v.as_i64() {
                            map.insert(key.to_string(), delta);
                        }
                    }
                }
                let pairs: Vec<(String, Json)> = map
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::int(*v)))
                    .collect();
                st.rev = st.rev.saturating_add(1);
                pending = Some((st.rev, serialize_state(&st), prev));
                ok_response(Json::obj(vec![
                    ("statistics", Json::Obj(pairs)),
                    ("rewards", Json::obj(vec![])),
                ]))
            }
            "RESET" => {
                let prev = st.clone();
                if global {
                    st.global_stats.clear();
                } else {
                    st.player_stats.clear();
                }
                st.rev = st.rev.saturating_add(1);
                pending = Some((st.rev, serialize_state(&st), prev));
                ok_response(Json::obj(vec![("statistics", Json::obj(vec![]))]))
            }
            "GET_NEXT_EXPERIENCE_LEVEL" | "READ_NEXT_XP_LEVEL" => ok_response(Json::obj(vec![
                ("xp_level", Json::int(1)),
                ("experiencePoints", Json::int(0)),
            ])),
            _ => err_response(404, REASON_NOT_FOUND, "unsupported statistics operation"),
        }
    };
    if let Some((my_rev, s, prev)) = pending
        && let Err(e) = persist_snapshot(my_rev, s)
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.storage");
        if st.rev == my_rev {
            *st = prev;
        }
        return err_response(500, REASON_BAD_REQUEST, &e.to_string());
    }
    resp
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
