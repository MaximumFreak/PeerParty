//! Local disk-persisted Cloud Storage, legacy KV store, and player reports
//! for the coherence 2.x local LAN stand-in.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::uuid;
use crate::util::json::Json;

use super::auth::{error_json, local_identity, unix_secs};
use super::config;

/// Maximum number of Cloud Storage objects or KV entries persisted per player.
const MAX_OBJECTS: usize = 512;
/// Maximum serialized byte size of a single Cloud Storage object or KV value.
const MAX_VALUE_BYTES: usize = 256 * 1024;
/// Maximum total persisted storage file size loaded from disk (4 MiB).
const MAX_STORE_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum key / object ID length.
const MAX_KEY_LEN: usize = 256;

#[derive(Clone)]
struct StoredObject {
    value: Json,
    updated_at: i64,
}

#[derive(Default)]
struct StorageState {
    loaded_for: Option<String>,
    objects: HashMap<String, StoredObject>,
    kv: HashMap<String, String>,
}

fn state() -> &'static Mutex<StorageState> {
    static STATE: OnceLock<Mutex<StorageState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.storage", StorageState::default()))
}

fn store_path(player_id: &str) -> Option<PathBuf> {
    let dir = config::store_dir()?;
    let safe = crate::util::local_store::component(player_id);
    Some(dir.join(format!("storage_{safe}.json")))
}

fn ensure_loaded(st: &mut StorageState, player_id: &str) {
    if st.loaded_for.as_deref() == Some(player_id) {
        return;
    }
    st.loaded_for = Some(player_id.to_string());
    st.objects.clear();
    st.kv.clear();

    let Some(path) = store_path(player_id) else {
        return;
    };
    let Ok(text) =
        crate::util::local_store::read_to_string_bounded(&path, MAX_STORE_FILE_BYTES as u64)
    else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };
    for item in root.get("objects").as_arr() {
        if st.objects.len() >= MAX_OBJECTS {
            break;
        }
        if let Some(id) = item.get_str("id")
            && !id.is_empty()
            && id.len() <= MAX_KEY_LEN
        {
            let val = item.get("value").clone();
            let updated_at = item.get("updated_at").as_i64().unwrap_or(0);
            st.objects.insert(
                id.to_string(),
                StoredObject {
                    value: val,
                    updated_at,
                },
            );
        }
    }
    for (k, v) in root.get("kv").as_obj() {
        if st.kv.len() >= MAX_OBJECTS {
            break;
        }
        if let Some(s) = v.as_str()
            && k.len() <= MAX_KEY_LEN
            && s.len() <= MAX_VALUE_BYTES
        {
            st.kv.insert(k.clone(), s.to_string());
        }
    }
}

fn snapshot_json(st: &StorageState) -> String {
    let objs: Vec<Json> = st
        .objects
        .iter()
        .map(|(id, obj)| {
            Json::obj(vec![
                ("id", Json::str(id)),
                ("value", obj.value.clone()),
                ("updated_at", Json::int(obj.updated_at)),
            ])
        })
        .collect();
    let kv_pairs: Vec<(String, Json)> = st
        .kv
        .iter()
        .map(|(k, v)| (k.clone(), Json::str(v)))
        .collect();
    Json::obj(vec![
        ("objects", Json::Arr(objs)),
        ("kv", Json::Obj(kv_pairs)),
    ])
    .to_string()
}

fn persist_snapshot(player_id: &str, doc: &str) -> Result<(), String> {
    let Some(path) = store_path(player_id) else {
        return Ok(());
    };
    if doc.len() > MAX_STORE_FILE_BYTES {
        return Err("storage document exceeds size limit".to_string());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
    }
    crate::util::local_store::write_atomic(&path, doc.as_bytes())
        .map_err(|e| format!("write_atomic: {e}"))
}

