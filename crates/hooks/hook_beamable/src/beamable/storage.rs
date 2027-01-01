//! Beamable Stats, Cloud Saving, Content Manifest, and read-only LiveOps stubs.
//!
//! Player stats and cloud save objects persist atomically to disk under
//! `config::storage_dir()` so saves survive restarts in local LAN play.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::{error_json, local_identity, unix_secs};
use super::config;

/// Bounds on untrusted stat/cloud-save payloads.
const MAX_STAT_OBJECTS: usize = 256;
const MAX_STAT_KEYS: usize = 2048;
const MAX_STAT_KEY_LEN: usize = 256;
const MAX_STAT_VALUE_LEN: usize = 16 * 1024;
const MAX_SAVE_OBJECTS: usize = 512;
const MAX_SAVE_BLOB_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
struct SaveEntry {
    key: String,
    size: u64,
    last_modified: i64,
    etag: String,
}

#[derive(Default)]
struct StorageState {
    loaded_stats: bool,
    stats_rev: u64,
    /// Map of `object_id` (e.g. `client.public.player.<tag>`) -> stat map.
    stats: BTreeMap<String, BTreeMap<String, String>>,
    /// Cloud save manifest entries keyed by sanitized `objectKey`.
    saves: BTreeMap<String, SaveEntry>,
    loaded_saves: bool,
    saves_rev: u64,
}

fn state() -> &'static Mutex<StorageState> {
    static STATE: OnceLock<Mutex<StorageState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("beamable.storage", StorageState::default()))
}

fn stats_persist_lock() -> &'static Mutex<u64> {
    static LOCK: OnceLock<Mutex<u64>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new("beamable.storage.stats.persist", 0))
}

fn saves_persist_lock() -> &'static Mutex<u64> {
    static LOCK: OnceLock<Mutex<u64>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new("beamable.storage.saves.persist", 0))
}

fn stats_file_path() -> Option<PathBuf> {
    Some(config::storage_dir()?.join("stats.json"))
}

fn saves_dir() -> Option<PathBuf> {
    Some(config::storage_dir()?.join("cloudsave"))
}

fn trim_object_key(raw: &str) -> Option<&str> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.len() > 240 || trimmed.contains("..") || trimmed.contains('\\')
    {
        None
    } else {
        Some(trimmed)
    }
}

fn sanitize_object_key(raw: &str) -> Option<String> {
    let trimmed = trim_object_key(raw)?;
    let clean: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() { None } else { Some(clean) }
}

fn blob_file_name(key: &str) -> Option<String> {
    let trimmed = trim_object_key(key)?;
    let slash_count = trimmed.bytes().filter(|&b| b == b'/').count();
    let mut flat = String::with_capacity(trimmed.len() + slash_count * 2 + 4);
    for c in trimmed.chars() {
        if c == '/' {
            flat.push_str("%2F");
        } else if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
            flat.push(c);
        } else {
            flat.push('_');
        }
    }
    flat.push_str(".bin");
    Some(flat)
}

fn blob_path_for(key: &str) -> Option<PathBuf> {
    Some(saves_dir()?.join(blob_file_name(key)?))
}

use crate::util::local_store::write_atomic as atomic_write;

fn load_stats_from_disk() -> BTreeMap<String, BTreeMap<String, String>> {
    let mut stats = BTreeMap::new();
    let Some(path) = stats_file_path() else {
        return stats;
    };
    let Ok(text) =
        crate::util::local_store::read_to_string_bounded(&path, MAX_SAVE_BLOB_BYTES as u64)
    else {
        return stats;
    };
    let Some(root) = Json::parse(&text) else {
        return stats;
    };
    for (obj_id, val) in root.as_obj() {
        if stats.len() >= MAX_STAT_OBJECTS && !stats.contains_key(obj_id) {
            break;
        }
        let mut map = BTreeMap::new();
        for (k, v) in val.as_obj() {
            if map.len() >= MAX_STAT_KEYS && !map.contains_key(k) {
                break;
            }
            if let Some(s) = v.as_str() {
                map.insert(k.clone(), s.to_string());
            }
        }
        stats.insert(obj_id.clone(), map);
    }
    stats
}

fn lock_stats_loaded() -> crate::sys::lock_order::OrderedGuard<
    peerparty_core::sync::traced::MutexGuard<'static, StorageState>,
