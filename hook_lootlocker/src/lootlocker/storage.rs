//! Local disk-persisted Player Storage (KV), Player Files, Leaderboards,
//! Progressions, Metadata, and benign Triggers for the LootLocker LAN stand-in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::base64;
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::auth::{error_json, local_identity, query_param, query_params_all};
use super::config;

/// Maximum KV storage entries persisted per player.
const MAX_KV: usize = 512;
/// Maximum byte size of a single KV value.
const MAX_VALUE_BYTES: usize = 256 * 1024;
/// Maximum key / leaderboard / progression identifier length.
const MAX_KEY_LEN: usize = 256;
/// Maximum player files persisted per player.
const MAX_FILES: usize = 64;
/// Maximum byte size of a single player file.
const MAX_FILE_BYTES: usize = 1024 * 1024;
/// Maximum distinct leaderboards tracked.
const MAX_LEADERBOARDS: usize = 64;
/// Maximum score rows per leaderboard.
const MAX_SCORES_PER_BOARD: usize = 256;
/// Maximum progressions tracked per player.
const MAX_PROGRESSIONS: usize = 128;
/// Maximum persisted JSON file size read from or written to disk (4 MiB).
const MAX_STORE_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Default points per progression step.
const PROGRESSION_STEP_SIZE: u64 = 100;

#[derive(Clone)]
struct KvEntry {
    value: String,
    is_public: bool,
    order: i64,
}

#[derive(Clone)]
struct PlayerFileEntry {
    id: u64,
    name: String,
    purpose: String,
    public: bool,
    revision: u64,
    revision_id: String,
    size: usize,
    content_b64: String,
}

#[derive(Clone)]
struct LeaderboardScore {
    member_id: String,
    score: i64,
    metadata: String,
    player_id: u64,
    player_ulid: String,
    public_uid: String,
    player_name: String,
}

#[derive(Clone)]
struct ProgressionEntry {
    key: String,
    points: u64,
    step: u64,
    previous_threshold: u64,
    next_threshold: u64,
}

#[derive(Default)]
struct StoreState {
    loaded_for: Option<String>,
    kv: HashMap<String, KvEntry>,
    next_file_id: u64,
    files: HashMap<u64, PlayerFileEntry>,
    leaderboards: HashMap<String, HashMap<String, LeaderboardScore>>,
    progressions: HashMap<String, ProgressionEntry>,
}

fn state() -> &'static Mutex<StoreState> {
    static STATE: OnceLock<Mutex<StoreState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("lootlocker.storage", StoreState::default()))
}

fn store_path_in(dir: &Path, player_ulid: &str) -> PathBuf {
    let safe = crate::util::local_store::component(player_ulid);
    dir.join(format!("player_{safe}.json"))
}

fn file_blob_path(dir: &Path, player_ulid: &str, id: u64) -> PathBuf {
    let safe = crate::util::local_store::component(player_ulid);
    dir.join(format!("player_{safe}_files"))
        .join(format!("file_{id}.bin"))
}