/// Returns the player's current legacy KV store pairs as a JSON array of
/// `{"key": "...", "value": "..."}` entries (included in `LoginResponse.kv`).
pub fn kv_json_array(player_id: &str) -> Vec<Json> {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.storage");
    ensure_loaded(&mut st, player_id);
    st.kv
        .iter()
        .map(|(k, v)| Json::obj(vec![("key", Json::str(k)), ("value", Json::str(v))]))
        .collect()
}

/// Handles `POST /cloudstorage` (load), `PUT /cloudstorage` (save), and
/// `POST /cloudstorage/delete` (delete).
pub fn handle_cloud_storage(method: &str, path: &str, body: &str) -> (u16, String) {
    let (player_id, _) = local_identity();
    let Some(req) = Json::parse(body) else {
        return (400, error_json("ERR_INVALID_INPUT", "invalid JSON body"));
    };

    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.storage");
    ensure_loaded(&mut st, &player_id);

    if path == "/cloudstorage/delete" && method == "POST" {
        let prev_objects = st.objects.clone();
        let mut changed = false;
        for id in req.get("object_ids").as_arr().iter().take(MAX_OBJECTS) {
            if let Some(key) = id.as_str()
                && st.objects.remove(key).is_some()
            {
                changed = true;
            }
        }
        let doc = changed.then(|| snapshot_json(&st));
        drop(st);
        if let Some(doc) = doc
            && let Err(e) = persist_snapshot(&player_id, &doc)
        {
            lock_ordered(state(), LockLevel::SdkState, "coherence.storage").objects = prev_objects;
            return (
                500,
                error_json("ERR_INTERNAL", &format!("storage persist failed: {e}")),
            );
        }
        return (200, "{}".to_string());
    }

    if path == "/cloudstorage" && method == "POST" {
        let mut seen = HashSet::new();
        let mut data = Vec::new();
        for id in req.get("object_ids").as_arr().iter().take(MAX_OBJECTS) {
            if let Some(key) = id.as_str()
                && seen.insert(key)
                && let Some(obj) = st.objects.get(key)
            {
                data.push(Json::obj(vec![
                    ("id", Json::str(key)),
                    ("value", obj.value.clone()),
                    ("updated_at", Json::int(obj.updated_at)),
                ]));
            }
        }
        return (200, Json::obj(vec![("data", Json::Arr(data))]).to_string());
    }

    if path == "/cloudstorage" && (method == "PUT" || method == "PATCH") {
        let prev_objects = st.objects.clone();
        let now = unix_secs();
        let items = req.get("objects").as_arr();
        let mut changed = false;
        for item in items {
            let Some(key) = item.get_str("id") else {
                continue;
            };
            if key.is_empty() || key.len() > MAX_KEY_LEN {
                st.objects = prev_objects;
                return (400, error_json("ERR_INVALID_INPUT", "invalid object id"));
            }
            let val = item.get("value").clone();
            if val.to_string().len() > MAX_VALUE_BYTES {
                st.objects = prev_objects;
                return (
                    413,
                    error_json("ERR_INVALID_INPUT", "storage object exceeds size limit"),
                );
            }
            if !st.objects.contains_key(key) && st.objects.len() >= MAX_OBJECTS {
                st.objects = prev_objects;
                return (
                    400,
                    error_json("ERR_INVALID_INPUT", "storage object limit reached"),
                );
            }
            st.objects.insert(
                key.to_string(),
                StoredObject {
                    value: val,
                    updated_at: now,
                },
            );
            changed = true;
        }
        let doc = changed.then(|| snapshot_json(&st));
        drop(st);
        if let Some(doc) = doc
            && let Err(e) = persist_snapshot(&player_id, &doc)
        {
            lock_ordered(state(), LockLevel::SdkState, "coherence.storage").objects = prev_objects;
            return (
                500,
                error_json("ERR_INTERNAL", &format!("storage persist failed: {e}")),
            );
        }
        return (200, "{}".to_string());
    }

    (
        404,
        error_json("ERR_NOT_FOUND", "storage endpoint not found"),
    )
}

