//! Disk-backed AccelByte CloudSave (player & game records) plus local Social stats,
//! achievements, leaderboards, and telemetry stubs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::https::Request;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::auth::{local_identity, note_namespace};

/// Maximum number of CloudSave records kept per process.
const MAX_RECORDS: usize = 512;
/// Maximum JSON payload bytes per CloudSave record.
const MAX_RECORD_BYTES: usize = 512 * 1024;
/// Maximum `cloudsave.json` file size loaded from disk (16 MiB).
const MAX_STORE_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum key/namespace length.
const MAX_KEY_LEN: usize = 256;

#[derive(Clone)]
struct Record {
    key: String,
    namespace: String,
    user_id: String,
    value_json: String,
    is_public: bool,
    created_at: String,
    updated_at: String,
}

#[derive(Default)]
struct Store {
    loaded: bool,
    /// Monotonic revision incremented on every mutation so older snapshots never
    /// overwrite newer ones on disk.
    rev: u64,
    /// `(namespace, scope_user_id, key)` -> Record (`scope_user_id == ""` for game records).
    records: HashMap<(String, String, String), Record>,
    /// `(namespace, stat_code)` -> value.
    stats: HashMap<(String, String), f64>,
}

fn store() -> &'static Mutex<Store> {
    static STATE: OnceLock<Mutex<Store>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("accelbyte.storage", Store::default()))
}

/// Serializes on-disk `cloudsave.json` writes outside `store()` and tracks the latest
/// persisted revision.
fn persist_lock() -> &'static Mutex<u64> {
    static PERSIST: OnceLock<Mutex<u64>> = OnceLock::new();
    PERSIST.get_or_init(|| Mutex::new("accelbyte.storage.persist", 0))
}

fn store_path() -> Option<PathBuf> {
    super::config::store_dir().map(|d| d.join("cloudsave.json"))
}

fn ensure_loaded(st: &mut Store) {
    if st.loaded {
        return;
    }
    st.loaded = true;
    let Some(path) = store_path() else {
        return;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return;
    };
    if meta.len() > MAX_STORE_FILE_BYTES {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };
    for item in root.get("records").as_arr() {
        if st.records.len() >= MAX_RECORDS {
            break;
        }
        let Some(ns) = item.get_str("namespace") else {
            continue;
        };
        let Some(key) = item.get_str("key") else {
            continue;
        };
        let uid = item.get_str("user_id").unwrap_or("").to_string();
        let val = item.get("value").to_string();
        let rec = Record {
            key: key.to_string(),
            namespace: ns.to_string(),
            user_id: uid.clone(),
            value_json: val,
            is_public: item.get("is_public").as_bool().unwrap_or(false),
            created_at: item.get_str("created_at").unwrap_or("").to_string(),
            updated_at: item.get_str("updated_at").unwrap_or("").to_string(),
        };
        st.records
            .insert((ns.to_string(), uid, key.to_string()), rec);
    }
}

fn persist_snapshot(rev: u64, snapshot: Vec<Record>) {
    let Some(path) = store_path() else {
        return;
    };
    let mut last_rev = lock_ordered(
        persist_lock(),
        LockLevel::SdkState,
        "accelbyte.storage.persist",
    );
    if rev <= *last_rev {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let items: Vec<Json> = snapshot
        .into_iter()
        .map(|r| {
            let val = Json::parse(&r.value_json).unwrap_or_else(|| Json::obj(vec![]));
            Json::obj(vec![
                ("namespace", Json::str(&r.namespace)),
                ("user_id", Json::str(&r.user_id)),
                ("key", Json::str(&r.key)),
                ("value", val),
                ("is_public", Json::Bool(r.is_public)),
                ("created_at", Json::str(&r.created_at)),
                ("updated_at", Json::str(&r.updated_at)),
            ])
        })
        .collect();
    let payload = Json::obj(vec![("records", Json::Arr(items))]).to_string();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, payload).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        *last_rev = rev;
    }
}

fn record_to_json(r: &Record) -> Json {
    let value = Json::parse(&r.value_json).unwrap_or_else(|| Json::obj(vec![]));
    let mut fields = vec![
        ("key", Json::str(&r.key)),
        ("namespace", Json::str(&r.namespace)),
        ("value", value),
        ("created_at", Json::str(&r.created_at)),
        ("updated_at", Json::str(&r.updated_at)),
        ("is_public", Json::Bool(r.is_public)),
        ("set_by", Json::str("CLIENT")),
    ];
    if !r.user_id.is_empty() {
        fields.push(("user_id", Json::str(&r.user_id)));
    }
    Json::obj(fields)
}

fn not_found(msg: &str) -> (u16, String) {
    (
        404,
        Json::obj(vec![
            ("errorCode", Json::int(18022)),
            ("errorMessage", Json::str(msg)),
        ])
        .to_string(),
    )
}