> {
    crate::util::local_store::lock_loaded(
        state(),
        "beamable.storage",
        |st| st.loaded_stats,
        load_stats_from_disk,
        |st, stats| {
            st.loaded_stats = true;
            st.stats = stats;
            st.stats_rev = st.stats_rev.saturating_add(1);
        },
    )
}

fn snapshot_stats(st: &StorageState) -> String {
    let mut top = Vec::with_capacity(st.stats.len());
    for (obj_id, map) in &st.stats {
        let pairs: Vec<(String, Json)> =
            map.iter().map(|(k, v)| (k.clone(), Json::str(v))).collect();
        top.push((obj_id.clone(), Json::Obj(pairs)));
    }
    Json::Obj(top).to_string()
}

fn write_stats_snapshot(rev: u64, bytes: &str) -> std::io::Result<()> {
    if bytes.len() > MAX_SAVE_BLOB_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "stats snapshot exceeds limit",
        ));
    }
    let Some(path) = stats_file_path() else {
        return Ok(());
    };
    let mut last_rev = lock_ordered(
        stats_persist_lock(),
        LockLevel::SdkState,
        "beamable.storage.stats.persist",
    );
    if rev <= *last_rev {
        return Ok(());
    }
    atomic_write(&path, bytes.as_bytes())?;
    *last_rev = rev;
    Ok(())
}

fn load_saves_from_disk() -> BTreeMap<String, SaveEntry> {
    let mut saves = BTreeMap::new();
    let Some(dir) = saves_dir() else {
        return saves;
    };
    let manifest_path = dir.join("manifest.json");
    let Ok(text) = crate::util::local_store::read_to_string_bounded(
        &manifest_path,
        MAX_SAVE_BLOB_BYTES as u64,
    ) else {
        return saves;
    };
    let Some(root) = Json::parse(&text) else {
        return saves;
    };
    for item in root.get("manifest").as_arr() {
        if let Some(key) = item.get_str("key")
            && let Some(clean) = sanitize_object_key(key)
        {
            if saves.len() >= MAX_SAVE_OBJECTS && !saves.contains_key(&clean) {
                break;
            }
            let size = item.get("size").as_u64().unwrap_or(0);
            let last_modified = item.get("lastModified").as_i64().unwrap_or(0);
            let etag = item.get_str("eTag").unwrap_or("").to_string();
            saves.insert(
                clean.clone(),
                SaveEntry {
                    key: clean,
                    size,
                    last_modified,
                    etag,
                },
            );
        }
    }
    saves
}

fn lock_saves_loaded() -> crate::sys::lock_order::OrderedGuard<
    peerparty_core::sync::traced::MutexGuard<'static, StorageState>,
> {
    crate::util::local_store::lock_loaded(
        state(),
        "beamable.storage",
        |st| st.loaded_saves,
        load_saves_from_disk,
        |st, saves| {
            st.loaded_saves = true;
            st.saves = saves;
            st.saves_rev = st.saves_rev.saturating_add(1);
        },
    )
}

fn manifest_json(st: &StorageState, player_id: i64) -> Json {
    let items: Vec<Json> = st
        .saves
        .values()
        .map(|e| {
            Json::obj(vec![
                ("key", Json::str(&e.key)),
                ("size", Json::int(e.size as i64)),
                ("lastModified", Json::int(e.last_modified)),
                ("eTag", Json::str(&e.etag)),
                ("bucketName", Json::str("peerparty-lan")),
            ])
        })
        .collect();
    Json::obj(vec![
        ("id", Json::str(format!("manifest-{player_id}"))),
        ("created", Json::int(unix_secs())),
        ("replacement", Json::Bool(false)),
        ("manifest", Json::Arr(items)),
    ])
}

fn write_manifest_snapshot_locked(
    last_rev: &mut u64,
    rev: u64,
    bytes: &str,
) -> std::io::Result<()> {
    let Some(dir) = saves_dir() else {
        return Ok(());
    };
    if rev <= *last_rev {
        return Ok(());
    }
    atomic_write(&dir.join("manifest.json"), bytes.as_bytes())?;
    *last_rev = rev;
    Ok(())
}

fn write_manifest_snapshot(rev: u64, bytes: &str) -> std::io::Result<()> {
    if saves_dir().is_none() {
        return Ok(());
    }
    let mut last_rev = lock_ordered(
        saves_persist_lock(),
        LockLevel::SdkPersist,
        "beamable.storage.saves.persist",
    );
    write_manifest_snapshot_locked(&mut last_rev, rev, bytes)
}

