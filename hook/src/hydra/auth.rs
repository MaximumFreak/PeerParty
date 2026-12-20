//! WB Games Hydra authentication, sessions, accounts, profiles, local object
//! storage, SDK configuration, and strict commerce/store refusals (`LEGAL.md`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use peerparty_core::sync::traced::Mutex;

use crate::config::HookConfig;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::Json;
use crate::util::time::unix_now;

fn now_u64() -> u64 {
    u64::try_from(unix_now()).unwrap_or(0)
}

use super::config::{
    account_id_of, local_identity, peer_from_account_id, public_id_of, resolve_display_name,
    storage_dir, tail_chars,
};

const MAX_OBJECTS: usize = 256;
const MAX_OBJECT_BYTES: usize = 64 * 1024;
const MAX_PERSIST_BYTES: usize = 2 * 1024 * 1024;
const TOKEN_TTL_SECS: u64 = 86_400;

/// Refused HTTP path prefixes (`LEGAL.md` — store/commerce checks stay with the store).
const REFUSED_PREFIXES: &[&str] = &[
    "/commerce",
    "/store",
    "/purchases",
    "/entitlements",
    "/transactions",
    "/billing",
    "/orders",
    "/payments",
];

/// Refused SSC verbs (`LEGAL.md`).
const REFUSED_SSC_TOKENS: &[&str] = &[
    "purchase",
    "buy",
    "checkout",
    "commerce",
    "store",
    "entitlement",
    "billing",
    "receipt",
    "currency_grant",
    "redeem_code",
    "dlc",
];

/// Returns `true` when an HTTP path touches store, purchase, or entitlement endpoints.
pub fn is_refused_path(path: &str) -> bool {
    let raw_clean = path.split('?').next().unwrap_or(path).to_ascii_lowercase();
    let clean = format!("/{}", raw_clean.trim_start_matches('/'));
    if REFUSED_PREFIXES
        .iter()
        .any(|p| clean == *p || clean.starts_with(&format!("{p}/")))
    {
        return true;
    }
    if let Some(verb) = clean.strip_prefix("/ssc/invoke/") {
        return REFUSED_SSC_TOKENS.iter().any(|tok| verb.contains(tok));
    }
    false
}

/// Standard `503 Service Unavailable` body for refused commerce/store endpoints.
pub fn commerce_unavailable() -> (u16, Json) {
    (
        503,
        Json::obj(vec![
            (
                "msg",
                Json::str("Commerce and store endpoints are unavailable in local LAN mode."),
            ),
            ("code", Json::U64(503)),
        ]),
    )
}

#[derive(Default)]
struct StoreState {
    loaded: bool,
    session_token: Option<String>,
    /// `"<type>/<id>"` -> JSON string.
    objects: BTreeMap<String, String>,
    /// Local inventory map (`slug` -> JSON value string) persisted per player slot.
    inventory: BTreeMap<String, String>,
}

fn state() -> &'static Mutex<StoreState> {
    static STATE: OnceLock<Mutex<StoreState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("hydra.auth", StoreState::default()))
}

fn slot_file_path() -> PathBuf {
    let slot = HookConfig::global().split.player_slot.unwrap_or(0);
    storage_dir().join(format!("hydra_slot{slot}.json"))
}

