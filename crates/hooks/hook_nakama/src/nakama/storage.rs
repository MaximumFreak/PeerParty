//! Local per-player Nakama Storage Engine (`/v2/storage`).
//!
//! Stores JSON objects under `<nakama_dir>/storage/<collection>/<key>.json` with
//! SHA-256 version hashes and optimistic concurrency checks (`version: "*"` requires
//! non-existence; non-empty `version` requires an exact match).

use std::path::{Path, PathBuf};

use peerparty_core::sync::traced::Mutex;

use crate::https::Request;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;
use crate::util::local_store;
use crate::util::time::now_iso;

use super::auth::{local_identity, query_one, version_hash};
use super::config;

const MAX_OBJECTS_PER_REQ: usize = 256;
const MAX_VALUE_BYTES: usize = 1 << 20;

static STORAGE_LOCK: Mutex<()> = Mutex::new("nakama.storage", ());

struct StoredRecord {
    collection: String,
    key: String,
    user_id: String,
    value: String,
    version: String,
    permission_read: i64,
    permission_write: i64,
    create_time: String,
    update_time: String,
}

impl StoredRecord {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("collection", Json::str(&self.collection)),
            ("key", Json::str(&self.key)),
            ("user_id", Json::str(&self.user_id)),
            ("value", Json::str(&self.value)),
            ("version", Json::str(&self.version)),
            ("permission_read", Json::int(self.permission_read)),
            ("permission_write", Json::int(self.permission_write)),
            ("create_time", Json::str(&self.create_time)),
            ("update_time", Json::str(&self.update_time)),
        ])
    }

    fn from_json(j: &Json) -> Option<Self> {
        Some(Self {
            collection: j.get_str("collection")?.to_string(),
            key: j.get_str("key")?.to_string(),
            user_id: j.get_str("user_id").unwrap_or_default().to_string(),
            value: j.get_str("value").unwrap_or("{}").to_string(),
            version: j.get_str("version").unwrap_or_default().to_string(),
            permission_read: j.get("permission_read").as_i64().unwrap_or(1),
            permission_write: j.get("permission_write").as_i64().unwrap_or(1),
            create_time: j.get_str("create_time").unwrap_or_default().to_string(),
            update_time: j.get_str("update_time").unwrap_or_default().to_string(),
        })
    }
}

fn storage_root(override_dir: Option<&Path>) -> Option<PathBuf> {
    let base = match override_dir {
        Some(d) => d.to_path_buf(),
        None => config::store_dir()?,
    };
    Some(base.join("storage"))
}

fn object_path(root: &Path, collection: &str, key: &str) -> Option<PathBuf> {
    if collection.is_empty() || key.is_empty() {
        return None;
    }
    let col = local_store::component(collection);
    let fname = local_store::file_name(&format!("{key}.json"))?;
    Some(root.join(col).join(fname))
}

fn read_record(path: &Path) -> Option<StoredRecord> {
    let limit = (MAX_VALUE_BYTES + 4096) as u64;
    let buf = local_store::read_bounded(path, limit).ok()?;
    let text = std::str::from_utf8(&buf).ok()?;
    let j = Json::parse(text)?;
    StoredRecord::from_json(&j)
}

/// `POST /v2/storage` — reads requested `(collection, key, user_id)` storage objects.
pub fn read_objects(req: &Request) -> (u16, String) {
    read_objects_in(req, None)
}