fn extract_tag_from_object_id(object_id: &str, fallback: i64) -> i64 {
    object_id
        .rsplit('.')
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(fallback)
}

fn parse_wanted_stats(query: Option<&str>) -> Vec<String> {
    query
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("stats=")))
        .map(|v| {
            v.split(',')
                .filter(|s| !s.is_empty())
                .map(crate::util::http::url_decode)
                .collect()
        })
        .unwrap_or_default()
}

fn filter_stats_map(map: &BTreeMap<String, String>, wanted: &[String]) -> Json {
    let pairs: Vec<(String, Json)> = map
        .iter()
        .filter(|(k, _)| wanted.is_empty() || wanted.iter().any(|w| w == k.as_str()))
        .map(|(k, v)| (k.clone(), Json::str(v)))
        .collect();
    Json::Obj(pairs)
}

/// Handles `/object/stats/{objectId}/*` and `/basic/stats/*`.
pub fn handle_stats(method: &str, path: &str, body: &str) -> (u16, String) {
    let (local_tag, _) = local_identity();
    let (clean, query) = match path.split_once('?') {
        Some((c, q)) => (c, Some(q)),
        None => (path, None),
    };
    let clean = clean.trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();

    let mut st = lock_stats_loaded();

    match (method, segs.as_slice()) {
        ("GET", ["object", "stats", object_id])
        | ("GET", ["object", "stats", object_id, "client"]) => {
            let tag = extract_tag_from_object_id(object_id, local_tag);
            let empty = BTreeMap::new();
            let map = st.stats.get(*object_id).unwrap_or(&empty);
            let wanted = parse_wanted_stats(query);
            let stats_json = filter_stats_map(map, &wanted);
            (
                200,
                Json::obj(vec![("id", Json::int(tag)), ("stats", stats_json)]).to_string(),
            )
        }
        ("POST", ["object", "stats", object_id])
        | ("POST", ["object", "stats", object_id, "client"])
        | ("POST", ["object", "stats", object_id, "client", "stringlist"]) => {
            if object_id.len() > MAX_STAT_KEY_LEN {
                return (
                    400,
                    error_json(400, "ERR_INVALID_KEY", "stat object id too long"),
                );
            }
            if let Some(parsed) = Json::parse(body) {
                if st.stats.len() >= MAX_STAT_OBJECTS && !st.stats.contains_key(*object_id) {
                    return (
                        429,
                        error_json(429, "ERR_LIMIT_REACHED", "stat object limit reached"),
                    );
                }
                let prev_entry = st.stats.get(*object_id).cloned();
                let prev_rev = st.stats_rev;
                let map = st.stats.entry((*object_id).to_string()).or_default();
                for (k, v) in parsed.get("set").as_obj() {
                    if k.len() > MAX_STAT_KEY_LEN {
                        continue;
                    }
                    if map.len() >= MAX_STAT_KEYS && !map.contains_key(k) {
                        break;
                    }
                    let val_str = v
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string());
                    if val_str.len() <= MAX_STAT_VALUE_LEN {
                        map.insert(k.clone(), val_str);
                    }
                }
                for (k, v) in parsed.get("add").as_obj() {
                    if k.len() > MAX_STAT_KEY_LEN {
                        continue;
                    }
                    if map.len() >= MAX_STAT_KEYS && !map.contains_key(k) {
                        break;
                    }
                    let delta = v
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .or_else(|| v.as_f64())
                        .unwrap_or(0.0);
                    let prev = map
                        .get(k)
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(0.0);
                    let sum = prev + delta;
                    if !delta.is_finite() || !prev.is_finite() || !sum.is_finite() {
                        continue;
                    }
                    let rounded = sum.round();
                    let formatted = if (sum - rounded).abs() < 1e-9
                        && rounded >= i64::MIN as f64
                        && rounded <= i64::MAX as f64
                    {
                        format!("{}", rounded as i64)
                    } else {
                        format!("{sum}")
                    };
                    map.insert(k.clone(), formatted);
                }
                st.stats_rev = st.stats_rev.saturating_add(1);
                let my_rev = st.stats_rev;
                let snap = snapshot_stats(&st);
                drop(st);
                if let Err(e) = write_stats_snapshot(my_rev, &snap) {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.storage");
                    if st.stats_rev == my_rev {
                        st.stats_rev = prev_rev;
                        match prev_entry {
                            Some(entry) => {
                                st.stats.insert((*object_id).to_string(), entry);
                            }
                            None => {
                                st.stats.remove(*object_id);
                            }
                        }
                    }
                    return (
                        500,
                        error_json(500, "ERR_STORAGE_IO", &format!("stats persist failed: {e}")),
                    );
                }
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        ("DELETE", ["object", "stats", object_id]) => {
            let pending = if let Some(parsed) = Json::parse(body)
                && st.stats.contains_key(*object_id)
            {
                let prev_entry = st.stats.get(*object_id).cloned();
                let prev_rev = st.stats_rev;
                if let Some(map) = st.stats.get_mut(*object_id) {
                    for item in parsed.get("stats").as_arr() {
                        if let Some(k) = item.as_str() {
                            map.remove(k);
                        }
                    }
                }
                st.stats_rev = st.stats_rev.saturating_add(1);
                Some((st.stats_rev, prev_rev, prev_entry, snapshot_stats(&st)))
            } else {
                None
            };
            drop(st);
            if let Some((my_rev, prev_rev, prev_entry, snap)) = pending
                && let Err(e) = write_stats_snapshot(my_rev, &snap)
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.storage");
                if st.stats_rev == my_rev {
                    st.stats_rev = prev_rev;
                    if let Some(entry) = prev_entry {
                        st.stats.insert((*object_id).to_string(), entry);
                    }
                }
                return (
                    500,
                    error_json(500, "ERR_STORAGE_IO", &format!("stats persist failed: {e}")),
                );
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        ("GET", ["basic", "stats", "client", "batch"]) | ("POST", ["basic", "stats", "batch"]) => {
            const MAX_BATCH_IDS: usize = 128;
            let mut ids: Vec<String> = query
                .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("objectIds=")))
                .unwrap_or("")
                .split(',')
                .filter(|s| !s.is_empty())
                .take(MAX_BATCH_IDS)
                .map(String::from)
                .collect();
            if ids.is_empty()
                && let Some(parsed) = Json::parse(body)
            {
                let field = parsed.get("objectIds");
                if let Some(csv) = field.as_str() {
                    ids.extend(
                        csv.split(',')
                            .filter(|s| !s.is_empty())
                            .take(MAX_BATCH_IDS)
                            .map(String::from),
                    );
                } else {
                    for item in field.as_arr().iter().take(MAX_BATCH_IDS) {
                        if let Some(s) = item.as_str()
                            && !s.is_empty()
                        {
                            ids.push(s.to_string());
                        }
                    }
                }
            }
            let wanted = parse_wanted_stats(query);
            let mut results = Vec::with_capacity(ids.len());
            for raw_id in &ids {
                let tag = extract_tag_from_object_id(raw_id, local_tag);
                let empty = BTreeMap::new();
                let map = st.stats.get(raw_id.as_str()).unwrap_or(&empty);
                results.push(Json::obj(vec![
                    ("id", Json::int(tag)),
                    ("stats", filter_stats_map(map, &wanted)),
                ]));
            }
            (
                200,
                Json::obj(vec![("results", Json::Arr(results))]).to_string(),
            )
        }
        ("POST", ["basic", "stats", "search"])
        | ("POST", ["basic", "stats", "search", "extended"]) => (
            200,
            Json::obj(vec![("ids", Json::Arr(Vec::new()))]).to_string(),
        ),
        ("PUT" | "DELETE", ["basic", "stats", "subscribe"]) => (
            200,
            Json::obj(vec![("result", Json::str("ok"))]).to_string(),
        ),
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "stats endpoint not found"),
        ),
    }
}