fn write_file_blob(dir: &Path, player_ulid: &str, id: u64, bytes: &[u8]) {
    let path = file_blob_path(dir, player_ulid, id);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("bin.tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn remove_file_blob(dir: &Path, player_ulid: &str, id: u64) {
    let _ = std::fs::remove_file(file_blob_path(dir, player_ulid, id));
}

fn clamp_key(s: &str) -> String {
    s.trim().chars().take(MAX_KEY_LEN).collect()
}

fn ensure_loaded(st: &mut StoreState, player_ulid: &str) {
    if st.loaded_for.as_deref() == Some(player_ulid) {
        return;
    }
    st.loaded_for = Some(player_ulid.to_string());
    st.kv.clear();
    st.files.clear();
    st.leaderboards.clear();
    st.progressions.clear();
    st.next_file_id = 1;

    let Some(dir) = config::store_dir() else {
        return;
    };
    load_from_dir(st, &dir, player_ulid);
}

fn load_from_dir(st: &mut StoreState, dir: &Path, player_ulid: &str) {
    let path = store_path_in(dir, player_ulid);
    let Ok(meta) = std::fs::metadata(&path) else {
        return;
    };
    if meta.len() > MAX_STORE_FILE_BYTES as u64 {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };

    for item in root.get("kv").as_arr() {
        if st.kv.len() >= MAX_KV {
            break;
        }
        if let Some(k) = item.get_str("key")
            && !k.is_empty()
            && k.len() <= MAX_KEY_LEN
            && let Some(v) = item.get_str("value")
            && v.len() <= MAX_VALUE_BYTES
        {
            st.kv.insert(
                k.to_string(),
                KvEntry {
                    value: v.to_string(),
                    is_public: item.get_bool("is_public").unwrap_or(false),
                    order: item.get("order").as_i64().unwrap_or(0),
                },
            );
        }
    }

    for item in root.get("progressions").as_arr() {
        if st.progressions.len() >= MAX_PROGRESSIONS {
            break;
        }
        if let Some(k) = item.get_str("key")
            && !k.is_empty()
            && k.len() <= MAX_KEY_LEN
        {
            let points = item.get_u64("points").unwrap_or(0);
            let step = item
                .get_u64("step")
                .unwrap_or_else(|| points / PROGRESSION_STEP_SIZE + 1);
            let prev = item
                .get_u64("previous_threshold")
                .unwrap_or_else(|| step.saturating_sub(1).saturating_mul(PROGRESSION_STEP_SIZE));
            let next = item
                .get_u64("next_threshold")
                .unwrap_or_else(|| step.saturating_mul(PROGRESSION_STEP_SIZE));
            st.progressions.insert(
                k.to_string(),
                ProgressionEntry {
                    key: k.to_string(),
                    points,
                    step,
                    previous_threshold: prev,
                    next_threshold: next,
                },
            );
        }
    }

    let mut max_file_id: u64 = 0;
    for item in root.get("files").as_arr() {
        if st.files.len() >= MAX_FILES {
            break;
        }
        let Some(id) = item.get_u64("id") else {
            continue;
        };
        if id == 0 {
            continue;
        }
        let blob_path = file_blob_path(dir, player_ulid, id);
        let bytes = match std::fs::metadata(&blob_path) {
            Ok(m) if m.len() <= MAX_FILE_BYTES as u64 => match std::fs::read(&blob_path) {
                Ok(b) => b,
                Err(_) => continue,
            },
            Ok(_) => continue,
            Err(_) if item.get_u64("size").unwrap_or(1) == 0 => Vec::new(),
            Err(_) => continue,
        };
        let name = item
            .get_str("name")
            .map(clamp_key)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("file_{id}.bin"));
        let purpose = item
            .get_str("purpose")
            .map(clamp_key)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "save_game".to_string());
        let public = item.get_bool("public").unwrap_or(false);
        let revision = item.get_u64("revision").unwrap_or(1).max(1);
        let revision_id = item
            .get_str("revision_id")
            .map(clamp_key)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("rev-{id}-{revision}"));
        max_file_id = max_file_id.max(id);
        st.files.insert(
            id,
            PlayerFileEntry {
                id,
                name,
                purpose,
                public,
                revision,
                revision_id,
                size: bytes.len(),
                content_b64: base64(&bytes),
            },
        );
    }
    let saved_next = root.get_u64("next_file_id").unwrap_or(1);
    st.next_file_id = saved_next.max(max_file_id.saturating_add(1)).max(1);

    for (board_key, rows) in root.get("leaderboards").as_obj() {
        if st.leaderboards.len() >= MAX_LEADERBOARDS {
            break;
        }
        if board_key.is_empty() || board_key.len() > MAX_KEY_LEN {
            continue;
        }
        let mut board = HashMap::new();
        for item in rows.as_arr() {
            if board.len() >= MAX_SCORES_PER_BOARD {
                break;
            }
            if let Some(member_id) = item.get_str("member_id")
                && !member_id.is_empty()
                && member_id.len() <= MAX_KEY_LEN
            {
                board.insert(
                    member_id.to_string(),
                    LeaderboardScore {
                        member_id: member_id.to_string(),
                        score: item.get("score").as_i64().unwrap_or(0),
                        metadata: item.get_str("metadata").unwrap_or("").to_string(),
                        player_id: item.get_u64("player_id").unwrap_or(0),
                        player_ulid: item.get_str("player_ulid").unwrap_or("").to_string(),
                        public_uid: item.get_str("public_uid").unwrap_or("").to_string(),
                        player_name: item.get_str("player_name").unwrap_or("").to_string(),
                    },
                );
            }
        }
        st.leaderboards.insert(board_key.clone(), board);
    }
}

