//! Disk-backed AccelByte CloudSave (player & game records) plus local Social stats,
//! achievements, leaderboards, and telemetry stubs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::https::Request;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::{Json, push_json_str};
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

/// A JSON payload guaranteed to be valid JSON syntax by construction.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ValidatedJson(String);

impl ValidatedJson {
    fn from_json(v: &Json) -> Self {
        Self(v.to_string())
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    fn parse_or_empty(raw: &str) -> Self {
        let trimmed = raw.trim();
        if Json::parse(trimmed).is_some() {
            Self(trimmed.to_string())
        } else {
            Self("{}".to_string())
        }
    }
}

#[derive(Clone)]
struct Record {
    key: String,
    namespace: String,
    user_id: String,
    value_json: ValidatedJson,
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

fn load_records_from_disk() -> HashMap<(String, String, String), Record> {
    let mut records = HashMap::new();
    let Some(path) = store_path() else {
        return records;
    };
    let Ok(text) = crate::util::local_store::read_to_string_bounded(&path, MAX_STORE_FILE_BYTES)
    else {
        return records;
    };
    let Some(root) = Json::parse(&text) else {
        return records;
    };
    for item in root.get("records").as_arr() {
        if records.len() >= MAX_RECORDS {
            break;
        }
        let Some(ns) = item.get_str("namespace") else {
            continue;
        };
        let Some(key) = item.get_str("key") else {
            continue;
        };
        let uid = item.get_str("user_id").unwrap_or("").to_string();
        let val = ValidatedJson::from_json(item.get("value"));
        let rec = Record {
            key: key.to_string(),
            namespace: ns.to_string(),
            user_id: uid.clone(),
            value_json: val,
            is_public: item.get("is_public").as_bool().unwrap_or(false),
            created_at: item.get_str("created_at").unwrap_or("").to_string(),
            updated_at: item.get_str("updated_at").unwrap_or("").to_string(),
        };
        records.insert((ns.to_string(), uid, key.to_string()), rec);
    }
    records
}

fn lock_loaded()
-> crate::sys::lock_order::OrderedGuard<peerparty_core::sync::traced::MutexGuard<'static, Store>> {
    let needs_load = {
        let st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
        !st.loaded
    };
    let loaded = needs_load.then(load_records_from_disk);
    let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
    if !st.loaded {
        st.loaded = true;
        st.records = loaded.unwrap_or_default();
        st.rev = st.rev.saturating_add(1);
    }
    st
}

/// Serializes `snapshot` directly into a pre-sized buffer without re-parsing each
/// record's already-validated `value_json` into a `Json` AST.
fn serialize_snapshot(snapshot: &[Record]) -> String {
    let mut cap: usize = 14; // `{"records":[` + `]}`
    for r in snapshot {
        let rec_bytes = r
            .namespace
            .len()
            .saturating_add(r.user_id.len())
            .saturating_add(r.key.len())
            .saturating_add(r.value_json.len())
            .saturating_add(r.created_at.len())
            .saturating_add(r.updated_at.len())
            .saturating_add(128);
        cap = cap.saturating_add(rec_bytes);
    }
    cap = cap.min(MAX_STORE_FILE_BYTES as usize);
    let mut out = String::with_capacity(cap);
    out.push_str(r#"{"records":["#);
    for (i, r) in snapshot.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(r#"{"namespace":"#);
        push_json_str(&mut out, &r.namespace);
        out.push_str(r#","user_id":"#);
        push_json_str(&mut out, &r.user_id);
        out.push_str(r#","key":"#);
        push_json_str(&mut out, &r.key);
        out.push_str(r#","value":"#);
        out.push_str(r.value_json.as_str());
        out.push_str(r#","is_public":"#);
        out.push_str(if r.is_public { "true" } else { "false" });
        out.push_str(r#","created_at":"#);
        push_json_str(&mut out, &r.created_at);
        out.push_str(r#","updated_at":"#);
        push_json_str(&mut out, &r.updated_at);
        out.push('}');
    }
    out.push_str("]}");
    out
}

fn persist_snapshot_to(
    path: &Path,
    lock: &Mutex<u64>,
    rev: u64,
    snapshot: &[Record],
) -> std::io::Result<bool> {
    let payload = serialize_snapshot(snapshot);
    crate::util::local_store::write_json_rev_atomic(
        path,
        lock,
        "accelbyte.storage.persist",
        rev,
        payload.as_bytes(),
        MAX_STORE_FILE_BYTES,
    )
}

fn persist_snapshot(rev: u64, snapshot: Vec<Record>) -> std::io::Result<bool> {
    let Some(path) = store_path() else {
        return Ok(false);
    };
    persist_snapshot_to(&path, persist_lock(), rev, &snapshot)
}

fn record_to_json(r: &Record) -> Json {
    let value = Json::parse(r.value_json.as_str()).unwrap_or_else(|| Json::obj(vec![]));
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
    if ns.is_empty() || ns.len() > MAX_KEY_LEN {
        return bad_request("invalid namespace");
    }
    if user_id.is_empty() || user_id.len() > MAX_KEY_LEN {
        return bad_request("invalid user id");
    }
    note_namespace(ns);
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        return bad_request("invalid record key");
    }
    let me_id = local_identity().0;
    let scope_uid = if user_id == "me" {
        me_id.as_str()
    } else {
        user_id
    };
    if matches!(req.method.as_str(), "POST" | "PUT" | "DELETE") && scope_uid != me_id {
        return (
            403,
            Json::obj(vec![
                ("errorCode", Json::int(20013)),
                ("errorMessage", Json::str("forbidden")),
            ])
            .to_string(),
        );
    }
    handle_record_inner(ns, scope_uid, key, is_public, req)
}

/// Handles CloudSave game record operations (`GET/POST/PUT/DELETE`).
pub fn handle_game_record(ns: &str, key: &str, req: &Request) -> (u16, String) {
    if ns.is_empty() || ns.len() > MAX_KEY_LEN {
        return bad_request("invalid namespace");
    }
    note_namespace(ns);
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        return bad_request("invalid record key");
    }
    handle_record_inner(ns, "", key, true, req)
}

fn persist_or_rollback(
    map_key: (String, String, String),
    rev: u64,
    prev_rev: u64,
    prev: Option<Record>,
    snap: Vec<Record>,
) -> Option<(u16, String)> {
    if let Err(e) = persist_snapshot(rev, snap) {
        let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
        if st.rev == rev {
            st.rev = prev_rev;
            match prev {
                Some(old) => {
                    st.records.insert(map_key, old);
                }
                None => {
                    st.records.remove(&map_key);
                }
            }
        }
        return Some((
            500,
            Json::obj(vec![
                ("errorCode", Json::int(20000)),
                (
                    "errorMessage",
                    Json::str(format!("storage write failed: {e}")),
                ),
            ])
            .to_string(),
        ));
    }
    None
}

fn handle_record_inner(
    ns: &str,
    scope_uid: &str,
    key: &str,
    is_public: bool,
    req: &Request,
) -> (u16, String) {
    match req.method.as_str() {
        "GET" => {
            let map_key = (ns.to_string(), scope_uid.to_string(), key.to_string());
            let found = {
                let st = lock_loaded();
                st.records.get(&map_key).cloned()
            };
            match found {
                Some(r) if !is_public || r.is_public => (200, record_to_json(&r).to_string()),
                _ => not_found("record not found"),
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
            let map_key = (ns.to_string(), scope_uid.to_string(), key.to_string());
            let now = now_iso();
            let (rec, snapshot) = {
                let mut st = lock_loaded();
                if !st.records.contains_key(&map_key) && st.records.len() >= MAX_RECORDS {
                    (None, None)
                } else {
                    let prev = st.records.get(&map_key).cloned();
                    let prev_rev = st.rev;
                    let created_at = prev
                        .as_ref()
                        .map(|r| r.created_at.clone())
                        .unwrap_or_else(|| now.clone());
                    let rec = Record {
                        key: key.to_string(),
                        namespace: ns.to_string(),
                        user_id: scope_uid.to_string(),
                        value_json: ValidatedJson::from_json(&parsed),
                        is_public,
                        created_at,
                        updated_at: now,
                    };
                    st.records.insert(map_key.clone(), rec.clone());
                    st.rev = st.rev.saturating_add(1);
                    let snap: Vec<Record> = st.records.values().cloned().collect();
                    (Some(rec), Some((st.rev, prev_rev, prev, snap)))
                }
            };
            if let Some((rev, prev_rev, prev, snap)) = snapshot
                && let Some(err) = persist_or_rollback(map_key, rev, prev_rev, prev, snap)
            {
                return err;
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
            let map_key = (ns.to_string(), scope_uid.to_string(), key.to_string());
            let snapshot = {
                let mut st = lock_loaded();
                st.records.remove(&map_key).map(|prev| {
                    let prev_rev = st.rev;
                    st.rev = st.rev.saturating_add(1);
                    (
                        st.rev,
                        prev_rev,
                        prev,
                        st.records.values().cloned().collect::<Vec<_>>(),
                    )
                })
            };
            if let Some((rev, prev_rev, prev, snap)) = snapshot
                && let Some(err) = persist_or_rollback(map_key, rev, prev_rev, Some(prev), snap)
            {
                return err;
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
    if ns.is_empty() || ns.len() > MAX_KEY_LEN {
        return bad_request("invalid namespace");
    }
    if user_id.is_empty() || user_id.len() > MAX_KEY_LEN {
        return bad_request("invalid user id");
    }
    note_namespace(ns);
    let scope_uid = if user_id == "me" {
        local_identity().0
    } else {
        user_id.to_string()
    };
    let records = {
        let st = lock_loaded();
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
pub fn bulk_player_records(
    ns: &str,
    user_id: &str,
    public_only: bool,
    req: &Request,
) -> (u16, String) {
    if ns.is_empty() || ns.len() > MAX_KEY_LEN {
        return bad_request("invalid namespace");
    }
    if user_id.is_empty() || user_id.len() > MAX_KEY_LEN {
        return bad_request("invalid user id");
    }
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
    let data: Vec<Json> = {
        let st = lock_loaded();
        let mut key = (ns.to_string(), scope_uid, String::new());
        let mut out = Vec::with_capacity(keys.len());
        for k in &keys {
            key.2.clear();
            key.2.push_str(k);
            if let Some(rec) = st.records.get(&key)
                && (!public_only || rec.is_public)
            {
                out.push(record_to_json(rec));
            }
        }
        out
    };
    (200, Json::obj(vec![("data", Json::Arr(data))]).to_string())
}

/// Handles `/social/v1/public/namespaces/{ns}/users/{uid}/statitems...` locally.
pub fn handle_stats(ns: &str, req: &Request) -> (u16, String) {
    if ns.is_empty() || ns.len() > MAX_KEY_LEN {
        return bad_request("invalid namespace");
    }
    note_namespace(ns);
    let (me_id, _) = local_identity();
    if req.method == "PUT" || req.method == "POST" {
        if let Ok(body) = std::str::from_utf8(&req.body)
            && let Some(json) = Json::parse(body)
        {
            let updates: Vec<(String, f64)> = if !json.as_arr().is_empty() {
                json.as_arr()
                    .iter()
                    .take(256)
                    .filter_map(|it| {
                        let code = it.get_str("statCode")?;
                        if code.is_empty() || code.len() > MAX_KEY_LEN {
                            return None;
                        }
                        let inc = it.get("inc").as_f64().unwrap_or(0.0);
                        if !inc.is_finite() {
                            return None;
                        }
                        Some((code.to_string(), inc))
                    })
                    .collect()
            } else if let Some(code) = json.get_str("statCode")
                && !code.is_empty()
                && code.len() <= MAX_KEY_LEN
            {
                let inc = json.get("inc").as_f64().unwrap_or(0.0);
                if inc.is_finite() {
                    vec![(code.to_string(), inc)]
                } else {
                    vec![]
                }
            } else {
                vec![]
            };
            let results = {
                let mut st = lock_ordered(store(), LockLevel::SdkState, "accelbyte.storage");
                let mut out = Vec::new();
                let mut key = (ns.to_string(), String::new());
                for (code, inc) in updates {
                    key.1.clear();
                    key.1.push_str(&code);
                    let updated = if let Some(entry) = st.stats.get_mut(&key) {
                        let next = *entry + inc;
                        if !next.is_finite() {
                            continue;
                        }
                        *entry = next;
                        Some(*entry)
                    } else if st.stats.len() < 256 {
                        if !inc.is_finite() {
                            continue;
                        }
                        st.stats.insert((key.0.clone(), code.clone()), inc);
                        Some(inc)
                    } else {
                        None
                    };
                    if let Some(current) = updated {
                        out.push(Json::obj(vec![
                            ("statCode", Json::str(&code)),
                            ("success", Json::Bool(true)),
                            (
                                "details",
                                Json::obj(vec![("currentValue", Json::Num(current))]),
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
            path: "/cloudsave/v1/namespaces/testns/users/me/records/profile".into(),
            headers: vec![],
            body: br#"{"level":12,"class":"ranger"}"#.to_vec(),
        };
        let (code, body) = handle_player_record("testns", "me", "profile", false, &put_req);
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
        let (code, body) = handle_player_record("testns", "me", "profile", false, &get_req);
        assert_eq!(code, 200);
        assert_eq!(
            Json::parse(&body).unwrap().get("value").get_str("class"),
            Some("ranger")
        );

        let (code, list_body) = list_player_records("testns", "me", false);
        assert_eq!(code, 200);
        assert_eq!(
            Json::parse(&list_body).unwrap().get("data").as_arr().len(),
            1
        );
        // Public-only listing must not expose private records.
        let (code, pub_body) = list_player_records("testns", "me", true);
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
        let (code, _) = handle_player_record("testns", "me", "profile", false, &del_req);
        assert_eq!(code, 204);
        let (code, _) = handle_player_record("testns", "me", "profile", false, &get_req);
        assert_eq!(code, 404);
    }

    fn serialize_via_ast(snapshot: &[Record]) -> String {
        let items: Vec<Json> = snapshot
            .iter()
            .map(|r| {
                let val = Json::parse(r.value_json.as_str()).unwrap_or_else(|| Json::obj(vec![]));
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
        Json::obj(vec![("records", Json::Arr(items))]).to_string()
    }

    fn make_test_record(key: &str, ns: &str, uid: &str, val: &str, is_public: bool) -> Record {
        Record {
            key: key.to_string(),
            namespace: ns.to_string(),
            user_id: uid.to_string(),
            value_json: ValidatedJson::parse_or_empty(val),
            is_public,
            created_at: "2026-12-26T00:00:00Z".to_string(),
            updated_at: "2026-12-26T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn snapshot_serialization_matches_ast_and_handles_large_accounts() {
        let pad = "x".repeat(2048);
        let payload = format!(
            r#"{{"level":42,"class":"ranger","items":[1,2,3,4,5],"meta":{{"note":"{pad}"}}}}"#
        );
        let mut records = Vec::with_capacity(MAX_RECORDS);
        for i in 0..MAX_RECORDS {
            records.push(make_test_record(
                &format!("record_{i:04}"),
                "testns",
                "0123456789abcdef0123456789abcdef",
                &payload,
                i % 2 == 0,
            ));
        }

        let direct = serialize_snapshot(&records);
        let ast = serialize_via_ast(&records);
        assert_eq!(direct, ast);

        let parsed = Json::parse(&direct).expect("512-record snapshot parses");
        let arr = parsed.get("records").as_arr();
        assert_eq!(arr.len(), MAX_RECORDS);
        assert_eq!(arr[0].get_str("key"), Some("record_0000"));
        assert_eq!(arr[MAX_RECORDS - 1].get_str("key"), Some("record_0511"));
        assert_eq!(arr[0].get("value").get("level").as_i64(), Some(42));

        // Simulate rapid PUT/DELETE bursts on the snapshot and verify reload integrity.
        let mut burst = records;
        for i in 0..64 {
            burst.pop();
            burst.push(make_test_record(
                &format!("burst_{i:03}"),
                "testns",
                "u1",
                &format!(r#"{{"seq":{i}}}"#),
                true,
            ));
        }
        for _ in 0..16 {
            burst.pop();
        }
        let burst_json = serialize_snapshot(&burst);
        let burst_parsed = Json::parse(&burst_json).expect("burst snapshot parses");
        assert_eq!(burst_parsed.get("records").as_arr().len(), MAX_RECORDS - 16);
    }

    #[test]
    fn snapshot_escaping_handles_special_chars_and_defensive_fallback() {
        let special = "a\"b\\c\nd\re\tf\x00g\x08h\x0ci\x1fjé😀";
        let malformed_inputs = ["", "   \n\t ", "not-json", "{bad}", "{},{}", "\"a\",\"b\""];
        let mut records = vec![make_test_record(
            special,
            special,
            special,
            r#"{"ok":true}"#,
            true,
        )];
        for (idx, bad) in malformed_inputs.iter().enumerate() {
            records.push(make_test_record(
                &format!("bad_{idx}"),
                "ns",
                "u1",
                bad,
                false,
            ));
        }

        let direct = serialize_snapshot(&records);
        let ast = serialize_via_ast(&records)
            .replace(r"\u0008", r"\b")
            .replace(r"\u000c", r"\f");
        assert_eq!(direct, ast);

        let parsed = Json::parse(&direct).expect("escaped snapshot parses");
        let arr = parsed.get("records").as_arr();
        assert_eq!(arr.len(), 1 + malformed_inputs.len());
        assert_eq!(arr[0].get_str("key"), Some(special));
        assert_eq!(arr[0].get_str("namespace"), Some(special));
        assert_eq!(arr[0].get_str("user_id"), Some(special));
        for (idx, rec) in arr[1..].iter().enumerate() {
            assert_eq!(
                rec.get("value").as_obj().len(),
                0,
                "malformed input {idx} ({:?}) did not fall back to empty object",
                malformed_inputs[idx]
            );
            assert_eq!(records[idx + 1].value_json.as_str(), "{}");
        }
    }

    #[test]
    fn persist_snapshot_enforces_rev_monotonicity() {
        let dir =
            std::env::temp_dir().join(format!("pp_accelbyte_storage_rev_{}", std::process::id()));
        let path = dir.join("cloudsave.json");
        let lock = Mutex::new("test.accelbyte.persist", 0u64);

        let snap_v2 = vec![make_test_record("k", "ns", "u1", r#"{"rev":2}"#, true)];
        let snap_v1 = vec![make_test_record("k", "ns", "u1", r#"{"rev":1}"#, true)];
        let snap_v3 = vec![make_test_record("k", "ns", "u1", r#"{"rev":3}"#, true)];

        assert!(persist_snapshot_to(&path, &lock, 2, &snap_v2).expect("rev 2 persist"));
        // Stale or duplicate revisions must be rejected without overwriting disk.
        assert!(!persist_snapshot_to(&path, &lock, 1, &snap_v1).expect("rev 1 skipped"));
        assert!(!persist_snapshot_to(&path, &lock, 2, &snap_v1).expect("rev 2 dup skipped"));

        let on_disk = std::fs::read_to_string(&path).expect("read rev 2 file");
        let parsed = Json::parse(&on_disk).expect("parse rev 2 file");
        assert_eq!(
            parsed.get("records").as_arr()[0]
                .get("value")
                .get("rev")
                .as_i64(),
            Some(2)
        );

        assert!(persist_snapshot_to(&path, &lock, 3, &snap_v3).expect("rev 3 persist"));
        let on_disk = std::fs::read_to_string(&path).expect("read rev 3 file");
        let parsed = Json::parse(&on_disk).expect("parse rev 3 file");
        assert_eq!(
            parsed.get("records").as_arr()[0]
                .get("value")
                .get("rev")
                .as_i64(),
            Some(3)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_get_reuses_key_preserving_order_and_skipping_missing() {
        let mut records = std::collections::HashMap::new();
        records.insert(
            ("ns1".to_string(), "u1".to_string(), "k1".to_string()),
            make_test_record("k1", "ns1", "u1", r#"{"v":1}"#, true),
        );
        records.insert(
            ("ns1".to_string(), "u1".to_string(), "k3".to_string()),
            make_test_record("k3", "ns1", "u1", r#"{"v":3}"#, true),
        );

        let keys = ["k3", "missing", "k1", "also_missing"];
        let mut key = ("ns1".to_string(), "u1".to_string(), String::new());
        let mut got = Vec::new();
        for k in keys {
            key.2.clear();
            key.2.push_str(k);
            if let Some(rec) = records.get(&key) {
                got.push(record_to_json(rec));
            }
        }

        let got_keys: Vec<&str> = got.iter().filter_map(|j| j.get_str("key")).collect();
        assert_eq!(got_keys, vec!["k3", "k1"]);
    }

    #[test]
    fn rejects_overlong_namespace_and_user_id() {
        let long = "x".repeat(MAX_KEY_LEN + 1);
        assert_eq!(list_player_records(&long, "me", false).0, 400);
        assert_eq!(list_player_records("ns", &long, false).0, 400);
        let req = Request {
            method: "GET".into(),
            path: "/social".into(),
            headers: vec![],
            body: vec![],
        };
        assert_eq!(handle_stats(&long, &req).0, 400);
    }
}