fn read_objects_in(req: &Request, override_dir: Option<&Path>) -> (u16, String) {
    // Individual files are written atomically via temp+rename, so reads do not need STORAGE_LOCK.
    let Some(root) = storage_root(override_dir) else {
        return (200, r#"{"objects":[]}"#.to_string());
    };
    let Some(body) = Json::parse(&String::from_utf8_lossy(&req.body)) else {
        return (400, r#"{"code":3,"message":"invalid JSON"}"#.to_string());
    };
    let mut found = Vec::new();
    for item in body
        .get("object_ids")
        .as_arr()
        .iter()
        .take(MAX_OBJECTS_PER_REQ)
    {
        let Some(col) = item.get_str("collection") else {
            continue;
        };
        let Some(key) = item.get_str("key") else {
            continue;
        };
        if let Some(path) = object_path(&root, col, key)
            && let Some(rec) = read_record(&path)
        {
            found.push(rec.to_json());
        }
    }
    (
        200,
        Json::obj(vec![("objects", Json::Arr(found))]).to_string(),
    )
}

/// `PUT /v2/storage` — writes storage objects with version hash & optimistic locking.
pub fn write_objects(req: &Request) -> (u16, String) {
    write_objects_in(req, None)
}

fn write_objects_in(req: &Request, override_dir: Option<&Path>) -> (u16, String) {
    let _guard = lock_ordered(&STORAGE_LOCK, LockLevel::SdkState, "nakama.storage");
    let Some(root) = storage_root(override_dir) else {
        return (
            500,
            r#"{"code":13,"message":"storage unavailable"}"#.to_string(),
        );
    };
    let Some(body) = Json::parse(&String::from_utf8_lossy(&req.body)) else {
        return (400, r#"{"code":3,"message":"invalid JSON"}"#.to_string());
    };
    let (my_uid, _) = local_identity();
    let now = now_iso();
    // Phase 1: validate every object in the batch before creating directories or writing
    // any file so a failed item never leaves a partial batch committed on disk.
    let mut staged: Vec<(std::path::PathBuf, StoredRecord, Json)> = Vec::new();
    let mut seen_versions: std::collections::HashMap<std::path::PathBuf, String> =
        std::collections::HashMap::new();
    for item in body
        .get("objects")
        .as_arr()
        .iter()
        .take(MAX_OBJECTS_PER_REQ)
    {
        let Some(col) = item.get_str("collection") else {
            continue;
        };
        let Some(key) = item.get_str("key") else {
            continue;
        };
        let value = item.get_str("value").unwrap_or("{}");
        if value.len() > MAX_VALUE_BYTES {
            return (
                400,
                r#"{"code":3,"message":"storage value exceeds size limit"}"#.to_string(),
            );
        }
        let Some(path) = object_path(&root, col, key) else {
            return (
                400,
                r#"{"code":3,"message":"invalid collection or key"}"#.to_string(),
            );
        };
        let expected_version = item.get_str("version").unwrap_or_default();
        let disk_existing = read_record(&path);
        let current_version = seen_versions
            .get(&path)
            .map(String::as_str)
            .or_else(|| disk_existing.as_ref().map(|r| r.version.as_str()));
        if expected_version == "*" && current_version.is_some() {
            return (
                400,
                r#"{"code":3,"message":"storage object already exists"}"#.to_string(),
            );
        }
        if !expected_version.is_empty() && expected_version != "*" {
            let matches = current_version.is_some_and(|v| v == expected_version);
            if !matches {
                return (
                    400,
                    r#"{"code":3,"message":"storage version mismatch"}"#.to_string(),
                );
            }
        }
        let version = version_hash(value.as_bytes());
        let create_time = disk_existing
            .map(|r| r.create_time)
            .unwrap_or_else(|| now.clone());
        let rec = StoredRecord {
            collection: col.to_string(),
            key: key.to_string(),
            user_id: my_uid.clone(),
            value: value.to_string(),
            version: version.clone(),
            permission_read: item.get("permission_read").as_i64().unwrap_or(1),
            permission_write: item.get("permission_write").as_i64().unwrap_or(1),
            create_time,
            update_time: now.clone(),
        };
        let ack = Json::obj(vec![
            ("collection", Json::str(col)),
            ("key", Json::str(key)),
            ("version", Json::str(&version)),
            ("user_id", Json::str(&my_uid)),
        ]);
        seen_versions.insert(path.clone(), version);
        staged.push((path, rec, ack));
    }

    // Phase 2: commit all validated records atomically per file, rolling back on failure.
    let mut acks = Vec::with_capacity(staged.len());
    let mut committed: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::with_capacity(staged.len());
    for (path, rec, ack) in staged {
        let prev_bytes = match local_store::read_bounded(&path, (MAX_VALUE_BYTES + 4096) as u64) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                crate::log!(
                    "nakama storage: failed reading prior state of {}: {e}",
                    path.display()
                );
                rollback_writes(&committed);
                return (
                    500,
                    r#"{"code":13,"message":"failed to persist storage object"}"#.to_string(),
                );
            }
        };
        if let Err(e) = local_store::write_atomic(&path, rec.to_json().to_string().as_bytes()) {
            crate::log!("nakama storage: failed writing {}: {e}", path.display());
            rollback_writes(&committed);
            return (
                500,
                r#"{"code":13,"message":"failed to persist storage object"}"#.to_string(),
            );
        }
        committed.push((path, prev_bytes));
        acks.push(ack);
    }
    (200, Json::obj(vec![("acks", Json::Arr(acks))]).to_string())
}

fn rollback_writes(committed: &[(PathBuf, Option<Vec<u8>>)]) {
    for (path, prev) in committed.iter().rev() {
        match prev {
            Some(bytes) => {
                if let Err(e) = local_store::write_atomic(path, bytes) {
                    crate::log!(
                        "nakama storage: rollback restore failed for {}: {e}",
                        path.display()
                    );
                }
            }
            None => {
                if let Err(e) = std::fs::remove_file(path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    crate::log!(
                        "nakama storage: rollback remove failed for {}: {e}",
                        path.display()
                    );
                }
            }
        }
    }
}

/// `PUT /v2/storage/delete` — deletes requested storage objects.
pub fn delete_objects(req: &Request) -> (u16, String) {
    delete_objects_in(req, None)
}

fn delete_objects_in(req: &Request, override_dir: Option<&Path>) -> (u16, String) {
    let _guard = lock_ordered(&STORAGE_LOCK, LockLevel::SdkState, "nakama.storage");
    let Some(root) = storage_root(override_dir) else {
        return (200, "{}".to_string());
    };
    let Some(body) = Json::parse(&String::from_utf8_lossy(&req.body)) else {
        return (400, r#"{"code":3,"message":"invalid JSON"}"#.to_string());
    };
    // Phase 1: verify all expected versions against disk before deleting any file.
    let mut to_delete = Vec::new();
    for item in body
        .get("object_ids")
        .as_arr()
        .iter()
        .take(MAX_OBJECTS_PER_REQ)
    {
        let Some(col) = item.get_str("collection") else {
            continue;
        };
        let Some(key) = item.get_str("key") else {
            continue;
        };
        let expected_version = item.get_str("version").unwrap_or_default();
        if let Some(path) = object_path(&root, col, key) {
            if !expected_version.is_empty()
                && let Some(rec) = read_record(&path)
                && rec.version != expected_version
            {
                return (
                    400,
                    r#"{"code":3,"message":"storage version mismatch"}"#.to_string(),
                );
            }
            to_delete.push(path);
        }
    }
    // Phase 2: delete validated paths, rolling back earlier deletions on error.
    let mut deleted: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::with_capacity(to_delete.len());
    for path in to_delete {
        let prev_bytes = match local_store::read_bounded(&path, (MAX_VALUE_BYTES + 4096) as u64) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                crate::log!(
                    "nakama storage: failed reading prior state of {}: {e}",
                    path.display()
                );
                rollback_writes(&deleted);
                return (
                    500,
                    r#"{"code":13,"message":"failed to delete storage object"}"#.to_string(),
                );
            }
        };
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            crate::log!("nakama storage: failed deleting {}: {e}", path.display());
            rollback_writes(&deleted);
            return (
                500,
                r#"{"code":13,"message":"failed to delete storage object"}"#.to_string(),
            );
        }
        if prev_bytes.is_some() {
            deleted.push((path, prev_bytes));
        }
    }
    (200, "{}".to_string())
}