/// Handles `/basic/cloudsaving/*` manifest & presigned URL endpoints.
pub fn handle_cloudsaving(method: &str, path: &str, body: &str, host: &str) -> (u16, String) {
    let (tag, _) = local_identity();
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let clean_host = if host.trim().is_empty() {
        "api.beamable.com".to_string()
    } else {
        config::normalize_host(host)
    };

    let mut st = lock_saves_loaded();

    match (method, clean) {
        ("GET", "/basic/cloudsaving") => (200, manifest_json(&st, tag).to_string()),
        (
            "POST",
            "/basic/cloudsaving/data/uploadURL"
            | "/basic/cloudsaving/data/uploadURLFromPortal"
            | "/basic/cloudsaving/data/downloadURL"
            | "/basic/cloudsaving/data/downloadURLFromPortal",
        ) => {
            let mut urls = Vec::new();
            if let Some(parsed) = Json::parse(body) {
                for req in parsed.get("request").as_arr().iter().take(MAX_SAVE_OBJECTS) {
                    if let Some(key) = req.get_str("objectKey")
                        && let Some(clean_key) = sanitize_object_key(key)
                    {
                        urls.push(Json::obj(vec![
                            ("objectKey", Json::str(&clean_key)),
                            (
                                "url",
                                Json::str(format!("https://{clean_host}/pp-cloudsave/{clean_key}")),
                            ),
                        ]));
                    }
                }
            }
            (
                200,
                Json::obj(vec![("response", Json::Arr(urls))]).to_string(),
            )
        }
        ("PUT", "/basic/cloudsaving/data/commitManifest") => {
            let now = unix_secs();
            let mut to_remove = Vec::new();
            let parsed_opt = Json::parse(body);
            if let Some(parsed) = parsed_opt {
                let mut prev_entries: Vec<(String, Option<SaveEntry>)> = Vec::new();
                let prev_rev = st.saves_rev;
                for req in parsed.get("request").as_arr().iter().take(MAX_SAVE_OBJECTS) {
                    if let Some(key) = req.get_str("objectKey")
                        && let Some(clean_key) = sanitize_object_key(key)
                    {
                        if req.get_bool("deleted") == Some(true) {
                            let old = st.saves.remove(&clean_key);
                            prev_entries.push((clean_key.clone(), old));
                            if let Some(p) = blob_path_for(&clean_key) {
                                to_remove.push(p);
                            }
                            continue;
                        }
                        if st.saves.len() >= MAX_SAVE_OBJECTS && !st.saves.contains_key(&clean_key)
                        {
                            continue;
                        }
                        let size = req
                            .get("sizeInBytes")
                            .as_u64()
                            .or_else(|| st.saves.get(&clean_key).map(|e| e.size))
                            .unwrap_or(0);
                        let lm = req.get("lastModified").as_i64().unwrap_or(now);
                        let etag = req
                            .get_str("checksum")
                            .map(String::from)
                            .unwrap_or_else(|| format!("etag-{lm}"));
                        let old = st.saves.insert(
                            clean_key.clone(),
                            SaveEntry {
                                key: clean_key.clone(),
                                size,
                                last_modified: lm,
                                etag,
                            },
                        );
                        prev_entries.push((clean_key, old));
                    }
                }
                st.saves_rev = st.saves_rev.saturating_add(1);
                let my_rev = st.saves_rev;
                let manifest_bytes = manifest_json(&st, tag).to_string();
                drop(st);
                finish_manifest_mutation(my_rev, prev_rev, prev_entries, manifest_bytes, to_remove)
            } else {
                (200, manifest_json(&st, tag).to_string())
            }
        }
        ("DELETE", "/basic/cloudsaving/data") => {
            let mut to_remove = Vec::new();
            if let Some(parsed) = Json::parse(body) {
                let mut prev_entries: Vec<(String, Option<SaveEntry>)> = Vec::new();
                let prev_rev = st.saves_rev;
                for req in parsed.get("request").as_arr().iter().take(MAX_SAVE_OBJECTS) {
                    if let Some(key) = req.get_str("objectKey")
                        && let Some(clean_key) = sanitize_object_key(key)
                    {
                        let old = st.saves.remove(&clean_key);
                        prev_entries.push((clean_key.clone(), old));
                        if let Some(p) = blob_path_for(&clean_key) {
                            to_remove.push(p);
                        }
                    }
                }
                st.saves_rev = st.saves_rev.saturating_add(1);
                let my_rev = st.saves_rev;
                let manifest_bytes = manifest_json(&st, tag).to_string();
                drop(st);
                finish_manifest_mutation(my_rev, prev_rev, prev_entries, manifest_bytes, to_remove)
            } else {
                (200, manifest_json(&st, tag).to_string())
            }
        }
        ("POST", "/basic/cloudsaving/data/replace")
        | ("PUT", "/basic/cloudsaving/data/move" | "/basic/cloudsaving/data/moveFromPortal") => {
            (200, manifest_json(&st, tag).to_string())
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "cloudsaving endpoint not found"),
        ),
    }
}