fn bad_request(msg: &str) -> (u16, String) {
    (
        400,
        Json::obj(vec![
            ("errorCode", Json::int(20002)),
            ("errorMessage", Json::str(msg)),
        ])
        .to_string(),
    )
}

/// Handles CloudSave player record operations (`GET/POST/PUT/DELETE`).
pub fn handle_player_record(
    ns: &str,
    user_id: &str,
    key: &str,
    is_public: bool,
    req: &Request,
) -> (u16, String) {
    note_namespace(ns);
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        return bad_request("invalid record key");
    }
    let scope_uid = if user_id == "me" {
        local_identity().0
    } else {
        user_id.to_string()
    };
    handle_record_inner(ns, &scope_uid, key, is_public, req)
}

/// Handles CloudSave game record operations (`GET/POST/PUT/DELETE`).
pub fn handle_game_record(ns: &str, key: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        return bad_request("invalid record key");
    }
    handle_record_inner(ns, "", key, true, req)
}

fn handle_record_inner(
    ns: &str,
    scope_uid: &str,
    key: &str,
    is_public: bool,
    req: &Request,
) -> (u16, String) {
    let map_key = (ns.to_string(), scope_uid.to_string(), key.to_string());
    match req.method.as_str() {
        "GET" => {
            let found = {
                let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
                ensure_loaded(&mut st);
                st.records.get(&map_key).cloned()
            };
            match found {
                Some(r) => (200, record_to_json(&r).to_string()),
                None => not_found("record not found"),
            }
        }
        "POST" | "PUT" => {
            if req.body.len() > MAX_RECORD_BYTES {
                return (
                    413,
                    Json::obj(vec![
                        ("errorCode", Json::int(20002)),
                        ("errorMessage", Json::str("record exceeds size limit")),
                    ])
                    .to_string(),
                );
            }
            let Ok(text) = std::str::from_utf8(&req.body) else {
                return bad_request("body must be UTF-8 JSON");
            };
            let Some(parsed) = Json::parse(text) else {
                return bad_request("invalid JSON body");
            };
            let now = now_iso();
            let (rec, snapshot) = {
                let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
                ensure_loaded(&mut st);
                if !st.records.contains_key(&map_key) && st.records.len() >= MAX_RECORDS {
                    (None, None)
                } else {
                    let created_at = st
                        .records
                        .get(&map_key)
                        .map(|r| r.created_at.clone())
                        .unwrap_or_else(|| now.clone());
                    let rec = Record {
                        key: key.to_string(),
                        namespace: ns.to_string(),
                        user_id: scope_uid.to_string(),
                        value_json: parsed.to_string(),
                        is_public,
                        created_at,
                        updated_at: now,
                    };
                    st.records.insert(map_key, rec.clone());
                    st.rev = st.rev.saturating_add(1);
                    let snap: Vec<Record> = st.records.values().cloned().collect();
                    (Some(rec), Some((st.rev, snap)))
                }
            };
            if let Some((rev, snap)) = snapshot {
                persist_snapshot(rev, snap);
            }
            match rec {
                Some(r) => {
                    let status = if req.method == "POST" { 201 } else { 200 };
                    (status, record_to_json(&r).to_string())
                }
                None => bad_request("cloudsave record limit reached"),
            }
        }
        "DELETE" => {
            let snapshot = {
                let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
                ensure_loaded(&mut st);
                st.records.remove(&map_key).map(|_| {
                    st.rev = st.rev.saturating_add(1);
                    (st.rev, st.records.values().cloned().collect::<Vec<_>>())
                })
            };
            if let Some((rev, snap)) = snapshot {
                persist_snapshot(rev, snap);
            }
            (204, String::new())
        }
        _ => (
            405,
            r#"{"errorCode":20002,"errorMessage":"method not allowed"}"#.to_string(),
        ),
    }
}

