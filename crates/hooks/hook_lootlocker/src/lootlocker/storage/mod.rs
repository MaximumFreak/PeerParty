//! Local disk-persisted Player Storage (KV), Player Files, Leaderboards,
//! Progressions, Metadata, and benign Triggers for the LootLocker LAN stand-in.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use peerparty_base::sync::traced::Mutex;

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

#[derive(Clone, Debug)]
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
    rev: u64,
    kv: HashMap<String, KvEntry>,
    next_file_id: u64,
    files: BTreeMap<u64, PlayerFileEntry>,
    leaderboards: HashMap<String, HashMap<String, LeaderboardScore>>,
    progressions: HashMap<String, ProgressionEntry>,
}

fn state() -> &'static Mutex<StoreState> {
    static STATE: OnceLock<Mutex<StoreState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("lootlocker.storage", StoreState::default()))
}

fn persist_lock() -> &'static Mutex<HashMap<String, u64>> {
    static LOCK: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new("lootlocker.storage.persist", HashMap::new()))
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

fn write_file_blob(dir: &Path, player_ulid: &str, id: u64, bytes: &[u8]) -> std::io::Result<()> {
    let path = file_blob_path(dir, player_ulid, id);
    crate::util::local_store::write_atomic(&path, bytes).inspect_err(|e| {
        peerparty_hook_rt::log!("lootlocker storage: write blob failed: {e}");
    })
}

fn remove_file_blob(dir: &Path, player_ulid: &str, id: u64) {
    let _ = std::fs::remove_file(file_blob_path(dir, player_ulid, id));
}

use crate::util::baas::clamp_trimmed_chars;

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
    let Ok(text) =
        crate::util::local_store::read_to_string_bounded(&path, MAX_STORE_FILE_BYTES as u64)
    else {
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
        let bytes = match crate::util::local_store::read_bounded(&blob_path, MAX_FILE_BYTES as u64)
        {
            Ok(b) => b,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && item.get_u64("size").unwrap_or(1) == 0 =>
            {
                Vec::new()
            }
            Err(_) => continue,
        };
        let name = item
            .get_str("name")
            .map(|s| clamp_trimmed_chars(s, MAX_KEY_LEN))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("file_{id}.bin"));
        let purpose = item
            .get_str("purpose")
            .map(|s| clamp_trimmed_chars(s, MAX_KEY_LEN))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "save_game".to_string());
        let public = item.get_bool("public").unwrap_or(false);
        let revision = item.get_u64("revision").unwrap_or(1).max(1);
        let revision_id = item
            .get_str("revision_id")
            .map(|s| clamp_trimmed_chars(s, MAX_KEY_LEN))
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

fn persist_doc_rev_locked(
    revs: &mut HashMap<String, u64>,
    player_ulid: &str,
    rev: u64,
    doc: &str,
) -> Result<(), u16> {
    let Some(dir) = config::store_dir() else {
        return Ok(());
    };
    if revs.get(player_ulid).copied().unwrap_or(0) >= rev {
        return Ok(());
    }
    persist_doc(&dir, player_ulid, doc)?;
    revs.insert(player_ulid.to_string(), rev);
    Ok(())
}

fn serialize_store(st: &StoreState) -> String {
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

    let files_arr: Vec<Json> = st
        .files
        .values()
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

    Json::obj(vec![
        ("kv", Json::Arr(kv_arr)),
        ("progressions", Json::Arr(prog_arr)),
        ("next_file_id", Json::u64(st.next_file_id)),
        ("files", Json::Arr(files_arr)),
        ("leaderboards", Json::Obj(boards_obj)),
    ])
    .to_string()
}

fn persist_doc(dir: &Path, player_ulid: &str, doc: &str) -> Result<(), u16> {
    if doc.len() > MAX_STORE_FILE_BYTES {
        return Err(413);
    }
    let path = store_path_in(dir, player_ulid);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = crate::util::local_store::write_atomic(&path, doc.as_bytes()) {
        peerparty_hook_rt::log!("lootlocker storage: write store failed: {e}");
        return Err(500);
    }
    Ok(())
}

#[cfg(test)]
fn persist_to_dir(st: &StoreState, dir: &Path, player_ulid: &str) -> Result<(), u16> {
    let doc = serialize_store(st);
    persist_doc(dir, player_ulid, &doc)
}