fn finish_manifest_mutation(
    my_rev: u64,
    prev_rev: u64,
    prev_entries: Vec<(String, Option<SaveEntry>)>,
    manifest_bytes: String,
    to_remove: Vec<std::path::PathBuf>,
) -> (u16, String) {
    if let Err(e) = write_manifest_snapshot(my_rev, &manifest_bytes) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.storage");
        if st.saves_rev == my_rev {
            st.saves_rev = prev_rev;
            for (k, old) in prev_entries.into_iter().rev() {
                match old {
                    Some(entry) => {
                        st.saves.insert(k, entry);
                    }
                    None => {
                        st.saves.remove(&k);
                    }
                }
            }
        }
        return (
            500,
            error_json(
                500,
                "ERR_STORAGE_IO",
                &format!("manifest persist failed: {e}"),
            ),
        );
    }
    for p in to_remove {
        let _ = std::fs::remove_file(p);
    }
    (200, manifest_bytes)
}

/// Handles local presigned blob uploads (`PUT /pp-cloudsave/{key}`) and downloads
/// (`GET /pp-cloudsave/{key}`).
pub fn handle_cloudsave_blob(method: &str, key: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let (tag, _) = local_identity();
    let Some(clean_key) = sanitize_object_key(key) else {
        return (
            400,
            error_json(400, "ERR_INVALID_KEY", "invalid cloudsave key").into_bytes(),
        );
    };
    let path = blob_path_for(&clean_key);

    match method {
        "PUT" | "POST" => {
            if body.len() > MAX_SAVE_BLOB_BYTES {
                return (
                    413,
                    error_json(413, "ERR_TOO_LARGE", "cloudsave blob exceeds limit").into_bytes(),
                );
            }
            // Hold `saves_persist_lock` across backup, blob write, manifest update, and
            // rollback (strict order: `SdkPersist` -> `SdkState`) so concurrent PUTs cannot
            // restore a stale `prev_bytes` backup over a newer write.
            let mut last_rev = lock_ordered(
                saves_persist_lock(),
                LockLevel::SdkPersist,
                "beamable.storage.saves.persist",
            );
            let (is_new, limit_reached) = {
                let st = lock_saves_loaded();
                let exists = st.saves.contains_key(&clean_key);
                (!exists, !exists && st.saves.len() >= MAX_SAVE_OBJECTS)
            };
            if limit_reached {
                return (
                    429,
                    error_json(429, "ERR_LIMIT_REACHED", "cloudsave object limit reached")
                        .into_bytes(),
                );
            }
            let prev_bytes = if let Some(ref p) = path {
                let backup = if !is_new && p.exists() {
                    crate::util::local_store::read_bounded(p, MAX_SAVE_BLOB_BYTES as u64).ok()
                } else {
                    None
                };
                if let Err(e) = atomic_write(p, body) {
                    return (
                        500,
                        error_json(500, "ERR_STORAGE_IO", &format!("blob write failed: {e}"))
                            .into_bytes(),
                    );
                }
                backup
            } else {
                None
            };
            let pending = {
                let mut st = lock_saves_loaded();
                let now = unix_secs();
                if st.saves.len() < MAX_SAVE_OBJECTS || st.saves.contains_key(&clean_key) {
                    let prev_entry = st.saves.get(&clean_key).cloned();
                    let prev_rev = st.saves_rev;
                    st.saves.insert(
                        clean_key.clone(),
                        SaveEntry {
                            key: clean_key.clone(),
                            size: body.len() as u64,
                            last_modified: now,
                            etag: format!("etag-{now}"),
                        },
                    );
                    st.saves_rev = st.saves_rev.saturating_add(1);
                    Some((
                        st.saves_rev,
                        prev_rev,
                        prev_entry,
                        manifest_json(&st, tag).to_string(),
                    ))
                } else {
                    None
                }
            };
            if let Some((my_rev, prev_rev, prev_entry, manifest_bytes)) = pending {
                if let Err(e) =
                    write_manifest_snapshot_locked(&mut last_rev, my_rev, &manifest_bytes)
                {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.storage");
                    if st.saves_rev == my_rev {
                        st.saves_rev = prev_rev;
                        match prev_entry {
                            Some(old) => {
                                st.saves.insert(clean_key, old);
                            }
                            None => {
                                st.saves.remove(&clean_key);
                            }
                        }
                    }
                    if let Some(ref p) = path {
                        if let Some(old) = prev_bytes {
                            let _ = atomic_write(p, &old);
                        } else if is_new {
                            let _ = std::fs::remove_file(p);
                        }
                    }
                    return (
                        500,
                        error_json(
                            500,
                            "ERR_STORAGE_IO",
                            &format!("manifest persist failed: {e}"),
                        )
                        .into_bytes(),
                    );
                }
            } else {
                if let Some(ref p) = path {
                    if let Some(old) = prev_bytes {
                        let _ = atomic_write(p, &old);
                    } else if is_new {
                        let _ = std::fs::remove_file(p);
                    }
                }
                return (
                    429,
                    error_json(429, "ERR_LIMIT_REACHED", "cloudsave object limit reached")
                        .into_bytes(),
                );
            }
            (200, Vec::new())
        }
        "GET" => match path.and_then(|p| {
            crate::util::local_store::read_bounded(&p, MAX_SAVE_BLOB_BYTES as u64).ok()
        }) {
            Some(bytes) => (200, bytes),
            None => (
                404,
                error_json(404, "ERR_NOT_FOUND", "cloudsave blob not found").into_bytes(),
            ),
        },
        _ => (405, Vec::new()),
    }
}

