//! Cloud Save and Remote Config, answered from disk. With the stand-in on, the game
//! signs in with PeerParty's token, which Unity's real services would refuse; so the
//! player's saves and the game's remote settings come from here instead.
//!
//! - Cloud Save v1 (cloud-save.services.api.unity.com): player data (default, public
//!   and protected) and custom items, kept per owner in
//!   `%LOCALAPPDATA%\peerparty\ugs\<game>\cloud-save\<owner>\<access>.json`. Items carry
//!   write locks as Unity's do: a write naming an old lock is a conflict. Queries find
//!   nothing; other players' data lives on their PCs. Files (the files API) aren't kept.
//! - Remote Config (config.unity3d.com): the settings in
//!   `%LOCALAPPDATA%\peerparty\ugs\<game>\remote-config.json` (a JSON object of keys
//!   and values, for anyone who wants to give a game its settings), else none, which
//!   leaves the game on its built-in defaults.
//!
//! Routes and bodies per services.docs.unity.com/cloud-save/v1 and the Remote Config
//! runtime's request (`/api/v1/settings`, `configs.settings` in the answer).
//! `PEERPARTY_UGS_DIR` replaces the folder, for tests.

use peerparty_core::sync::traced;
use std::path::{Path, PathBuf};

use crate::log;
use crate::util::http;
use crate::util::json::Json;
use crate::util::local_store;

use super::error_body;
use crate::util::encoding::random_text;
use crate::util::time::now_iso;

type Reply = (u16, String);

const NOT_FOUND: u32 = 7006;
const CONFLICT: u32 = 7008;
const LOCK_ALPHABET: &[u8] = b"0123456789abcdef";

/// One write at a time per Cloud Save file: read-modify-write without blocking unrelated stores.
pub(crate) struct DataState {
    files: traced::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<traced::Mutex<()>>>>,
}

impl DataState {
    pub(crate) fn new() -> Self {
        Self {
            files: traced::Mutex::new("ugs.data.files", std::collections::HashMap::new()),
        }
    }

    fn path_lock(&self, path: &Path) -> std::sync::Arc<traced::Mutex<()>> {
        let mut map = super::lock_sdk(&self.files, "ugs.data.files");
        if map.len() > 256 {
            map.retain(|_, lock| std::sync::Arc::strong_count(lock) > 1);
        }
        std::sync::Arc::clone(
            map.entry(path.to_path_buf())
                .or_insert_with(|| std::sync::Arc::new(traced::Mutex::new("ugs.data.file", ()))),
        )
    }
}

fn root() -> Option<PathBuf> {
    crate::config::HookConfig::global()
        .ugs_dir()
        .or_else(|| local_store::game_dir("ugs"))
}

fn store_path(root: Option<&Path>, owner: &str, access: &str) -> Option<PathBuf> {
    Some(
        root?
            .join("cloud-save")
            .join(local_store::component(owner))
            .join(format!("{}.json", local_store::component(access))),
    )
}

/// Maximum bytes read from or written to a local Cloud Save JSON file.
const MAX_STORE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of items stored in a single local Cloud Save file.
const MAX_STORE_ITEMS: usize = 4_096;
/// Maximum UTF-8 byte length of a single Cloud Save item key.
const MAX_KEY_BYTES: usize = 256;
/// Maximum serialized JSON byte length of a single Cloud Save item value.
const MAX_VALUE_BYTES: usize = 1024 * 1024;

/// key -> {value, writeLock, created, modified}, in key order.
/// A file there that isn't such an object is kept aside (`saves::set_aside_unreadable`)
/// rather than overwritten by the next write.
fn load(path: &Option<PathBuf>) -> Vec<(String, Json)> {
    let Some(p) = path else { return Vec::new() };
    let text = match local_store::read_to_string_bounded(p, MAX_STORE_BYTES) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            crate::saves::set_aside_unreadable(p, "ugs cloud-save");
            return Vec::new();
        }
        Err(e) => {
            log!("ugs cloud-save: couldn't read {}: {e}", p.display());
            return Vec::new();
        }
    };
    match Json::parse(&text) {
        Some(Json::Obj(items)) => items,
        _ => {
            crate::saves::set_aside_unreadable(p, "ugs cloud-save");
            Vec::new()
        }
    }
}

fn save_serialized(path: &Option<PathBuf>, encoded: &str) -> bool {
    let Some(p) = path else { return false };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    crate::ipc::local_store("Unity Cloud Save", p);
    let ok = crate::saves::write_whole(p, encoded.as_bytes()).is_ok();
    if !ok {
        log!("ugs cloud-save: couldn't write {}", p.display());
    }
    ok
}