fn persist(st: &StoreState, player_ulid: &str) {
    let Some(dir) = config::store_dir() else {
        return;
    };
    persist_to_dir(st, &dir, player_ulid);
}

fn persist_to_dir(st: &StoreState, dir: &Path, player_ulid: &str) {
    let path = store_path_in(dir, player_ulid);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let kv_arr: Vec<Json> = st
        .kv
        .iter()
        .map(|(k, e)| {
            Json::obj(vec![
                ("key", Json::str(k)),
                ("value", Json::str(&e.value)),
                ("is_public", Json::Bool(e.is_public)),
                ("order", Json::int(e.order)),
            ])
        })
        .collect();

    let prog_arr: Vec<Json> = st
        .progressions
        .values()
        .map(|p| {
            Json::obj(vec![
                ("key", Json::str(&p.key)),
                ("points", Json::u64(p.points)),
                ("step", Json::u64(p.step)),
                ("previous_threshold", Json::u64(p.previous_threshold)),
                ("next_threshold", Json::u64(p.next_threshold)),
            ])
        })
        .collect();

    let mut file_ids: Vec<u64> = st.files.keys().copied().collect();
    file_ids.sort_unstable();
    let files_arr: Vec<Json> = file_ids
        .into_iter()
        .filter_map(|id| st.files.get(&id))
        .map(|f| {
            Json::obj(vec![
                ("id", Json::u64(f.id)),
                ("name", Json::str(&f.name)),
                ("purpose", Json::str(&f.purpose)),
                ("public", Json::Bool(f.public)),
                ("revision", Json::u64(f.revision)),
                ("revision_id", Json::str(&f.revision_id)),
                ("size", Json::u64(f.size as u64)),
            ])
        })
        .collect();

    let boards_obj: Vec<(String, Json)> = st
        .leaderboards
        .iter()
        .map(|(bk, rows)| {
            let items: Vec<Json> = rows
                .values()
                .map(|r| {
                    Json::obj(vec![
                        ("member_id", Json::str(&r.member_id)),
                        ("score", Json::int(r.score)),
                        ("metadata", Json::str(&r.metadata)),
                        ("player_id", Json::u64(r.player_id)),
                        ("player_ulid", Json::str(&r.player_ulid)),
                        ("public_uid", Json::str(&r.public_uid)),
                        ("player_name", Json::str(&r.player_name)),
                    ])
                })
                .collect();
            (bk.clone(), Json::Arr(items))
        })
        .collect();

    let doc = Json::obj(vec![
        ("kv", Json::Arr(kv_arr)),
        ("progressions", Json::Arr(prog_arr)),
        ("next_file_id", Json::u64(st.next_file_id)),
        ("files", Json::Arr(files_arr)),
        ("leaderboards", Json::Obj(boards_obj)),
    ])
    .to_string();

    if doc.len() > MAX_STORE_FILE_BYTES {
        return;
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, doc.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn kv_payload_json(st: &StoreState, filter_key: Option<&str>) -> String {
    let mut keys: Vec<&String> = st.kv.keys().collect();
    keys.sort_unstable();
    let mut items = Vec::new();
    for k in keys {
        if let Some(want) = filter_key
            && k != want
        {
            continue;
        }
        if let Some(entry) = st.kv.get(k) {
            items.push(Json::obj(vec![
                ("key", Json::str(k)),
                ("value", Json::str(&entry.value)),
                ("is_public", Json::Bool(entry.is_public)),
                ("order", Json::int(entry.order)),
            ]));
        }
    }
    Json::obj(vec![
        ("success", Json::Bool(true)),
        ("payload", Json::Arr(items)),
    ])
    .to_string()
}

/// Handles `GET`/`POST`/`DELETE` `/game/v1/player/storage` (and `/game/player/storage`).
pub fn handle_player_storage(method: &str, raw_path: &str, body: &str) -> (u16, String) {
    let me = local_identity();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
    ensure_loaded(&mut st, &me.player_ulid);

    match method {
        "GET" => {
            let key = query_param(raw_path, "key");
            (200, kv_payload_json(&st, key.as_deref()))
        }
        "POST" | "PUT" => {
            let Some(req) = Json::parse(body) else {
                return (400, error_json("invalid json payload"));
            };
            let entries: Vec<&Json> = if !req.get("payload").as_arr().is_empty() {
                req.get("payload").as_arr().iter().collect()
            } else if req.get_str("key").is_some() {
                vec![&req]
            } else {
                Vec::new()
            };

            for item in entries {
                let Some(raw_k) = item.get_str("key") else {
                    continue;
                };
                let k = clamp_key(raw_k);
                if k.is_empty() {
                    continue;
                }
                let val = item.get_str("value").unwrap_or("");
                if val.len() > MAX_VALUE_BYTES {
                    return (413, error_json("storage value exceeds maximum size"));
                }
                if !st.kv.contains_key(&k) && st.kv.len() >= MAX_KV {
                    return (400, error_json("storage key limit reached"));
                }
                st.kv.insert(
                    k,
                    KvEntry {
                        value: val.to_string(),
                        is_public: item.get_bool("is_public").unwrap_or(false),
                        order: item.get("order").as_i64().unwrap_or(0),
                    },
                );
            }
            persist(&st, &me.player_ulid);
            (200, kv_payload_json(&st, None))
        }
        "DELETE" => {
            let Some(key) = query_param(raw_path, "key") else {
                return (400, error_json("missing key query parameter"));
            };
            st.kv.remove(&key);
            persist(&st, &me.player_ulid);
            (200, kv_payload_json(&st, None))
        }
        _ => (405, error_json("method not allowed")),
    }
}

fn file_entry_json(f: &PlayerFileEntry) -> Json {
    Json::obj(vec![
        ("id", Json::u64(f.id)),
        ("name", Json::str(&f.name)),
        ("purpose", Json::str(&f.purpose)),
        ("size", Json::u64(f.size as u64)),
        ("public", Json::Bool(f.public)),
        ("revision_id", Json::str(&f.revision_id)),
        (
            "url",
            Json::str(format!(
                "https://api.lootlocker.io/game/player/files/{}",
                f.id
            )),
        ),
        ("content_base64", Json::str(&f.content_b64)),
    ])
}

/// Handles `/game/player/files*` and `/game/v1/player/files*`.
pub fn handle_player_files(method: &str, clean_path: &str, body_bytes: &[u8]) -> (u16, String) {
    let tail = clean_path
        .strip_prefix("/game/v1/player/files")
        .or_else(|| clean_path.strip_prefix("/game/player/files"))
        .unwrap_or("");
    let me = local_identity();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
    ensure_loaded(&mut st, &me.player_ulid);

    match (method, tail) {
        ("GET", "" | "/") => {
            let mut ids: Vec<u64> = st.files.keys().copied().collect();
            ids.sort_unstable();
            let items: Vec<Json> = ids
                .into_iter()
                .filter_map(|id| st.files.get(&id).map(file_entry_json))
                .collect();
            (
                200,
                Json::obj(vec![("items", Json::Arr(items))]).to_string(),
            )
        }
        ("GET", rest) if rest.starts_with('/') => {
            let Ok(id) = rest.trim_start_matches('/').parse::<u64>() else {
                return (400, error_json("invalid file id"));
            };
            match st.files.get(&id) {
                Some(f) => (200, file_entry_json(f).to_string()),
                None => (404, error_json("file not found")),
            }
        }
        ("POST", "" | "/") => {
            if body_bytes.len() > MAX_FILE_BYTES {
                return (413, error_json("file exceeds maximum size"));
            }
            if st.files.len() >= MAX_FILES {
                return (400, error_json("file limit reached"));
            }
            let id = st.next_file_id;
            st.next_file_id = st.next_file_id.saturating_add(1);
            let body_str = std::str::from_utf8(body_bytes).unwrap_or("");
            let parsed = Json::parse(body_str);
            let name = parsed
                .as_ref()
                .and_then(|j| j.get_str("name"))
                .map(clamp_key)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("file_{id}.bin"));
            let purpose = parsed
                .as_ref()
                .and_then(|j| j.get_str("purpose"))
                .map(clamp_key)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "save_game".to_string());
            let public = parsed
                .as_ref()
                .and_then(|j| j.get_bool("public"))
                .unwrap_or(false);
            let entry = PlayerFileEntry {
                id,
                name,
                purpose,
                public,
                revision: 1,
                revision_id: format!("rev-{id}-1"),
                size: body_bytes.len(),
                content_b64: base64(body_bytes),
            };
            let out = file_entry_json(&entry).to_string();
            st.files.insert(id, entry);
            if let Some(dir) = config::store_dir() {
                write_file_blob(&dir, &me.player_ulid, id, body_bytes);
                persist_to_dir(&st, &dir, &me.player_ulid);
            }
            (200, out)
        }
        ("PUT", rest) if rest.starts_with('/') => {
            if body_bytes.len() > MAX_FILE_BYTES {
                return (413, error_json("file exceeds maximum size"));
            }
            let Ok(id) = rest.trim_start_matches('/').parse::<u64>() else {
                return (400, error_json("invalid file id"));
            };
            let out = {
                let Some(existing) = st.files.get_mut(&id) else {
                    return (404, error_json("file not found"));
                };
                existing.size = body_bytes.len();
                existing.content_b64 = base64(body_bytes);
                existing.revision = existing.revision.saturating_add(1);
                existing.revision_id = format!("rev-{id}-{}", existing.revision);
                file_entry_json(existing).to_string()
            };
            if let Some(dir) = config::store_dir() {
                write_file_blob(&dir, &me.player_ulid, id, body_bytes);
                persist_to_dir(&st, &dir, &me.player_ulid);
            }
            (200, out)
        }
        ("DELETE", rest) if rest.starts_with('/') => {
            let Ok(id) = rest.trim_start_matches('/').parse::<u64>() else {
                return (400, error_json("invalid file id"));
            };
            if st.files.remove(&id).is_some()
                && let Some(dir) = config::store_dir()
            {
                remove_file_blob(&dir, &me.player_ulid, id);
                persist_to_dir(&st, &dir, &me.player_ulid);
            }
            (204, String::new())
        }
        _ => (404, error_json("player files endpoint not found")),
    }
}