/// Handles read-only content, announcements, mail, leaderboards, events, and inventory
/// endpoints so SDK initialization never blocks on missing LiveOps data.
pub fn handle_liveops_stub(method: &str, path: &str) -> (u16, String) {
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    if clean.starts_with("/basic/content/") {
        if clean.ends_with("/checksum") || clean.ends_with("/checksums") {
            return (
                200,
                Json::obj(vec![
                    ("id", Json::str("global")),
                    ("checksum", Json::str("pp-lan-empty")),
                    ("createdAt", Json::int(unix_secs())),
                ])
                .to_string(),
            );
        }
        if clean.ends_with("/localizations") {
            return (
                200,
                Json::obj(vec![("localizations", Json::Obj(Vec::new()))]).to_string(),
            );
        }
        return (
            200,
            Json::obj(vec![
                ("uid", Json::str("pp-lan-manifest")),
                ("entries", Json::Arr(Vec::new())),
                ("createdAt", Json::int(unix_secs())),
            ])
            .to_string(),
        );
    }
    if clean.starts_with("/basic/announcements") || clean.starts_with("/object/announcements") {
        if method == "GET" {
            return (
                200,
                Json::obj(vec![("announcements", Json::Arr(Vec::new()))]).to_string(),
            );
        }
        return (
            200,
            Json::obj(vec![("result", Json::str("ok"))]).to_string(),
        );
    }
    if clean.starts_with("/basic/mail") || clean.starts_with("/object/mail") {
        if method == "GET" || clean.ends_with("/search") {
            return (
                200,
                Json::obj(vec![
                    ("result", Json::Arr(Vec::new())),
                    ("results", Json::Arr(Vec::new())),
                ])
                .to_string(),
            );
        }
        return (
            200,
            Json::obj(vec![("result", Json::str("ok"))]).to_string(),
        );
    }
    if clean.starts_with("/basic/leaderboards") || clean.starts_with("/object/leaderboards") {
        if method == "GET" {
            return (
                200,
                Json::obj(vec![
                    ("lb", Json::obj(vec![("rankings", Json::Arr(Vec::new()))])),
                    ("rankings", Json::Arr(Vec::new())),
                ])
                .to_string(),
            );
        }
        return (
            200,
            Json::obj(vec![("result", Json::str("ok"))]).to_string(),
        );
    }
    if clean.starts_with("/basic/events")
        || clean.starts_with("/object/events")
        || clean.starts_with("/object/event-players")
    {
        return (
            200,
            Json::obj(vec![
                ("running", Json::Arr(Vec::new())),
                ("done", Json::Arr(Vec::new())),
            ])
            .to_string(),
        );
    }
    if clean.starts_with("/basic/inventory") || clean.starts_with("/object/inventory") {
        // Read-only empty inventory; never grants items or entitlements.
        if method == "GET" {
            return (
                200,
                Json::obj(vec![
                    ("currencies", Json::Arr(Vec::new())),
                    ("items", Json::Arr(Vec::new())),
                    ("scopes", Json::Arr(Vec::new())),
                ])
                .to_string(),
            );
        }
        return (
            403,
            error_json(
                403,
                "ERR_COMMERCE_REFUSED",
                "inventory mutations are disabled in local LAN play",
            ),
        );
    }
    (404, error_json(404, "ERR_NOT_FOUND", "endpoint not found"))
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