/// Handles `POST /kv` legacy key-value store mutations.
pub fn handle_kv(body: &str) -> (u16, String) {
    let (player_id, _) = local_identity();
    let Some(req) = Json::parse(body) else {
        return (400, error_json("ERR_INVALID_INPUT", "invalid JSON body"));
    };
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.storage");
    ensure_loaded(&mut st, &player_id);

    let prev_kv = st.kv.clone();
    let mut changed = false;
    for entry in req.get("kv").as_arr() {
        let Some(key) = entry.get_str("key") else {
            continue;
        };
        if key.is_empty() || key.len() > MAX_KEY_LEN {
            continue;
        }
        let op = entry.get_str("op").unwrap_or("set");
        if op.eq_ignore_ascii_case("del") || op.eq_ignore_ascii_case("delete") {
            if st.kv.remove(key).is_some() {
                changed = true;
            }
        } else if let Some(val) = entry.get_str("val").or_else(|| entry.get_str("value"))
            && val.len() <= MAX_VALUE_BYTES
            && (st.kv.contains_key(key) || st.kv.len() < MAX_OBJECTS)
        {
            st.kv.insert(key.to_string(), val.to_string());
            changed = true;
        }
    }
    let doc = changed.then(|| snapshot_json(&st));
    let pairs: Vec<Json> = st
        .kv
        .iter()
        .map(|(k, v)| Json::obj(vec![("key", Json::str(k)), ("value", Json::str(v))]))
        .collect();
    drop(st);
    if let Some(doc) = doc
        && let Err(e) = persist_snapshot(&player_id, &doc)
    {
        lock_ordered(state(), LockLevel::SdkState, "coherence.storage").kv = prev_kv;
        return (
            500,
            error_json("ERR_INTERNAL", &format!("storage persist failed: {e}")),
        );
    }
    (200, Json::obj(vec![("kv", Json::Arr(pairs))]).to_string())
}

/// Handles `POST /reports` player reporting stub (no external telemetry).
pub fn handle_report(_body: &str) -> (u16, String) {
    let id = uuid();
    (
        200,
        Json::obj(vec![("report_id", Json::str(id))]).to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_storage_save_load_delete_roundtrip() {
        let (c1, _) = handle_cloud_storage(
            "PUT",
            "/cloudstorage",
            r#"{"objects":[{"id":"save_slot_1","value":{"level":5,"gold":120}}]}"#,
        );
        assert_eq!(c1, 200);

        let (c2, body) = handle_cloud_storage(
            "POST",
            "/cloudstorage",
            r#"{"object_ids":["save_slot_1","missing_slot"]}"#,
        );
        assert_eq!(c2, 200);
        let parsed = Json::parse(&body).expect("json");
        let data = parsed.get("data").as_arr();
        assert_eq!(data.len(), 1);
        assert_eq!(data[0].get_str("id"), Some("save_slot_1"));
        assert_eq!(data[0].get("value").get("level").as_i64(), Some(5));

        let (c3, _) = handle_cloud_storage(
            "POST",
            "/cloudstorage/delete",
            r#"{"object_ids":["save_slot_1"]}"#,
        );
        assert_eq!(c3, 200);

        let (c4, body4) =
            handle_cloud_storage("POST", "/cloudstorage", r#"{"object_ids":["save_slot_1"]}"#);
        assert_eq!(c4, 200);
        assert!(
            Json::parse(&body4)
                .expect("json")
                .get("data")
                .as_arr()
                .is_empty()
        );
    }

    #[test]
    fn kv_set_and_delete_roundtrip() {
        let (c1, b1) = handle_kv(r#"{"kv":[{"key":"theme","val":"dark","op":"set"}]}"#);
        assert_eq!(c1, 200);
        assert!(b1.contains("\"theme\""));

        let (c2, b2) = handle_kv(r#"{"kv":[{"key":"theme","val":"","op":"del"}]}"#);
        assert_eq!(c2, 200);
        assert!(!b2.contains("\"theme\""));
    }
}