fn ranked_board(board: &HashMap<String, LeaderboardScore>) -> Vec<&LeaderboardScore> {
    let mut rows: Vec<&LeaderboardScore> = board.values().collect();
    rows.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.member_id.cmp(&b.member_id))
    });
    rows
}

fn score_item_json(rank: usize, row: &LeaderboardScore) -> Json {
    Json::obj(vec![
        ("member_id", Json::str(&row.member_id)),
        ("rank", Json::u64(rank as u64)),
        ("score", Json::int(row.score)),
        ("metadata", Json::str(&row.metadata)),
        (
            "player",
            Json::obj(vec![
                ("id", Json::u64(row.player_id)),
                ("public_uid", Json::str(&row.public_uid)),
                ("name", Json::str(&row.player_name)),
                ("ulid", Json::str(&row.player_ulid)),
            ]),
        ),
    ])
}

/// Handles `/game/leaderboards/{key}/*` (and `/game/v1/leaderboards/{key}/*`).
pub fn handle_leaderboards(
    method: &str,
    raw_path: &str,
    clean_path: &str,
    body: &str,
) -> (u16, String) {
    let rest = clean_path
        .strip_prefix("/game/v1/leaderboards/")
        .or_else(|| clean_path.strip_prefix("/game/leaderboards/"))
        .unwrap_or("");
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let Some(raw_board) = parts.first().copied() else {
        return (404, error_json("missing leaderboard key"));
    };
    let board_key = clamp_key(raw_board);
    if board_key.is_empty() {
        return (400, error_json("invalid leaderboard key"));
    }

    let me = local_identity();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
    ensure_loaded(&mut st, &me.player_ulid);

    match (method, parts.get(1).copied(), parts.get(2).copied()) {
        ("POST", Some("submit"), None) => {
            let Some(req) = Json::parse(body) else {
                return (400, error_json("invalid json payload"));
            };
            let Some(score) = req.get("score").as_i64() else {
                return (400, error_json("missing numeric score"));
            };
            let member_id = req
                .get_str("member_id")
                .map(clamp_key)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| me.player_id.to_string());
            let metadata = req
                .get_str("metadata")
                .unwrap_or("")
                .chars()
                .take(MAX_KEY_LEN)
                .collect::<String>();

            if !st.leaderboards.contains_key(&board_key)
                && st.leaderboards.len() >= MAX_LEADERBOARDS
            {
                return (400, error_json("leaderboard limit reached"));
            }
            let board = st.leaderboards.entry(board_key.clone()).or_default();
            if !board.contains_key(&member_id) && board.len() >= MAX_SCORES_PER_BOARD {
                return (400, error_json("leaderboard entry limit reached"));
            }
            board.insert(
                member_id.clone(),
                LeaderboardScore {
                    member_id: member_id.clone(),
                    score,
                    metadata: metadata.clone(),
                    player_id: me.player_id,
                    player_ulid: me.player_ulid.clone(),
                    public_uid: me.public_uid.clone(),
                    player_name: me.player_name.clone(),
                },
            );
            let ranked = ranked_board(board);
            let rank = ranked
                .iter()
                .position(|r| r.member_id == member_id)
                .map_or(1, |i| i + 1);
            let resp = Json::obj(vec![
                ("member_id", Json::str(&member_id)),
                ("rank", Json::u64(rank as u64)),
                ("score", Json::int(score)),
                ("metadata", Json::str(&metadata)),
            ])
            .to_string();
            persist(&st, &me.player_ulid);
            (200, resp)
        }
        ("GET", Some("list"), None) => {
            let count = query_param(raw_path, "count")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(10)
                .clamp(1, MAX_SCORES_PER_BOARD);
            let after = query_param(raw_path, "after")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let Some(board) = st.leaderboards.get(&board_key) else {
                return (
                    200,
                    Json::obj(vec![
                        (
                            "pagination",
                            Json::obj(vec![
                                ("total", Json::int(0)),
                                ("next_cursor", Json::Null),
                                ("previous_cursor", Json::Null),
                            ]),
                        ),
                        ("items", Json::Arr(Vec::new())),
                    ])
                    .to_string(),
                );
            };
            let ranked = ranked_board(board);
            let total = ranked.len();
            let slice_start = after.min(total);
            let slice_end = slice_start.saturating_add(count).min(total);
            let items: Vec<Json> = ranked[slice_start..slice_end]
                .iter()
                .enumerate()
                .map(|(idx, row)| score_item_json(slice_start + idx + 1, row))
                .collect();
            let next_cursor = if slice_end < total {
                Json::u64(slice_end as u64)
            } else {
                Json::Null
            };
            let prev_cursor = if slice_start > 0 {
                Json::u64(slice_start.saturating_sub(count) as u64)
            } else {
                Json::Null
            };
            (
                200,
                Json::obj(vec![
                    (
                        "pagination",
                        Json::obj(vec![
                            ("total", Json::u64(total as u64)),
                            ("next_cursor", next_cursor),
                            ("previous_cursor", prev_cursor),
                        ]),
                    ),
                    ("items", Json::Arr(items)),
                ])
                .to_string(),
            )
        }
        ("GET", Some("member"), Some(member_id)) => {
            let Some(board) = st.leaderboards.get(&board_key) else {
                return (404, error_json("member not found"));
            };
            let ranked = ranked_board(board);
            match ranked
                .iter()
                .enumerate()
                .find(|(_, r)| r.member_id == member_id)
            {
                Some((idx, row)) => (200, score_item_json(idx + 1, row).to_string()),
                None => (404, error_json("member not found")),
            }
        }
        ("GET", Some("members"), None) => {
            let wanted = query_params_all(raw_path, "members");
            let mut members = Vec::new();
            if let Some(board) = st.leaderboards.get(&board_key) {
                let ranked = ranked_board(board);
                for (idx, row) in ranked.iter().enumerate() {
                    if wanted.is_empty() || wanted.iter().any(|w| w == &row.member_id) {
                        members.push(score_item_json(idx + 1, row));
                    }
                }
            }
            (
                200,
                Json::obj(vec![("members", Json::Arr(members))]).to_string(),
            )
        }
        _ => (404, error_json("leaderboard endpoint not found")),
    }
}