/// `GET /cloudsave/v1/namespaces/{ns}/users/me/records` (or `users/{uid}/records/public`).
pub fn list_player_records(ns: &str, user_id: &str, public_only: bool) -> (u16, String) {
    note_namespace(ns);
    let scope_uid = if user_id == "me" {
        local_identity().0
    } else {
        user_id.to_string()
    };
    let records = {
        let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
        ensure_loaded(&mut st);
        st.records
            .values()
            .filter(|r| {
                r.namespace == ns && r.user_id == scope_uid && (!public_only || r.is_public)
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let data: Vec<Json> = records.iter().map(record_to_json).collect();
    (
        200,
        Json::obj(vec![
            ("data", Json::Arr(data)),
            ("paging", Json::obj(vec![])),
        ])
        .to_string(),
    )
}

/// `POST /cloudsave/v1/namespaces/{ns}/users/me/records/bulk` or `.../public/bulk`.
pub fn bulk_player_records(ns: &str, user_id: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    let scope_uid = if user_id == "me" {
        local_identity().0
    } else {
        user_id.to_string()
    };
    let mut keys = Vec::new();
    if let Ok(body) = std::str::from_utf8(&req.body)
        && let Some(json) = Json::parse(body)
    {
        for k in json.get("keys").as_arr() {
            if keys.len() >= 100 {
                break;
            }
            if let Some(s) = k.as_str() {
                keys.push(s.to_string());
            }
        }
    }
    let found = {
        let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
        ensure_loaded(&mut st);
        keys.into_iter()
            .filter_map(|k| {
                st.records
                    .get(&(ns.to_string(), scope_uid.clone(), k))
                    .cloned()
            })
            .collect::<Vec<_>>()
    };
    let data: Vec<Json> = found.iter().map(record_to_json).collect();
    (200, Json::obj(vec![("data", Json::Arr(data))]).to_string())
}

/// Handles `/social/v1/public/namespaces/{ns}/users/{uid}/statitems...` locally.
pub fn handle_stats(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    let (me_id, _) = local_identity();
    if req.method == "PUT" || req.method == "POST" {
        if let Ok(body) = std::str::from_utf8(&req.body)
            && let Some(json) = Json::parse(body)
        {
            let updates: Vec<(String, f64)> = if !json.as_arr().is_empty() {
                json.as_arr()
                    .iter()
                    .filter_map(|it| {
                        let code = it.get_str("statCode")?.to_string();
                        let inc = it.get("inc").as_f64().unwrap_or(0.0);
                        Some((code, inc))
                    })
                    .collect()
            } else if let Some(code) = json.get_str("statCode") {
                vec![(code.to_string(), json.get("inc").as_f64().unwrap_or(0.0))]
            } else {
                vec![]
            };
            let results = {
                let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
                let mut out = Vec::new();
                for (code, inc) in updates {
                    let key = (ns.to_string(), code.clone());
                    if st.stats.len() < 256 || st.stats.contains_key(&key) {
                        let entry = st.stats.entry(key).or_insert(0.0);
                        *entry += inc;
                        out.push(Json::obj(vec![
                            ("statCode", Json::str(&code)),
                            ("success", Json::Bool(true)),
                            (
                                "details",
                                Json::obj(vec![("currentValue", Json::Num(*entry))]),
                            ),
                        ]));
                    }
                }
                out
            };
            return (200, Json::Arr(results).to_string());
        }
        return (200, "[]".to_string());
    }
    let items = {
        let st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
        st.stats
            .iter()
            .filter(|((n, _), _)| n == ns)
            .map(|((_, code), val)| {
                Json::obj(vec![
                    ("statCode", Json::str(code)),
                    ("namespace", Json::str(ns)),
                    ("userId", Json::str(&me_id)),
                    ("value", Json::Num(*val)),
                ])
            })
            .collect::<Vec<_>>()
    };
    (
        200,
        Json::obj(vec![
            ("data", Json::Arr(items)),
            ("paging", Json::obj(vec![])),
        ])
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloudsave_put_get_list_delete_round_trip() {
        let put_req = Request {
            method: "PUT".into(),
            path: "/cloudsave/v1/namespaces/testns/users/u1/records/profile".into(),
            headers: vec![],
            body: br#"{"level":12,"class":"ranger"}"#.to_vec(),
        };
        let (code, body) = handle_player_record("testns", "u1", "profile", false, &put_req);
        assert_eq!(code, 200);
        let j = Json::parse(&body).unwrap();
        assert_eq!(j.get_str("key"), Some("profile"));
        assert_eq!(j.get("value").get("level").as_i64(), Some(12));

        let get_req = Request {
            method: "GET".into(),
            path: put_req.path.clone(),
            headers: vec![],
            body: vec![],
        };
        let (code, body) = handle_player_record("testns", "u1", "profile", false, &get_req);
        assert_eq!(code, 200);
        assert_eq!(
            Json::parse(&body).unwrap().get("value").get_str("class"),
            Some("ranger")
        );

        let (code, list_body) = list_player_records("testns", "u1", false);
        assert_eq!(code, 200);
        assert_eq!(
            Json::parse(&list_body).unwrap().get("data").as_arr().len(),
            1
        );
        // Public-only listing must not expose private records.
        let (code, pub_body) = list_player_records("testns", "u1", true);
        assert_eq!(code, 200);
        assert_eq!(
            Json::parse(&pub_body).unwrap().get("data").as_arr().len(),
            0
        );

        let del_req = Request {
            method: "DELETE".into(),
            path: put_req.path,
            headers: vec![],
            body: vec![],
        };
        let (code, _) = handle_player_record("testns", "u1", "profile", false, &del_req);
        assert_eq!(code, 204);
        let (code, _) = handle_player_record("testns", "u1", "profile", false, &get_req);
        assert_eq!(code, 404);
    }
}