fn atomic_write(path: &Path, bytes: &[u8]) {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(1);
    if bytes.len() > MAX_PERSIST_BYTES {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(format!(".{}.{seq}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn ensure_loaded(st: &mut StoreState) {
    if st.loaded {
        return;
    }
    st.loaded = true;
    let path = slot_file_path();
    let Ok(meta) = std::fs::metadata(&path) else {
        return;
    };
    if meta.len() > MAX_PERSIST_BYTES as u64 {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };
    for (k, v) in root.get("objects").as_obj() {
        if st.objects.len() >= MAX_OBJECTS {
            break;
        }
        st.objects.insert(k.clone(), v.to_string());
    }
    for (k, v) in root.get("inventory").as_obj() {
        if st.inventory.len() >= MAX_OBJECTS {
            break;
        }
        st.inventory.insert(k.clone(), v.to_string());
    }
}

fn persist_locked(st: &StoreState) {
    let obj_pairs: Vec<(String, Json)> = st
        .objects
        .iter()
        .filter_map(|(k, v)| Json::parse(v).map(|j| (k.clone(), j)))
        .collect();
    let inv_pairs: Vec<(String, Json)> = st
        .inventory
        .iter()
        .filter_map(|(k, v)| Json::parse(v).map(|j| (k.clone(), j)))
        .collect();
    let doc = Json::obj(vec![
        ("objects", Json::Obj(obj_pairs)),
        ("inventory", Json::Obj(inv_pairs)),
    ]);
    let bytes = doc.to_string().into_bytes();
    atomic_write(&slot_file_path(), &bytes);
}

fn current_token() -> String {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
    if let Some(tok) = &st.session_token {
        return tok.clone();
    }
    let tok = format!(
        "pp-hydra-{}",
        random_text(24, b"abcdefghijklmnopqrstuvwxyz0123456789")
    );
    st.session_token = Some(tok.clone());
    tok
}

/// Builds a Hydra Realtime WebSocket URL pointing back at the request's host.
pub fn realtime_url_for(host: &str) -> String {
    let clean = host.trim();
    if clean.is_empty() {
        "wss://wb-hydra.wbgames.com/realtime".to_string()
    } else {
        format!("wss://{clean}/realtime")
    }
}

/// Builds a Hydra account JSON object for `account_id`.
pub fn account_json(account_id: &str) -> Json {
    let (_, my_id, my_pub, my_name) = local_identity();
    let (pub_id, username) = if account_id == my_id {
        (my_pub, my_name)
    } else if let Some(peer) = peer_from_account_id(account_id) {
        (public_id_of(peer), resolve_display_name(account_id))
    } else {
        (
            format!("pp-{}", tail_chars(account_id, 8)),
            resolve_display_name(account_id),
        )
    };
    let now = now_u64();
    Json::obj(vec![
        ("id", Json::str(account_id)),
        ("public_id", Json::str(&pub_id)),
        (
            "updated_at",
            Json::obj(vec![("_hydra_unix_date", Json::U64(now))]),
        ),
        (
            "created_at",
            Json::obj(vec![("_hydra_unix_date", Json::U64(now))]),
        ),
        ("deleted", Json::Bool(false)),
        ("orphaned", Json::Bool(false)),
        ("orphaned_reason", Json::Null),
        ("presence", Json::str("online")),
        ("presence_state", Json::U64(1)),
        (
            "identity",
            Json::obj(vec![
                ("username", Json::str(&username)),
                ("avatar", Json::Null),
                ("default_username", Json::Bool(true)),
                ("is_cross_platform", Json::Bool(true)),
                (
                    "alternate",
                    Json::obj(vec![(
                        "wb_network",
                        Json::Arr(vec![Json::obj(vec![
                            ("id", Json::str(account_id)),
                            ("username", Json::str(&username)),
                            ("avatar", Json::Null),
                            ("email", Json::Null),
                        ])]),
                    )]),
                ),
            ]),
        ),
        (
            "wb_account",
            Json::obj(vec![
                ("completed", Json::Bool(true)),
                ("age_category", Json::str("adult")),
                ("email_verified", Json::Bool(true)),
            ]),
        ),
        (
            "privacy_levels",
            Json::obj(vec![
                (
                    "presence",
                    Json::obj(vec![
                        ("relationship", Json::str("everyone")),
                        ("default", Json::str("everyone")),
                    ]),
                ),
                (
                    "clan",
                    Json::obj(vec![
                        ("relationship", Json::str("everyone")),
                        ("default", Json::str("everyone")),
                    ]),
                ),
                (
                    "match",
                    Json::obj(vec![
                        ("relationship", Json::str("everyone")),
                        ("default", Json::str("everyone")),
                    ]),
                ),
            ]),
        ),
    ])
}

/// Builds a Hydra profile JSON object for `account_id`.
pub fn profile_json(account_id: &str) -> Json {
    let now = now_u64();
    Json::obj(vec![
        ("id", Json::str(account_id)),
        ("account_id", Json::str(account_id)),
        (
            "updated_at",
            Json::obj(vec![("_hydra_unix_date", Json::U64(now))]),
        ),
        (
            "created_at",
            Json::obj(vec![("_hydra_unix_date", Json::U64(now))]),
        ),
        (
            "last_login",
            Json::obj(vec![("_hydra_unix_date", Json::U64(now))]),
        ),
        ("points", Json::U64(0)),
        ("data", Json::obj(vec![])),
        ("server_data", Json::obj(vec![])),
        ("inventory", Json::obj(vec![])),
        ("matches", Json::obj(vec![])),
        ("cross_match_results", Json::obj(vec![])),
        ("notifications", Json::Arr(vec![])),
        ("aggregates", Json::obj(vec![])),
        ("calculations", Json::obj(vec![])),
        ("files", Json::Arr(vec![])),
        ("user_segments", Json::Arr(vec![])),
        ("random_distribution", Json::Num(0.5)),
    ])
}

/// Handles `POST /access` and `DELETE /access`.
pub fn handle_access(method: &str, host: &str) -> (u16, Json) {
    if method == "DELETE" {
        return (200, Json::obj(vec![]));
    }
    let (_, my_id, _, _) = local_identity();
    let token = current_token();
    let rt_url = realtime_url_for(host);
    (
        200,
        Json::obj(vec![
            ("token", Json::str(&token)),
            ("in_queue", Json::Bool(false)),
            ("account", account_json(&my_id)),
            ("profile", profile_json(&my_id)),
            (
                "configuration",
                Json::obj(vec![
                    ("realtime", Json::str(&rt_url)),
                    ("gcm", Json::Null),
                    ("apns", Json::Null),
                ]),
            ),
            (
                "notifications",
                Json::obj(vec![("realtime", Json::str(&rt_url))]),
            ),
            ("maintenance", Json::Null),
            ("server_time", Json::U64(now_u64())),
        ]),
    )
}

/// Handles `POST /sessions/auth/token`, `/sessions/auth/password`, `/sessions/device`.
pub fn handle_session_auth(host: &str) -> (u16, Json) {
    let (_, my_id, _, _) = local_identity();
    let token = current_token();
    let rt_url = realtime_url_for(host);
    (
        200,
        Json::obj(vec![
            ("access_token", Json::str(&token)),
            ("token", Json::str(&token)),
            ("token_type", Json::str("bearer")),
            ("expires_in", Json::U64(TOKEN_TTL_SECS)),
            ("account", account_json(&my_id)),
            (
                "sdk",
                Json::obj(vec![
                    ("realtime", Json::str(&rt_url)),
                    ("server_time", Json::U64(now_u64())),
                ]),
            ),
        ]),
    )
}

/// Handles `/accounts/me`, `/accounts/{id}`, `/accounts/bulk`, `/accounts/wb_network/bulk`.
pub fn handle_accounts(path: &str, body: &Json) -> (u16, Json) {
    let clean = path.split('?').next().unwrap_or(path);
    let (_, my_id, _, _) = local_identity();
    if clean == "/accounts/me" {
        return (200, account_json(&my_id));
    }
    if clean == "/accounts/bulk" || clean == "/accounts/wb_network/bulk" {
        let mut ids: Vec<String> = body
            .get("ids")
            .as_arr()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .take(64)
            .collect();
        if ids.is_empty() {
            ids.push(my_id);
            if let Some(lan) = crate::net::lan() {
                for (peer_id, _) in lan.peers().into_iter().take(32) {
                    ids.push(account_id_of(peer_id));
                }
            }
        }
        let accounts: Vec<Json> = ids.iter().map(|id| account_json(id)).collect();
        return (200, Json::Arr(accounts));
    }
    if let Some(rest) = clean.strip_prefix("/accounts/") {
        let id = rest.split('/').next().unwrap_or(&my_id);
        let target = if id == "me" || id.is_empty() {
            &my_id
        } else {
            id
        };
        return (200, account_json(target));
    }
    (200, account_json(&my_id))
}

/// Handles `/profiles/{id}`, `/profiles/bulk`, `/profiles/{id}/inventory` (`GET`/`PUT`).
pub fn handle_profiles(method: &str, path: &str, body: &Json) -> (u16, Json) {
    let clean = path.split('?').next().unwrap_or(path);
    let (_, my_id, _, _) = local_identity();
    if clean == "/profiles/bulk" {
        let mut ids: Vec<String> = body
            .get("ids")
            .as_arr()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .take(64)
            .collect();
        if ids.is_empty() {
            ids.push(my_id);
        }
        return (
            200,
            Json::Arr(ids.iter().map(|id| profile_json(id)).collect()),
        );
    }
    if let Some(rest) = clean.strip_prefix("/profiles/") {
        let mut parts = rest.split('/');
        let id = parts.next().unwrap_or(&my_id);
        let sub = parts.next().unwrap_or("");
        if sub == "inventory" {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
            ensure_loaded(&mut st);
            if method == "PUT" || method == "POST" {
                for (k, v) in body.as_obj() {
                    if st.inventory.len() >= MAX_OBJECTS && !st.inventory.contains_key(k) {
                        break;
                    }
                    let serialized = v.to_string();
                    if serialized.len() <= MAX_OBJECT_BYTES {
                        st.inventory.insert(k.clone(), serialized);
                    }
                }
                persist_locked(&st);
            }
            let pairs: Vec<(String, Json)> = st
                .inventory
                .iter()
                .filter_map(|(k, v)| Json::parse(v).map(|j| (k.clone(), j)))
                .collect();
            return (200, Json::Obj(pairs));
        }
        let target = if id == "me" || id.is_empty() {
            &my_id
        } else {
            id
        };
        return (200, profile_json(target));
    }
    (200, profile_json(&my_id))
}

/// Handles `/objects/{type}/unique/{id}` and `/objects/{type}/unique/{id}/upsert`.
pub fn handle_objects(method: &str, path: &str, body: &Json) -> (u16, Json) {
    let clean = path.split('?').next().unwrap_or(path);
    let without_prefix = clean.strip_prefix("/objects/").unwrap_or(clean);
    let key = without_prefix
        .strip_suffix("/upsert")
        .unwrap_or(without_prefix)
        .to_string();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
    ensure_loaded(&mut st);
    if method == "DELETE" {
        if st.objects.remove(&key).is_some() {
            persist_locked(&st);
        }
        return (
            200,
            Json::obj(vec![("id", Json::str(&key)), ("deleted", Json::Bool(true))]),
        );
    }
    if method == "PUT" || method == "POST" || clean.ends_with("/upsert") {
        let serialized = body.to_string();
        if serialized.len() <= MAX_OBJECT_BYTES
            && (st.objects.len() < MAX_OBJECTS || st.objects.contains_key(&key))
        {
            st.objects.insert(key.clone(), serialized);
            persist_locked(&st);
        }
        return (
            200,
            Json::obj(vec![
                ("id", Json::str(&key)),
                ("data", body.clone()),
                (
                    "updated_at",
                    Json::obj(vec![("_hydra_unix_date", Json::U64(now_u64()))]),
                ),
            ]),
        );
    }
    if let Some(existing) = st.objects.get(&key).and_then(|s| Json::parse(s)) {
        return (
            200,
            Json::obj(vec![("id", Json::str(&key)), ("data", existing)]),
        );
    }
    (
        200,
        Json::obj(vec![("id", Json::str(&key)), ("data", Json::obj(vec![]))]),
    )
}

/// Handles `GET /configuration/sdk`, `GET /file_storage`, and `GET /file_storage/{slug}`.
pub fn handle_config_or_files(path: &str, host: &str) -> (u16, Json) {
    let clean = path.split('?').next().unwrap_or(path);
    if clean == "/file_storage" || clean == "/file_storage/" {
        return (
            200,
            Json::obj(vec![("files", Json::Arr(vec![])), ("total", Json::U64(0))]),
        );
    }
    if clean.starts_with("/file_storage/") {
        return (
            404,
            Json::obj(vec![
                ("msg", Json::str("File not found.")),
                ("code", Json::U64(404)),
            ]),
        );
    }
    let rt_url = realtime_url_for(host);
    (
        200,
        Json::obj(vec![
            ("realtime", Json::str(&rt_url)),
            ("server_time", Json::U64(now_u64())),
            ("environment", Json::str("lan")),
        ]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_commerce_and_store_paths() {
        assert!(is_refused_path("/commerce/products"));
        assert!(is_refused_path("//commerce/products"));
        assert!(is_refused_path("///store/v1/catalog"));
        assert!(is_refused_path("/store/v1/catalog"));
        assert!(is_refused_path("/entitlements/me"));
        assert!(is_refused_path("/ssc/invoke/purchase_item"));
        assert!(is_refused_path("//ssc/invoke/buy_bundle"));
        assert!(!is_refused_path("/access"));
        assert!(!is_refused_path("/ssc/invoke/create_custom_game_lobby"));
    }

    #[test]
    fn account_json_and_objects_handle_edge_cases_safely() {
        let acct = account_json("ññññññññññ");
        assert!(
            acct.get_str("public_id")
                .is_some_and(|p| p.starts_with("pp-"))
        );

        let (code, obj) = handle_objects(
            "PUT",
            "/objects/sample/upsert/upsert",
            &Json::obj(vec![("v", Json::U64(1))]),
        );
        assert_eq!(code, 200);
        assert_eq!(obj.get_str("id"), Some("sample/upsert"));
        let _ = handle_objects(
            "DELETE",
            "/objects/sample/upsert/upsert",
            &Json::obj(vec![]),
        );
    }

    #[test]
    fn access_returns_token_account_and_realtime_url() {
        let (code, body) = handle_access("POST", "wb-hydra.wbgames.com");
        assert_eq!(code, 200);
        assert!(body.get_str("token").is_some());
        assert_eq!(body.get_bool("in_queue"), Some(false));
        assert_eq!(
            body.get("configuration").get_str("realtime"),
            Some("wss://wb-hydra.wbgames.com/realtime")
        );
    }

    #[test]
    fn file_storage_lists_empty_and_returns_404_for_missing_slug() {
        let (list_code, list_body) =
            handle_config_or_files("/file_storage", "wb-hydra.wbgames.com");
        assert_eq!(list_code, 200);
        assert_eq!(list_body.get_u64("total"), Some(0));
        assert!(list_body.get("files").as_arr().is_empty());

        let (slash_code, _) = handle_config_or_files("/file_storage/", "wb-hydra.wbgames.com");
        assert_eq!(slash_code, 200);

        let (miss_code, miss_body) =
            handle_config_or_files("/file_storage/sample-doc?v=1", "wb-hydra.wbgames.com");
        assert_eq!(miss_code, 404);
        assert_eq!(miss_body.get_u64("code"), Some(404));
    }
}
