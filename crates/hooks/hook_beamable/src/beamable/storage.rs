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
    /// Map of `object_id` (e.g. `client.public.player.<tag>`) -> stat map.
    stats: BTreeMap<String, BTreeMap<String, String>>,
    /// Cloud save manifest entries keyed by sanitized `objectKey`.
    saves: BTreeMap<String, SaveEntry>,
    loaded_saves: bool,
}

fn state() -> &'static Mutex<StorageState> {
    static STATE: OnceLock<Mutex<StorageState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("beamable.storage", StorageState::default()))
}

fn stats_file_path() -> PathBuf {
    config::storage_dir().join("stats.json")
}

fn saves_dir() -> PathBuf {
    config::storage_dir().join("cloudsave")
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

fn blob_path_for(key: &str) -> Option<PathBuf> {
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
    Some(saves_dir().join(flat))
}

use crate::util::local_store::write_atomic as atomic_write;

fn ensure_stats_loaded(st: &mut StorageState) {
    if st.loaded_stats {
        return;
    }
    st.loaded_stats = true;
    let Ok(text) = crate::util::local_store::read_to_string_bounded(
        &stats_file_path(),
        MAX_SAVE_BLOB_BYTES as u64,
    ) else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };
    for (obj_id, val) in root.as_obj() {
        if st.stats.len() >= MAX_STAT_OBJECTS && !st.stats.contains_key(obj_id) {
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
        st.stats.insert(obj_id.clone(), map);
    }
}

fn snapshot_stats(st: &StorageState) -> String {
    let mut top = Vec::new();
    for (obj_id, map) in &st.stats {
        let pairs: Vec<(String, Json)> =
            map.iter().map(|(k, v)| (k.clone(), Json::str(v))).collect();
        top.push((obj_id.clone(), Json::Obj(pairs)));
    }
    Json::Obj(top).to_string()
}

fn write_stats_snapshot(bytes: &str) -> std::io::Result<()> {
    atomic_write(&stats_file_path(), bytes.as_bytes())
}

fn ensure_saves_loaded(st: &mut StorageState) {
    if st.loaded_saves {
        return;
    }
    st.loaded_saves = true;
    let manifest_path = saves_dir().join("manifest.json");
    let Ok(text) = crate::util::local_store::read_to_string_bounded(
        &manifest_path,
        MAX_SAVE_BLOB_BYTES as u64,
    ) else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };
    for item in root.get("manifest").as_arr() {
        if let Some(key) = item.get_str("key")
            && let Some(clean) = sanitize_object_key(key)
        {
            if st.saves.len() >= MAX_SAVE_OBJECTS && !st.saves.contains_key(&clean) {
                break;
            }
            let size = item.get("size").as_u64().unwrap_or(0);
            let last_modified = item.get("lastModified").as_i64().unwrap_or(0);
            let etag = item.get_str("eTag").unwrap_or("").to_string();
            st.saves.insert(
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

fn write_manifest_snapshot(bytes: &str) -> std::io::Result<()> {
    atomic_write(&saves_dir().join("manifest.json"), bytes.as_bytes())
}

fn extract_tag_from_object_id(object_id: &str, fallback: i64) -> i64 {
    object_id
        .rsplit('.')
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(fallback)
}

fn filter_stats_map(map: &BTreeMap<String, String>, query: Option<&str>) -> Json {
    let wanted: Vec<String> = query
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("stats=")))
        .map(|v| {
            v.split(',')
                .filter(|s| !s.is_empty())
                .map(crate::util::http::url_decode)
                .collect()
        })
        .unwrap_or_default();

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

    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.storage");
    ensure_stats_loaded(&mut st);

    match (method, segs.as_slice()) {
        ("GET", ["object", "stats", object_id])
        | ("GET", ["object", "stats", object_id, "client"]) => {
            let tag = extract_tag_from_object_id(object_id, local_tag);
            let empty = BTreeMap::new();
            let map = st.stats.get(*object_id).unwrap_or(&empty);
            let stats_json = filter_stats_map(map, query);
            (
                200,
                Json::obj(vec![("id", Json::int(tag)), ("stats", stats_json)]).to_string(),
            )
        }
        ("POST", ["object", "stats", object_id])
        | ("POST", ["object", "stats", object_id, "client"])
        | ("POST", ["object", "stats", object_id, "client", "stringlist"]) => {
            if let Some(parsed) = Json::parse(body) {
                if st.stats.len() >= MAX_STAT_OBJECTS && !st.stats.contains_key(*object_id) {
                    return (
                        429,
                        error_json(429, "ERR_LIMIT_REACHED", "stat object limit reached"),
                    );
                }
                let map = st.stats.entry((*object_id).to_string()).or_default();
                for (k, v) in parsed.get("set").as_obj() {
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
                let snap = snapshot_stats(&st);
                drop(st);
                if let Err(e) = write_stats_snapshot(&snap) {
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
            let snap = if let Some(parsed) = Json::parse(body)
                && let Some(map) = st.stats.get_mut(*object_id)
            {
                for item in parsed.get("stats").as_arr() {
                    if let Some(k) = item.as_str() {
                        map.remove(k);
                    }
                }
                Some(snapshot_stats(&st))
            } else {
                None
            };
            drop(st);
            if let Some(snap) = snap
                && let Err(e) = write_stats_snapshot(&snap)
            {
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
            let mut results = Vec::new();
            for raw_id in &ids {
                let tag = extract_tag_from_object_id(raw_id, local_tag);
                let empty = BTreeMap::new();
                let map = st.stats.get(raw_id.as_str()).unwrap_or(&empty);
                results.push(Json::obj(vec![
                    ("id", Json::int(tag)),
                    ("stats", filter_stats_map(map, query)),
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

    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.storage");
    ensure_saves_loaded(&mut st);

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
                for req in parsed.get("request").as_arr().iter().take(MAX_SAVE_OBJECTS) {
                    if let Some(key) = req.get_str("objectKey")
                        && let Some(clean_key) = sanitize_object_key(key)
                    {
                        if req.get_bool("deleted") == Some(true) {
                            st.saves.remove(&clean_key);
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
                        st.saves.insert(
                            clean_key.clone(),
                            SaveEntry {
                                key: clean_key,
                                size,
                                last_modified: lm,
                                etag,
                            },
                        );
                    }
                }
                let manifest_bytes = manifest_json(&st, tag).to_string();
                drop(st);
                for p in to_remove {
                    let _ = std::fs::remove_file(p);
                }
                if let Err(e) = write_manifest_snapshot(&manifest_bytes) {
                    return (
                        500,
                        error_json(
                            500,
                            "ERR_STORAGE_IO",
                            &format!("manifest persist failed: {e}"),
                        ),
                    );
                }
                (200, manifest_bytes)
            } else {
                (200, manifest_json(&st, tag).to_string())
            }
        }
        ("DELETE", "/basic/cloudsaving/data") => {
            let mut to_remove = Vec::new();
            if let Some(parsed) = Json::parse(body) {
                for req in parsed.get("request").as_arr().iter().take(MAX_SAVE_OBJECTS) {
                    if let Some(key) = req.get_str("objectKey")
                        && let Some(clean_key) = sanitize_object_key(key)
                    {
                        st.saves.remove(&clean_key);
                        if let Some(p) = blob_path_for(&clean_key) {
                            to_remove.push(p);
                        }
                    }
                }
                let manifest_bytes = manifest_json(&st, tag).to_string();
                drop(st);
                for p in to_remove {
                    let _ = std::fs::remove_file(p);
                }
                if let Err(e) = write_manifest_snapshot(&manifest_bytes) {
                    return (
                        500,
                        error_json(
                            500,
                            "ERR_STORAGE_IO",
                            &format!("manifest persist failed: {e}"),
                        ),
                    );
                }
                (200, manifest_bytes)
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
    let Some(path) = blob_path_for(&clean_key) else {
        return (
            400,
            error_json(400, "ERR_INVALID_KEY", "invalid cloudsave path").into_bytes(),
        );
    };

    match method {
        "PUT" | "POST" => {
            if body.len() > MAX_SAVE_BLOB_BYTES {
                return (
                    413,
                    error_json(413, "ERR_TOO_LARGE", "cloudsave blob exceeds limit").into_bytes(),
                );
            }
            if let Err(e) = atomic_write(&path, body) {
                return (
                    500,
                    error_json(500, "ERR_STORAGE_IO", &format!("blob write failed: {e}"))
                        .into_bytes(),
                );
            }
            let manifest_bytes = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.storage");
                ensure_saves_loaded(&mut st);
                let now = unix_secs();
                if st.saves.len() < MAX_SAVE_OBJECTS || st.saves.contains_key(&clean_key) {
                    st.saves.insert(
                        clean_key.clone(),
                        SaveEntry {
                            key: clean_key,
                            size: body.len() as u64,
                            last_modified: now,
                            etag: format!("etag-{now}"),
                        },
                    );
                    Some(manifest_json(&st, tag).to_string())
                } else {
                    None
                }
            };
            if let Some(manifest_bytes) = manifest_bytes
                && let Err(e) = write_manifest_snapshot(&manifest_bytes)
            {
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
            (200, Vec::new())
        }
        "GET" => match crate::util::local_store::read_bounded(&path, MAX_SAVE_BLOB_BYTES as u64) {
            Ok(bytes) => (200, bytes),
            Err(_) => (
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
mod tests {
    use super::*;

    #[test]
    fn stats_set_add_and_read_roundtrip() {
        let obj = "client.public.player.12345";
        let (c1, _) = handle_stats(
            "POST",
            &format!("/object/stats/{obj}/client"),
            r#"{"set":{"alias":"Alice","wins":"3"}}"#,
        );
        assert_eq!(c1, 200);

        let (c2, _) = handle_stats(
            "POST",
            &format!("/object/stats/{obj}/client"),
            r#"{"add":{"wins":"2"}}"#,
        );
        assert_eq!(c2, 200);

        let (c3, body) = handle_stats(
            "GET",
            &format!("/object/stats/{obj}/client?stats=alias,wins"),
            "",
        );
        assert_eq!(c3, 200);
        let j = Json::parse(&body).expect("json");
        assert_eq!(j.get("stats").get_str("alias"), Some("Alice"));
        assert_eq!(j.get("stats").get_str("wins"), Some("5"));
    }

    #[test]
    fn cloudsave_presigned_url_and_manifest_roundtrip() {
        let (c1, b1) = handle_cloudsaving(
            "POST",
            "/basic/cloudsaving/data/uploadURL",
            r#"{"request":[{"objectKey":"slot1/save.dat","sizeInBytes":5}]}"#,
            "api.beamable.com",
        );
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("json");
        assert_eq!(
            j1.get("response")
                .as_arr()
                .first()
                .and_then(|v| v.get_str("url")),
            Some("https://api.beamable.com/pp-cloudsave/slot1/save.dat")
        );
    }

    #[test]
    fn stats_batch_post_reads_json_body_object_ids() {
        let obj = "client.public.player.54321";
        let (c1, _) = handle_stats(
            "POST",
            &format!("/object/stats/{obj}/client"),
            r#"{"set":{"rank":"gold"}}"#,
        );
        assert_eq!(c1, 200);

        let (c2, b2) = handle_stats(
            "POST",
            "/basic/stats/batch",
            &format!(r#"{{"objectIds":["{obj}"]}}"#),
        );
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("json");
        let first = j2.get("results").as_arr().first().expect("result");
        assert_eq!(first.get("stats").get_str("rank"), Some("gold"));
    }

    #[test]
    fn cloudsave_binary_blob_roundtrips_without_utf8_corruption() {
        let raw = vec![0x1f, 0x8b, 0x08, 0x00, 0xff, 0xfe, 0x00, 0x42];
        let (c1, _) = handle_cloudsave_blob("PUT", "slot_bin/save.bin", &raw);
        assert_eq!(c1, 200);
        let (c2, got) = handle_cloudsave_blob("GET", "slot_bin/save.bin", &[]);
        assert_eq!(c2, 200);
        assert_eq!(got, raw);
    }

    #[test]
    fn blob_path_for_does_not_collide_slash_and_double_underscore() {
        let p_slash = blob_path_for("a/b").expect("slash path");
        let p_under = blob_path_for("a__b").expect("underscore path");
        let p_pct = blob_path_for("a%2Fb").expect("percent path");
        assert_ne!(p_slash, p_under);
        assert_ne!(p_slash, p_pct);
        assert_ne!(p_under, p_pct);
    }

    #[test]
    fn blob_path_for_handles_flat_nested_percent_special_and_empty_keys() {
        let name = |key: &str| {
            blob_path_for(key).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        };

        // Flat keys and leading slashes / whitespace.
        assert_eq!(name("save1.dat").as_deref(), Some("save1.dat.bin"));
        assert_eq!(
            name("  /save-1_a.dat ").as_deref(),
            Some("save-1_a.dat.bin")
        );

        // Nested slashes encoded as %2F.
        assert_eq!(
            name("slot1/sub/save.dat").as_deref(),
            Some("slot1%2Fsub%2Fsave.dat.bin"),
        );

        // '%' and other non-allowed chars map to '_'.
        assert_eq!(name("a%2Fb").as_deref(), Some("a_2Fb.bin"));
        assert_eq!(name("a b:c?d!").as_deref(), Some("a_b_c_d_.bin"));
        assert_eq!(name("aé/b").as_deref(), Some("a_%2Fb.bin"));

        // Empty, traversal, backslash, and overlong keys are rejected.
        assert_eq!(name(""), None);
        assert_eq!(name("   "), None);
        assert_eq!(name("///"), None);
        assert_eq!(name(" /  "), None);
        assert_eq!(name("../secret"), None);
        assert_eq!(name("a/..b"), None);
        assert_eq!(name(r"a\b"), None);
        let too_long = "x".repeat(241);
        assert_eq!(name(&too_long), None);
    }

    #[test]
    fn blob_path_for_matches_legacy_sanitize_and_replace() {
        let cases = [
            "flat",
            "slot1/save.dat",
            "///a/b/c",
            "a%2Fb%25c",
            "a__b",
            "sp ce$#@",
            "a/../b",
            r"a\b",
            "",
            "   ///",
            "café/slot",
        ];
        for key in cases {
            let expected = sanitize_object_key(key).map(|safe| {
                let flat = safe.replace('%', "%25").replace('/', "%2F");
                saves_dir().join(format!("{flat}.bin"))
            });
            assert_eq!(blob_path_for(key), expected, "mismatch for key {key:?}");
        }
    }
}