fn kv_entry_json(k: &str, entry: &KvEntry) -> Json {
    Json::obj(vec![
        ("key", Json::str(k)),
        ("value", Json::str(&entry.value)),
        ("is_public", Json::Bool(entry.is_public)),
        ("order", Json::int(entry.order)),
    ])
}

fn kv_payload_json(st: &StoreState, filter_key: Option<&str>) -> String {
    let mut items = Vec::new();
    if let Some(want) = filter_key {
        if let Some((k, entry)) = st.kv.get_key_value(want) {
            items.push(kv_entry_json(k, entry));
        }
    } else {
        let mut entries: Vec<(&str, &KvEntry)> =
            st.kv.iter().map(|(k, e)| (k.as_str(), e)).collect();
        entries.sort_unstable_by_key(|(k, _)| *k);
        for (k, entry) in entries {
            items.push(kv_entry_json(k, entry));
        }
    }
    Json::obj(vec![
        ("success", Json::Bool(true)),
        ("payload", Json::Arr(items)),
    ])
    .to_string()
}

type KvUndo = Vec<(String, Option<KvEntry>)>;

fn rollback_kv(st: &mut StoreState, undo: KvUndo) {
    for (k, prev) in undo.into_iter().rev() {
        match prev {
            Some(old) => {
                st.kv.insert(k, old);
            }
            None => {
                st.kv.remove(&k);
            }
        }
    }
}

fn apply_kv_batch(
    st: &mut StoreState,
    entries: &[&Json],
) -> Result<(u64, String, KvUndo), (u16, String)> {
    let mut staged: Vec<(String, KvEntry)> = Vec::with_capacity(entries.len());
    let mut new_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    for item in entries {
        let Some(raw_k) = item.get_str("key") else {
            continue;
        };
        let k = clamp_trimmed_chars(raw_k, MAX_KEY_LEN);
        if k.is_empty() {
            continue;
        }
        let val = item.get_str("value").unwrap_or("");
        if val.len() > MAX_VALUE_BYTES {
            return Err((413, error_json("storage value exceeds maximum size")));
        }
        if !st.kv.contains_key(&k) {
            if st.kv.len() + new_keys.len() >= MAX_KV {
                if !new_keys.contains(&k) {
                    return Err((400, error_json("storage key limit reached")));
                }
            } else {
                new_keys.insert(k.clone());
            }
        }
        staged.push((
            k,
            KvEntry {
                value: val.to_string(),
                is_public: item.get_bool("is_public").unwrap_or(false),
                order: item.get("order").as_i64().unwrap_or(0),
            },
        ));
    }

    // Apply temporarily so `serialize_store` checks the exact post-write document size;
    // roll back completely if the serialized store exceeds `MAX_STORE_FILE_BYTES`.
    let mut undo: KvUndo = Vec::with_capacity(staged.len());
    for (k, entry) in staged {
        let prev = st.kv.insert(k.clone(), entry);
        undo.push((k, prev));
    }
    let doc = serialize_store(st);
    if doc.len() > MAX_STORE_FILE_BYTES {
        rollback_kv(st, undo);
        return Err((413, error_json("storage store exceeds maximum size")));
    }
    st.rev = st.rev.saturating_add(1);
    Ok((st.rev, doc, undo))
}