/// `GET /v2/storage/{collection}` and `GET /v2/storage/{collection}/{user_id}`
pub fn list_objects(collection: &str, query: &[(String, String)]) -> (u16, String) {
    list_objects_in(collection, query, None)
}

fn list_objects_in(
    collection: &str,
    query: &[(String, String)],
    override_dir: Option<&Path>,
) -> (u16, String) {
    // Individual files are written atomically via temp+rename, so directory listing does not need STORAGE_LOCK.
    let limit = query_one(query, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, MAX_OBJECTS_PER_REQ);
    let Some(root) = storage_root(override_dir) else {
        return (200, r#"{"objects":[],"cursor":""}"#.to_string());
    };
    let col_dir = root.join(local_store::component(collection));
    let Ok(entries) = std::fs::read_dir(&col_dir) else {
        return (200, r#"{"objects":[],"cursor":""}"#.to_string());
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        if records.len() >= limit {
            break;
        }
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        if let Some(rec) = read_record(&path) {
            records.push(rec.to_json());
        }
    }
    let out = Json::obj(vec![
        ("objects", Json::Arr(records)),
        ("cursor", Json::str("")),
    ]);
    (200, out.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req_json(method: &str, path: &str, body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn write_read_version_check_list_and_delete() {
        let dir = std::env::temp_dir().join(format!("peerparty-nk-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Create with version "*" succeeds once, then conflicts on second attempt.
        let write_req = req_json(
            "PUT",
            "/v2/storage",
            r#"{"objects":[{"collection":"saves","key":"slot1","value":"{\"hp\":100}","version":"*"}]}"#,
        );
        let (st, resp) = write_objects_in(&write_req, Some(&dir));
        assert_eq!(st, 200);
        let acks = Json::parse(&resp).unwrap();
        let ver = acks.get("acks").as_arr()[0]
            .get_str("version")
            .unwrap()
            .to_string();
        assert!(!ver.is_empty());

        let (st_dup, _) = write_objects_in(&write_req, Some(&dir));
        assert_eq!(st_dup, 400, "version '*' must reject existing object");

        // Read back.
        let read_req = req_json(
            "POST",
            "/v2/storage",
            r#"{"object_ids":[{"collection":"saves","key":"slot1"}]}"#,
        );
        let (st_r, resp_r) = read_objects_in(&read_req, Some(&dir));
        assert_eq!(st_r, 200);
        let objs = Json::parse(&resp_r).unwrap();
        assert_eq!(objs.get("objects").as_arr().len(), 1);
        assert_eq!(
            objs.get("objects").as_arr()[0].get_str("value"),
            Some(r#"{"hp":100}"#)
        );

        // List collection.
        let (st_l, resp_l) = list_objects_in("saves", &[], Some(&dir));
        assert_eq!(st_l, 200);
        assert_eq!(
            Json::parse(&resp_l).unwrap().get("objects").as_arr().len(),
            1
        );

        // Delete with wrong version fails, right version succeeds.
        let del_bad = req_json(
            "PUT",
            "/v2/storage/delete",
            r#"{"object_ids":[{"collection":"saves","key":"slot1","version":"wrong"}]}"#,
        );
        assert_eq!(delete_objects_in(&del_bad, Some(&dir)).0, 400);

        let del_ok = req_json(
            "PUT",
            "/v2/storage/delete",
            &format!(
                r#"{{"object_ids":[{{"collection":"saves","key":"slot1","version":"{ver}"}}]}}"#
            ),
        );
        assert_eq!(delete_objects_in(&del_ok, Some(&dir)).0, 200);

        let (_, resp_after) = list_objects_in("saves", &[], Some(&dir));
        assert!(
            Json::parse(&resp_after)
                .unwrap()
                .get("objects")
                .as_arr()
                .is_empty()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_write_validates_all_objects_before_committing() {
        let dir =
            std::env::temp_dir().join(format!("peerparty_nakama_batch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);

        // First object is valid, second object fails optimistic-concurrency version check.
        let bad_batch = req_json(
            "PUT",
            "/v2/storage",
            r#"{"objects":[{"collection":"saves","key":"first","value":"{\"ok\":true}"},{"collection":"saves","key":"second","value":"{\"x\":1}","version":"does-not-exist"}]}"#,
        );
        let (status, _) = write_objects_in(&bad_batch, Some(&dir));
        assert_eq!(status, 400);

        let (_, list_resp) = list_objects_in("saves", &[], Some(&dir));
        assert!(
            Json::parse(&list_resp)
                .unwrap()
                .get("objects")
                .as_arr()
                .is_empty(),
            "first object must not be written when a later item fails validation"
        );

        // First object is valid, second object exceeds MAX_VALUE_BYTES.
        let big = "x".repeat(MAX_VALUE_BYTES + 1);
        let big_body = format!(
            r#"{{"objects":[{{"collection":"saves","key":"first","value":"{{}}"}},{{"collection":"saves","key":"big","value":"{big}"}}]}}"#
        );
        let big_req = req_json("PUT", "/v2/storage", &big_body);
        assert_eq!(write_objects_in(&big_req, Some(&dir)).0, 400);

        let (_, list_after) = list_objects_in("saves", &[], Some(&dir));
        assert!(
            Json::parse(&list_after)
                .unwrap()
                .get("objects")
                .as_arr()
                .is_empty(),
            "first object must not be written when a later item exceeds MAX_VALUE_BYTES"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_writes_restores_overwritten_and_removes_created() {
        let dir =
            std::env::temp_dir().join(format!("peerparty_nakama_rollback_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let existing = dir.join("existing.json");
        let created = dir.join("created.json");
        std::fs::write(&existing, b"old-bytes").unwrap();
        std::fs::write(&existing, b"new-bytes").unwrap();
        std::fs::write(&created, b"temp-bytes").unwrap();

        rollback_writes(&[
            (existing.clone(), Some(b"old-bytes".to_vec())),
            (created.clone(), None),
        ]);

        assert_eq!(std::fs::read(&existing).unwrap(), b"old-bytes");
        assert!(!created.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_objects_tolerates_not_found_and_errors_on_dir() {
        let dir =
            std::env::temp_dir().join(format!("peerparty_nakama_delerr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let missing = req_json(
            "PUT",
            "/v2/storage/delete",
            r#"{"object_ids":[{"collection":"saves","key":"missing"}]}"#,
        );
        assert_eq!(delete_objects_in(&missing, Some(&dir)).0, 200);

        let root = storage_root(Some(&dir)).unwrap();
        let dir_path = object_path(&root, "saves", "adir").unwrap();
        std::fs::create_dir_all(&dir_path).unwrap();
        let bad = req_json(
            "PUT",
            "/v2/storage/delete",
            r#"{"object_ids":[{"collection":"saves","key":"adir"}]}"#,
        );
        assert_eq!(delete_objects_in(&bad, Some(&dir)).0, 500);

        // Mid-batch delete error restores files deleted earlier in the same batch.
        let seed = req_json(
            "PUT",
            "/v2/storage",
            r#"{"objects":[{"collection":"saves","key":"keep","value":"{\"hp\":77}"}]}"#,
        );
        assert_eq!(write_objects_in(&seed, Some(&dir)).0, 200);
        let mid_fail = req_json(
            "PUT",
            "/v2/storage/delete",
            r#"{"object_ids":[{"collection":"saves","key":"keep"},{"collection":"saves","key":"adir"}]}"#,
        );
        assert_eq!(delete_objects_in(&mid_fail, Some(&dir)).0, 500);
        let read_req = req_json(
            "POST",
            "/v2/storage",
            r#"{"object_ids":[{"collection":"saves","key":"keep"}]}"#,
        );
        let (st_r, resp_r) = read_objects_in(&read_req, Some(&dir));
        assert_eq!(st_r, 200);
        let objs = Json::parse(&resp_r).unwrap();
        assert_eq!(objs.get("objects").as_arr().len(), 1);
        assert_eq!(
            objs.get("objects").as_arr()[0].get_str("value"),
            Some(r#"{"hp":77}"#)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_and_delete_reject_oversized_existing_backup_files() {
        let dir =
            std::env::temp_dir().join(format!("peerparty_nakama_oversize_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let root = storage_root(Some(&dir)).unwrap();
        let big_path = object_path(&root, "saves", "huge").unwrap();
        std::fs::create_dir_all(big_path.parent().unwrap()).unwrap();
        let oversized = vec![b'a'; MAX_VALUE_BYTES + 4097];
        std::fs::write(&big_path, &oversized).unwrap();

        let write_req = req_json(
            "PUT",
            "/v2/storage",
            r#"{"objects":[{"collection":"saves","key":"huge","value":"{\"ok\":true}"}]}"#,
        );
        assert_eq!(write_objects_in(&write_req, Some(&dir)).0, 500);

        let del_req = req_json(
            "PUT",
            "/v2/storage/delete",
            r#"{"object_ids":[{"collection":"saves","key":"huge"}]}"#,
        );
        assert_eq!(delete_objects_in(&del_req, Some(&dir)).0, 500);
        assert!(big_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