fn progression_json(p: &ProgressionEntry) -> Json {
    Json::obj(vec![
        ("id", Json::str(format!("prog-{}", p.key))),
        ("progression_key", Json::str(&p.key)),
        ("progression_name", Json::str(&p.key)),
        ("points", Json::u64(p.points)),
        ("step", Json::u64(p.step)),
        ("previous_threshold", Json::u64(p.previous_threshold)),
        ("next_threshold", Json::u64(p.next_threshold)),
        ("awarded_tiers", Json::Arr(Vec::new())),
        ("updated_at", Json::str(now_iso())),
    ])
}

/// Handles `/game/player/progressions*`, `/game/v1/player/progressions*`, and `/game/progressions`.
pub fn handle_progressions(method: &str, clean_path: &str, body: &str) -> (u16, String) {
    let me = local_identity();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
    ensure_loaded(&mut st, &me.player_ulid);

    if clean_path == "/game/progressions" || clean_path == "/game/v1/progressions" {
        let mut keys: Vec<&String> = st.progressions.keys().collect();
        keys.sort_unstable();
        let items: Vec<Json> = keys
            .into_iter()
            .filter_map(|k| st.progressions.get(k).map(progression_json))
            .collect();
        let total = items.len() as u64;
        return (
            200,
            Json::obj(vec![
                (
                    "pagination",
                    Json::obj(vec![
                        ("total", Json::u64(total)),
                        ("next_cursor", Json::Null),
                        ("previous_cursor", Json::Null),
                    ]),
                ),
                ("items", Json::Arr(items)),
            ])
            .to_string(),
        );
    }

    let tail = clean_path
        .strip_prefix("/game/v1/player/progressions")
        .or_else(|| clean_path.strip_prefix("/game/player/progressions"))
        .unwrap_or("");
    let parts: Vec<&str> = tail.split('/').filter(|s| !s.is_empty()).collect();

    match (
        method,
        parts.first().copied(),
        parts.get(1).copied(),
        parts.get(2).copied(),
    ) {
        ("GET", None, None, None) => {
            let mut keys: Vec<&String> = st.progressions.keys().collect();
            keys.sort_unstable();
            let items: Vec<Json> = keys
                .into_iter()
                .filter_map(|k| st.progressions.get(k).map(progression_json))
                .collect();
            let total = items.len() as u64;
            (
                200,
                Json::obj(vec![
                    (
                        "pagination",
                        Json::obj(vec![
                            ("total", Json::u64(total)),
                            ("next_cursor", Json::Null),
                            ("previous_cursor", Json::Null),
                        ]),
                    ),
                    ("items", Json::Arr(items)),
                ])
                .to_string(),
            )
        }
        ("GET", Some(raw_key), None, None) => {
            let key = clamp_key(raw_key);
            match st.progressions.get(&key) {
                Some(p) => (200, progression_json(p).to_string()),
                None => (404, error_json("progression not found")),
            }
        }
        ("POST", Some(raw_key), Some("points"), None) => {
            let key = clamp_key(raw_key);
            let req = Json::parse(body).unwrap_or(Json::Null);
            let amount = req.get_u64("amount").unwrap_or(0);
            if !st.progressions.contains_key(&key) && st.progressions.len() >= MAX_PROGRESSIONS {
                return (400, error_json("progression limit reached"));
            }
            let entry = st
                .progressions
                .entry(key.clone())
                .or_insert(ProgressionEntry {
                    key,
                    points: 0,
                    step: 1,
                    previous_threshold: 0,
                    next_threshold: PROGRESSION_STEP_SIZE,
                });
            entry.points = entry.points.saturating_add(amount);
            let new_step = entry.points / PROGRESSION_STEP_SIZE + 1;
            if new_step > entry.step {
                entry.step = new_step;
                entry.previous_threshold = (new_step - 1).saturating_mul(PROGRESSION_STEP_SIZE);
                entry.next_threshold = new_step.saturating_mul(PROGRESSION_STEP_SIZE);
            }
            let out = progression_json(entry).to_string();
            persist(&st, &me.player_ulid);
            (200, out)
        }
        ("POST", Some(raw_key), Some("points"), Some("subtract")) => {
            let key = clamp_key(raw_key);
            let req = Json::parse(body).unwrap_or(Json::Null);
            let amount = req.get_u64("amount").unwrap_or(0);
            let Some(entry) = st.progressions.get_mut(&key) else {
                return (404, error_json("progression not found"));
            };
            // LootLocker rule: players cannot drop below their current step's previous_threshold.
            entry.points = entry
                .points
                .saturating_sub(amount)
                .max(entry.previous_threshold);
            let out = progression_json(entry).to_string();
            persist(&st, &me.player_ulid);
            (200, out)
        }
        ("DELETE", Some(raw_key), None, None) => {
            let key = clamp_key(raw_key);
            st.progressions.remove(&key);
            persist(&st, &me.player_ulid);
            (204, String::new())
        }
        _ => (404, error_json("progression endpoint not found")),
    }
}