/// Handles `GET`/`POST`/`DELETE` `/game/v1/player/storage` (and `/game/player/storage`).
pub fn handle_player_storage(method: &str, raw_path: &str, body: &str) -> (u16, String) {
    let me = local_identity();

    match method {
        "GET" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
            ensure_loaded(&mut st, &me.player_ulid);
            let key = query_param(raw_path, "key").map(|k| clamp_trimmed_chars(&k, MAX_KEY_LEN));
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

            // Hold `persist_lock` across mutation, disk write, and rollback (strict order:
            // `lootlocker.storage.persist` -> `lootlocker.storage`) while dropping `state()`
            // across disk I/O so readers never block on persistence.
            let mut revs = lock_ordered(
                persist_lock(),
                LockLevel::SdkPersist,
                "lootlocker.storage.persist",
            );
            let (rev, doc, undo, resp) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
                let (rev, doc, undo) = match apply_kv_batch(&mut st, &entries) {
                    Ok(applied) => applied,
                    Err(err) => return err,
                };
                let resp = kv_payload_json(&st, None);
                (rev, doc, undo, resp)
            };
            if let Err(code) = persist_doc_rev_locked(&mut revs, &me.player_ulid, rev, &doc) {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                if st.rev == rev && st.loaded_for.as_deref() == Some(&me.player_ulid) {
                    rollback_kv(&mut st, undo);
                }
                let msg = if code == 413 {
                    "storage store exceeds maximum size"
                } else {
                    "failed to persist storage"
                };
                return (code, error_json(msg));
            }
            (200, resp)
        }
        "DELETE" => {
            let Some(key) = query_param(raw_path, "key")
                .map(|k| clamp_trimmed_chars(&k, MAX_KEY_LEN))
                .filter(|k| !k.is_empty())
            else {
                return (400, error_json("missing key query parameter"));
            };
            let mut revs = lock_ordered(
                persist_lock(),
                LockLevel::SdkPersist,
                "lootlocker.storage.persist",
            );
            let (prev, rev, doc, resp) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
                let prev = st.kv.remove(&key);
                st.rev = st.rev.saturating_add(1);
                let rev = st.rev;
                let doc = serialize_store(&st);
                let resp = kv_payload_json(&st, None);
                (prev, rev, doc, resp)
            };
            if let Err(code) = persist_doc_rev_locked(&mut revs, &me.player_ulid, rev, &doc) {
                if let Some(old) = prev {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                    if st.rev == rev && st.loaded_for.as_deref() == Some(&me.player_ulid) {
                        st.kv.insert(key, old);
                    }
                }
                return (code, error_json("failed to persist player storage"));
            }
            (200, resp)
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

enum FileBlobOp<'a> {
    Write {
        bytes: &'a [u8],
        prev_b64: Option<&'a str>,
    },
    Delete,
}

fn persist_file_change_locked(
    revs: &mut HashMap<String, u64>,
    player_ulid: &str,
    rev: u64,
    doc: &str,
    file_id: u64,
    blob_op: FileBlobOp<'_>,
) -> Result<(), u16> {
    let Some(dir) = config::store_dir() else {
        return Ok(());
    };
    if revs.get(player_ulid).copied().unwrap_or(0) >= rev {
        return Ok(());
    }
    if let FileBlobOp::Write { bytes, .. } = blob_op
        && write_file_blob(&dir, player_ulid, file_id, bytes).is_err()
    {
        return Err(500);
    }
    if let Err(code) = persist_doc(&dir, player_ulid, doc) {
        if let FileBlobOp::Write { prev_b64, .. } = blob_op {
            if let Some(old_bytes) = prev_b64.and_then(crate::util::encoding::base64_decode) {
                let _ = write_file_blob(&dir, player_ulid, file_id, &old_bytes);
            } else if prev_b64.is_none() {
                remove_file_blob(&dir, player_ulid, file_id);
            }
        }
        return Err(code);
    }
    if matches!(blob_op, FileBlobOp::Delete) {
        remove_file_blob(&dir, player_ulid, file_id);
    }
    revs.insert(player_ulid.to_string(), rev);
    Ok(())
}