fn save(path: &Option<PathBuf>, items: &[(String, Json)]) -> bool {
    save_serialized(path, &Json::Obj(items.to_vec()).to_string())
}

fn payload_too_large(msg: &str) -> Reply {
    (413, error_body(413, 0, "Payload Too Large", msg))
}

fn validate_item(key: &str, value: &Json) -> Result<(), Reply> {
    if key.len() > MAX_KEY_BYTES {
        return Err(payload_too_large("cloud save key exceeds maximum length"));
    }
    if value.to_string().len() > MAX_VALUE_BYTES {
        return Err(payload_too_large("cloud save value exceeds maximum size"));
    }
    Ok(())
}

fn validate_and_encode(items: Vec<(String, Json)>) -> Result<String, Reply> {
    if items.len() > MAX_STORE_ITEMS {
        return Err(payload_too_large("cloud save item limit exceeded"));
    }
    let encoded = Json::Obj(items).to_string();
    if encoded.len() as u64 > MAX_STORE_BYTES {
        return Err(payload_too_large("cloud save exceeds maximum size"));
    }
    Ok(encoded)
}

#[cfg(test)]
fn query_param(path: &str, name: &str) -> Option<String> {
    let (_, pairs) = http::split_path_query(path);
    http::query_one(&pairs, name).map(str::to_string)
}

fn item_json(key: &str, item: &Json, with_value: bool) -> Json {
    let mut v = vec![("key", Json::str(key))];
    if with_value {
        v.push(("value", item.get("value").clone()));
    }
    v.push(("writeLock", item.get("writeLock").clone()));
    v.push((
        "modified",
        Json::obj(vec![("date", item.get("modified").clone())]),
    ));
    v.push((
        "created",
        Json::obj(vec![("date", item.get("created").clone())]),
    ));
    Json::obj(v)
}