/// Handles read-only `GET /game/v1/metadata/*`.
pub fn handle_metadata(method: &str) -> (u16, String) {
    if method != "GET" {
        return (405, error_json("method not allowed"));
    }
    (
        200,
        Json::obj(vec![
            ("entries", Json::Arr(Vec::new())),
            (
                "pagination",
                Json::obj(vec![
                    ("total", Json::int(0)),
                    ("next_cursor", Json::Null),
                    ("previous_cursor", Json::Null),
                ]),
            ),
        ])
        .to_string(),
    )
}

/// Handles `POST /game/v1/triggers` (benign acknowledgement; never grants store assets).
pub fn handle_triggers(method: &str) -> (u16, String) {
    if method != "POST" {
        return (405, error_json("method not allowed"));
    }
    (
        200,
        Json::obj(vec![
            ("success", Json::Bool(true)),
            ("xp", Json::int(0)),
            ("level", Json::int(1)),
            ("granted_assets", Json::Arr(Vec::new())),
        ])
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_files_persist_and_reload_from_disk() {
        let dir =
            std::env::temp_dir().join(format!("peerparty_ll_files_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ulid = "01PP0000000000000000000001";

        let mut saved = StoreState {
            next_file_id: 2,
            ..StoreState::default()
        };
        let payload = b"save-slot-payload";
        write_file_blob(&dir, ulid, 1, payload);
        saved.files.insert(
            1,
            PlayerFileEntry {
                id: 1,
                name: "slot1.sav".to_string(),
                purpose: "save_game".to_string(),
                public: false,
                revision: 2,
                revision_id: "rev-1-2".to_string(),
                size: payload.len(),
                content_b64: base64(payload),
            },
        );
        persist_to_dir(&saved, &dir, ulid);

        let mut loaded = StoreState {
            next_file_id: 1,
            ..StoreState::default()
        };
        load_from_dir(&mut loaded, &dir, ulid);

        assert_eq!(loaded.next_file_id, 2);
        let file = loaded.files.get(&1).expect("persisted file reloaded");
        assert_eq!(file.name, "slot1.sav");
        assert_eq!(file.purpose, "save_game");
        assert_eq!(file.revision, 2);
        assert_eq!(file.revision_id, "rev-1-2");
        assert_eq!(file.size, payload.len());
        assert_eq!(file.content_b64, base64(payload));

        remove_file_blob(&dir, ulid, 1);
        assert!(!file_blob_path(&dir, ulid, 1).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_handles_huge_progression_step_without_overflow() {
        let dir =
            std::env::temp_dir().join(format!("peerparty_ll_prog_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let ulid = "01PP0000000000000000000002";
        let path = store_path_in(&dir, ulid);
        let json = format!(
            r#"{{"progressions":[{{"key":"xp","points":{},"step":{}}}]}}"#,
            u64::MAX,
            u64::MAX
        );
        std::fs::write(&path, json).expect("write test store");

        let mut loaded = StoreState::default();
        load_from_dir(&mut loaded, &dir, ulid);
        let prog = loaded.progressions.get("xp").expect("loaded progression");
        assert_eq!(prog.points, u64::MAX);
        assert_eq!(prog.next_threshold, u64::MAX);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