/// Handles `/game/player/files*` and `/game/v1/player/files*`.
pub fn handle_player_files(method: &str, clean_path: &str, body_bytes: &[u8]) -> (u16, String) {
    let tail = clean_path
        .strip_prefix("/game/v1/player/files")
        .or_else(|| clean_path.strip_prefix("/game/player/files"))
        .unwrap_or("");
    let me = local_identity();

    match (method, tail) {
        ("GET", "" | "/") => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
            ensure_loaded(&mut st, &me.player_ulid);
            let items: Vec<Json> = st.files.values().map(file_entry_json).collect();
            (
                200,
                Json::obj(vec![("items", Json::Arr(items))]).to_string(),
            )
        }
        ("GET", rest) if rest.starts_with('/') => {
            let Ok(id) = rest.trim_start_matches('/').parse::<u64>() else {
                return (400, error_json("invalid file id"));
            };
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
            ensure_loaded(&mut st, &me.player_ulid);
            match st.files.get(&id) {
                Some(f) => (200, file_entry_json(f).to_string()),
                None => (404, error_json("file not found")),
            }
        }
        ("POST", "" | "/") => {
            if body_bytes.len() > MAX_FILE_BYTES {
                return (413, error_json("file exceeds maximum size"));
            }
            let mut revs = lock_ordered(
                persist_lock(),
                LockLevel::SdkPersist,
                "lootlocker.storage.persist",
            );
            let (id, rev, doc, out) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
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
                    .map(|s| clamp_trimmed_chars(s, MAX_KEY_LEN))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("file_{id}.bin"));
                let purpose = parsed
                    .as_ref()
                    .and_then(|j| j.get_str("purpose"))
                    .map(|s| clamp_trimmed_chars(s, MAX_KEY_LEN))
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
                st.rev = st.rev.saturating_add(1);
                let rev = st.rev;
                let doc = serialize_store(&st);
                (id, rev, doc, out)
            };
            if let Err(code) = persist_file_change_locked(
                &mut revs,
                &me.player_ulid,
                rev,
                &doc,
                id,
                FileBlobOp::Write {
                    bytes: body_bytes,
                    prev_b64: None,
                },
            ) {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                if st.rev == rev && st.loaded_for.as_deref() == Some(&me.player_ulid) {
                    st.files.remove(&id);
                }
                let msg = if code == 413 {
                    "storage store exceeds maximum size"
                } else {
                    "failed to persist player files"
                };
                return (code, error_json(msg));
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
            let mut revs = lock_ordered(
                persist_lock(),
                LockLevel::SdkPersist,
                "lootlocker.storage.persist",
            );
            let (prev, rev, doc, out) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
                let Some(existing) = st.files.get_mut(&id) else {
                    return (404, error_json("file not found"));
                };
                let next_rev = existing.revision.saturating_add(1);
                let updated = PlayerFileEntry {
                    id,
                    name: existing.name.clone(),
                    purpose: existing.purpose.clone(),
                    public: existing.public,
                    revision: next_rev,
                    revision_id: format!("rev-{id}-{next_rev}"),
                    size: body_bytes.len(),
                    content_b64: base64(body_bytes),
                };
                let out = file_entry_json(&updated).to_string();
                let prev = std::mem::replace(existing, updated);
                st.rev = st.rev.saturating_add(1);
                let rev = st.rev;
                let doc = serialize_store(&st);
                (prev, rev, doc, out)
            };
            if let Err(code) = persist_file_change_locked(
                &mut revs,
                &me.player_ulid,
                rev,
                &doc,
                id,
                FileBlobOp::Write {
                    bytes: body_bytes,
                    prev_b64: Some(prev.content_b64.as_str()),
                },
            ) {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                if st.rev == rev && st.loaded_for.as_deref() == Some(&me.player_ulid) {
                    st.files.insert(id, prev);
                }
                let msg = if code == 413 {
                    "storage store exceeds maximum size"
                } else {
                    "failed to persist player files"
                };
                return (code, error_json(msg));
            }
            (200, out)
        }
        ("DELETE", rest) if rest.starts_with('/') => {
            let Ok(id) = rest.trim_start_matches('/').parse::<u64>() else {
                return (400, error_json("invalid file id"));
            };
            let mut revs = lock_ordered(
                persist_lock(),
                LockLevel::SdkPersist,
                "lootlocker.storage.persist",
            );
            let pending = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
                st.files.remove(&id).map(|old| {
                    st.rev = st.rev.saturating_add(1);
                    let rev = st.rev;
                    let doc = serialize_store(&st);
                    (old, rev, doc)
                })
            };
            if let Some((old, rev, doc)) = pending
                && let Err(code) = persist_file_change_locked(
                    &mut revs,
                    &me.player_ulid,
                    rev,
                    &doc,
                    id,
                    FileBlobOp::Delete,
                )
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                if st.rev == rev && st.loaded_for.as_deref() == Some(&me.player_ulid) {
                    st.files.insert(id, old);
                }
                return (code, error_json("failed to persist player files"));
            }
            (204, String::new())
        }
        _ => (404, error_json("player files endpoint not found")),
    }
}

mod leaderboards;
pub use leaderboards::{
    handle_leaderboards, handle_metadata, handle_progressions, handle_triggers,
};

#[cfg(test)]
mod tests;