fn listing(items: &[(String, Json)], keys: &[&str], with_value: bool) -> Reply {
    let results: Vec<Json> = items
        .iter()
        .filter(|(k, _)| keys.is_empty() || keys.contains(&k.as_str()))
        .map(|(k, i)| item_json(k, i, with_value))
        .collect();
    (
        200,
        Json::obj(vec![
            ("results", Json::Arr(results)),
            ("links", Json::obj(vec![("next", Json::Null)])),
        ])
        .to_string(),
    )
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct WriteLockConflict(String);

/// Sets one item; Err(key) on a write-lock conflict.
fn set(
    items: &mut Vec<(String, Json)>,
    key: &str,
    value: Json,
    lock: Option<&str>,
) -> Result<String, WriteLockConflict> {
    let now = now_iso();
    let fresh = random_text(32, LOCK_ALPHABET);
    match items.iter_mut().find(|(k, _)| k == key) {
        Some((_, item)) => {
            if lock.is_some_and(|l| !l.is_empty() && Some(l) != item.get("writeLock").as_str()) {
                return Err(WriteLockConflict(key.to_string()));
            }
            let created = item.get("created").clone();
            *item = Json::obj(vec![
                ("value", value),
                ("writeLock", Json::str(fresh.clone())),
                ("created", created),
                ("modified", Json::str(now)),
            ]);
        }
        None => {
            if lock.is_some_and(|l| !l.is_empty()) {
                return Err(WriteLockConflict(key.to_string()));
            }
            items.push((
                key.to_string(),
                Json::obj(vec![
                    ("value", value),
                    ("writeLock", Json::str(fresh.clone())),
                    ("created", Json::str(now.clone())),
                    ("modified", Json::str(now)),
                ]),
            ));
            items.sort_by(|a, b| a.0.cmp(&b.0));
        }
    }
    Ok(fresh)
}

/// The store couldn't be written: the game hears its save didn't happen.
fn not_saved() -> Reply {
    (
        500,
        error_body(
            500,
            0,
            "Internal Server Error",
            "peerparty couldn't write this save to disk",
        ),
    )
}

fn conflict(key: &str) -> Reply {
    (
        409,
        error_body(
            409,
            CONFLICT,
            "Conflict",
            &format!("the write lock for {key} doesn't match"),
        ),
    )
}

/// Cloud Save: `path` with its query.
pub fn cloud_save(method: &str, path: &str, body: &Json) -> Reply {
    cloud_save_in(root().as_deref(), method, path, body)
}

fn cloud_save_in(base: Option<&Path>, method: &str, path: &str, body: &Json) -> Reply {
    let route = path.split('?').next().unwrap_or_default();
    let mut it = route.trim_matches('/').split('/');
    // v1 / data / projects / <project> / ...
    let valid_prefix = matches!(
        (it.next(), it.next(), it.next(), it.next()),
        (Some("v1"), Some("data"), Some("projects"), Some(_))
    );
    let r0 = it.next();
    if !valid_prefix || r0.is_none() {
        crate::log::gap(
            "ugs",
            &format!("{method} cloud-save{route} (not carried, 404)"),
        );
        return (
            404,
            error_body(
                404,
                NOT_FOUND,
                "Not Found",
                "not a peerparty Cloud Save route",
            ),
        );
    }
    let (r1, r2, r3, r4) = (it.next(), it.next(), it.next(), it.next());
    let extra = it.next().is_some();
    // players/<id>[/public|/protected|/default]/<op...> or custom/<id>/<op...>
    let (owner, access, op): (String, &str, (Option<&str>, Option<&str>, bool)) =
        match (r0, r1, r2, r3, r4, extra) {
            (Some("players"), Some("public"), Some("query"), None, None, false)
            | (Some("custom"), Some("query"), None, None, None, false) => {
                return (
                    200,
                    Json::obj(vec![("results", Json::Arr(vec![]))]).to_string(),
                );
            }
            (
                Some("players"),
                Some(id),
                Some(kind @ ("public" | "protected" | "default")),
                a,
                b,
                more,
            ) => (id.to_string(), kind, (a, b, more)),
            (Some("players"), Some(id), a, b, c, more) => {
                (id.to_string(), "default", (a, b, c.is_some() || more))
            }
            (Some("custom"), Some(id), a, b, c, more) => (
                format!("custom-{id}"),
                "custom",
                (a, b, c.is_some() || more),
            ),
            _ => {
                crate::log::gap(
                    "ugs",
                    &format!("{method} cloud-save{route} (not carried, 404)"),
                );
                return (
                    404,
                    error_body(
                        404,
                        NOT_FOUND,
                        "Not Found",
                        "not a peerparty Cloud Save route",
                    ),
                );
            }
        };
    let path_buf = store_path(base, &owner, access);
    let path_lock = path_buf
        .as_deref()
        .map(|p| super::state().data.path_lock(p));
    let _guard = path_lock
        .as_deref()
        .map(|l| super::lock_sdk(l, "ugs.data.file"));
    let mut items = load(&path_buf);
    let writable = access != "protected" && access != "custom";
    let reply = match (method, op) {
        ("GET", (Some("items"), None, false)) | ("GET", (Some("keys"), None, false)) => {
            let (_, query_pairs) = http::split_path_query(path);
            let keys: Vec<&str> = http::query_all(&query_pairs, "keys")
                .into_iter()
                .flat_map(|k| k.split(',').filter(|s| !s.is_empty()))
                .collect();
            listing(&items, &keys, op.0 == Some("items"))
        }
        ("POST", (Some("items"), None, false)) if writable => {
            let key = body.get("key").as_str().unwrap_or_default();
            let value = body.get("value");
            if let Err(reply) = validate_item(key, value) {
                return reply;
            }
            match set(
                &mut items,
                key,
                value.clone(),
                body.get("writeLock").as_str(),
            ) {
                Ok(lock) => {
                    let encoded = match validate_and_encode(items) {
                        Ok(s) => s,
                        Err(reply) => return reply,
                    };
                    if !save_serialized(&path_buf, &encoded) {
                        return not_saved();
                    }
                    (
                        200,
                        Json::obj(vec![("writeLock", Json::str(lock))]).to_string(),
                    )
                }
                Err(k) => conflict(&k.0),
            }
        }
        ("POST", (Some("item-batch"), None, false)) if writable => {
            let arr = body.get("data").as_arr();
            if arr.len() > MAX_STORE_ITEMS {
                return payload_too_large("cloud save item limit exceeded");
            }
            let mut results = Vec::new();
            for d in arr {
                let key = d.get("key").as_str().unwrap_or_default();
                let value = d.get("value");
                if let Err(reply) = validate_item(key, value) {
                    return reply;
                }
                if items.len() > MAX_STORE_ITEMS
                    || (items.len() == MAX_STORE_ITEMS && !items.iter().any(|(k, _)| k == key))
                {
                    return payload_too_large("cloud save item limit exceeded");
                }
                match set(&mut items, key, value.clone(), d.get("writeLock").as_str()) {
                    Ok(lock) => results.push(Json::obj(vec![
                        ("key", Json::str(key)),
                        ("writeLock", Json::str(lock)),
                    ])),
                    Err(k) => return conflict(&k.0),
                }
            }
            let encoded = match validate_and_encode(items) {
                Ok(s) => s,
                Err(reply) => return reply,
            };
            if !save_serialized(&path_buf, &encoded) {
                return not_saved();
            }
            (
                200,
                Json::obj(vec![("results", Json::Arr(results))]).to_string(),
            )
        }
        ("DELETE", (Some("items"), Some(key), false)) if writable => {
            let key = http::url_decode(key);
            let (_, query_pairs) = http::split_path_query(path);
            let lock = http::query_one(&query_pairs, "writeLock");
            match items.iter().position(|(k, _)| *k == key) {
                Some(i)
                    if lock.is_some_and(|l| {
                        !l.is_empty()
                            && Some(l)
                                != items.get(i).and_then(|(_, v)| v.get("writeLock").as_str())
                    }) =>
                {
                    conflict(&key)
                }
                Some(i) => {
                    items.remove(i);
                    if !save(&path_buf, &items) {
                        return not_saved();
                    }
                    (204, String::new())
                }
                None => (
                    404,
                    error_body(404, NOT_FOUND, "Not Found", &format!("no item {key}")),
                ),
            }
        }
        ("DELETE", (Some("items"), None, false)) if writable => {
            items.clear();
            if !save(&path_buf, &items) {
                return not_saved();
            }
            (204, String::new())
        }
        _ => {
            crate::log::gap(
                "ugs",
                &format!("{method} cloud-save{route} (not carried, 404)"),
            );
            (
                404,
                error_body(
                    404,
                    NOT_FOUND,
                    "Not Found",
                    "not a peerparty Cloud Save route",
                ),
            )
        }
    };
    crate::log::throttled_key(("ugs cloud-save", &method, &access), 3, |n| {
        log!(
            "ugs cloud-save {method} {access} {route} n={n} -> {}",
            reply.0
        );
    });
    reply
}

/// Remote Config: the game's settings, from disk.
pub fn remote_config(method: &str, path: &str) -> Reply {
    remote_config_in(root().as_deref(), method, path)
}

fn remote_config_in(base: Option<&Path>, method: &str, path: &str) -> Reply {
    let route = path.split('?').next().unwrap_or_default();
    if !route.split('/').any(|seg| seg == "settings") {
        crate::log::gap(
            "ugs",
            &format!("{method} config.unity3d.com{route} (not carried, 404)"),
        );
        return (
            404,
            error_body(404, 0, "Not Found", "not a peerparty Remote Config route"),
        );
    }
    let file = base.map(|r| r.join("remote-config.json"));
    let settings = match file
        .as_ref()
        .and_then(|p| local_store::read_to_string_bounded(p, MAX_STORE_BYTES).ok())
        .and_then(|t| Json::parse(&t))
    {
        Some(j @ Json::Obj(_)) => j,
        _ => Json::Obj(vec![]),
    };
    let n = if let Json::Obj(v) = &settings {
        v.len()
    } else {
        0
    };
    crate::log_throttled!(2, |c| log!(
        "ugs remote config n={c}: {n} settings from disk"
    ));
    let metadata = Json::obj(vec![
        ("assignmentId", Json::str("peerparty")),
        ("environmentId", Json::str("peerparty")),
        ("configAssignmentHash", Json::str(format!("peerparty-{n}"))),
    ]);
    let body = Json::obj(vec![
        ("configs", Json::obj(vec![("settings", settings.clone())])),
        // Older runtimes read the settings at the top.
        ("settings", settings),
        ("metadata", metadata),
    ]);
    (200, body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_percent_before_part_of_a_character_is_kept() {
        let e = char::from_u32(0xe9).unwrap();
        assert_eq!(
            http::url_decode(&format!("a%41+%e{e}%{e}{e}%4")),
            format!("aA %e{e}%{e}{e}%4")
        );
        assert_eq!(
            query_param(&format!("/x?keys=%{e}&k=1"), "keys"),
            Some(format!("%{e}"))
        );
    }

    fn with_dir<T>(tag: &str, f: impl FnOnce(&Path) -> T) -> T {
        let dir =
            std::env::temp_dir().join(format!("peerparty-ugs-data-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = f(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    fn json(r: &Reply) -> Json {
        Json::parse(&r.1).unwrap_or(Json::Null)
    }

    #[test]
    fn cloud_save_keeps_items_with_write_locks() {
        with_dir("cloud", |dir| {
            let base = "/v1/data/projects/p1/players/abc";
            let r = cloud_save_in(
                Some(dir),
                "POST",
                &format!("{base}/items"),
                &Json::parse(r#"{"key":"level","value":{"n":3}}"#).unwrap(),
            );
            assert_eq!(r.0, 200);
            let lock = json(&r).get("writeLock").as_str().unwrap().to_string();
            let got = json(&cloud_save_in(
                Some(dir),
                "GET",
                &format!("{base}/items?keys=level"),
                &Json::Null,
            ));
            assert_eq!(
                got.get("results").as_arr()[0]
                    .get("value")
                    .get("n")
                    .as_f64(),
                Some(3.0)
            );
            // A stale lock is a conflict; the current one works.
            let stale = Json::parse(r#"{"key":"level","value":4,"writeLock":"old"}"#).unwrap();
            assert_eq!(
                cloud_save_in(Some(dir), "POST", &format!("{base}/items"), &stale).0,
                409
            );
            let good = Json::parse(&format!(r#"{{"data":[{{"key":"level","value":4,"writeLock":"{lock}"}},{{"key":"gold","value":"9"}}]}}"#)).unwrap();
            assert_eq!(
                cloud_save_in(Some(dir), "POST", &format!("{base}/item-batch"), &good).0,
                200
            );
            let keys = json(&cloud_save_in(
                Some(dir),
                "GET",
                &format!("{base}/keys"),
                &Json::Null,
            ));
            assert_eq!(keys.get("results").as_arr().len(), 2);
            // Repeated ?keys=a&keys=b query parameters (collectionFormat: multi) return all requested keys.
            let multi = json(&cloud_save_in(
                Some(dir),
                "GET",
                &format!("{base}/items?keys=level&keys=gold"),
                &Json::Null,
            ));
            assert_eq!(multi.get("results").as_arr().len(), 2);
            assert_eq!(
                cloud_save_in(
                    Some(dir),
                    "DELETE",
                    &format!("{base}/items/gold"),
                    &Json::Null
                )
                .0,
                204
            );
            assert_eq!(
                cloud_save_in(
                    Some(dir),
                    "DELETE",
                    &format!("{base}/items/gold"),
                    &Json::Null
                )
                .0,
                404
            );
            // Public data is kept apart; protected data can't be written by the game.
            assert_eq!(
                json(&cloud_save_in(
                    Some(dir),
                    "GET",
                    &format!("{base}/public/items"),
                    &Json::Null
                ))
                .get("results")
                .as_arr()
                .len(),
                0
            );
            assert_eq!(
                cloud_save_in(
                    Some(dir),
                    "POST",
                    &format!("{base}/protected/items"),
                    &stale
                )
                .0,
                404
            );
        });
    }

    #[test]
    fn remote_config_reads_its_file() {
        with_dir("remote", |dir| {
            let r = json(&remote_config_in(Some(dir), "POST", "/api/v1/settings"));
            assert!(matches!(r.get("configs").get("settings"), Json::Obj(v) if v.is_empty()));
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join("remote-config.json"),
                r#"{"difficulty":2,"motd":"hi"}"#,
            )
            .unwrap();
            let r = json(&remote_config_in(Some(dir), "POST", "/api/v1/settings"));
            assert_eq!(
                r.get("configs").get("settings").get("difficulty").as_f64(),
                Some(2.0)
            );
            assert_eq!(r.get("settings").get("motd").as_str(), Some("hi"));
            assert_eq!(
                remote_config_in(Some(dir), "GET", "/v1/projects/p/environments/e/settings").0,
                200
            );
            assert_eq!(remote_config_in(Some(dir), "GET", "/v1/my-settings").0, 404);
            assert_eq!(
                remote_config_in(Some(dir), "GET", "/v1/settings-backup").0,
                404
            );
            assert_eq!(remote_config_in(Some(dir), "GET", "/v1/other").0, 404);
        });
    }

    #[test]
    fn query_params_decode() {
        assert_eq!(
            query_param("/x?keys=a%2Cb&y=1", "keys").as_deref(),
            Some("a,b")
        );
        assert_eq!(query_param("/x?keys=a", "y"), None);
    }

    #[test]
    fn listing_filters_by_borrowed_keys() {
        let mut items = Vec::new();
        let _ = set(&mut items, "a", Json::str("1"), None);
        let _ = set(&mut items, "b", Json::str("2"), None);
        let (code, body) = listing(&items, &["b"], false);
        assert_eq!(code, 200);
        let results = json(&(code, body)).get("results").as_arr().to_vec();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get("key").as_str(), Some("b"));
        assert!(validate_and_encode(items).is_ok());
    }
}
