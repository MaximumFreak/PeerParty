//! WB Games Hydra authentication, sessions, accounts, profiles, local object
//! storage, SDK configuration, and strict commerce/store refusals (`LEGAL.md`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::config::HookConfig;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::{Json, push_json_str};
pub(super) use crate::util::time::unix_u64 as now_u64;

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
    let (clean, has_nul) = crate::util::http::normalize_refusal_path(path);
    if has_nul {
        return true;
    }
    let trimmed = clean.trim_start_matches('/').as_bytes();
    if REFUSED_PREFIXES.iter().any(|p| {
        let prefix = &p.as_bytes()[1..];
        trimmed.len() >= prefix.len()
            && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix)
            && matches!(trimmed.get(prefix.len()), None | Some(b'/'))
    }) {
        return true;
    }
    let ssc_prefix = b"ssc/invoke/";
    if trimmed.len() >= ssc_prefix.len()
        && trimmed[..ssc_prefix.len()].eq_ignore_ascii_case(ssc_prefix)
    {
        let verb = &trimmed[ssc_prefix.len()..];
        return REFUSED_SSC_TOKENS.iter().any(|tok| {
            let needle = tok.as_bytes();
            verb.windows(needle.len())
                .any(|w| w.eq_ignore_ascii_case(needle))
        });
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
    rev: u64,
    session_token: Option<String>,
    /// `"<type>/<id>"` -> validated JSON value string.
    objects: BTreeMap<String, ValidatedJson>,
    /// Local inventory map (`slug` -> validated JSON value string) persisted per player slot.
    inventory: BTreeMap<String, ValidatedJson>,
}

fn state() -> &'static Mutex<StoreState> {
    static STATE: OnceLock<Mutex<StoreState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("hydra.auth", StoreState::default()))
}

fn persist_lock() -> &'static Mutex<u64> {
    static LOCK: OnceLock<Mutex<u64>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new("hydra.auth.persist", 0))
}

fn slot_file_path() -> PathBuf {
    let slot = HookConfig::global().split.player_slot.unwrap_or(0);
    storage_dir().join(format!("hydra_slot{slot}.json"))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.len() > MAX_PERSIST_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "persist payload exceeds max size ({} > {MAX_PERSIST_BYTES})",
                bytes.len()
            ),
        ));
    }
    crate::util::local_store::write_atomic(path, bytes)
}

fn ensure_loaded(st: &mut StoreState) {
    if st.loaded {
        return;
    }
    st.loaded = true;
    let path = slot_file_path();
    let Ok(text) =
        crate::util::local_store::read_to_string_bounded(&path, MAX_PERSIST_BYTES as u64)
    else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };
    for (k, v) in root.get("objects").as_obj() {
        if st.objects.len() >= MAX_OBJECTS {
            break;
        }
        st.objects.insert(k.clone(), ValidatedJson::from_json(v));
    }
    for (k, v) in root.get("inventory").as_obj() {
        if st.inventory.len() >= MAX_OBJECTS {
            break;
        }
        st.inventory.insert(k.clone(), ValidatedJson::from_json(v));
    }
}

/// Guaranteed-valid JSON value string constructed only from `Json::to_string()`.
/// Keeps `persist_locked` zero-parse while making malformed persisted JSON
/// impossible by construction.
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
    fn try_parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        Json::parse(trimmed).map(|_| Self(trimmed.to_string()))
    }
}

fn serialize_map_into(out: &mut String, map: &BTreeMap<String, ValidatedJson>) {
    out.push('{');
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_str(out, k);
        out.push(':');
        out.push_str(v.as_str());
    }
    out.push('}');
}

fn serialize_store(st: &StoreState) -> String {
    let mut cap = 32usize;
    for (k, v) in st.objects.iter().chain(st.inventory.iter()) {
        cap = cap.saturating_add(k.len() + v.len() + 4);
    }
    let mut out = String::with_capacity(cap);
    out.push_str("{\"objects\":");
    serialize_map_into(&mut out, &st.objects);
    out.push_str(",\"inventory\":");
    serialize_map_into(&mut out, &st.inventory);
    out.push('}');
    out
}

fn write_store_snapshot(rev: u64, bytes: &[u8]) -> std::io::Result<()> {
    let mut last_rev = lock_ordered(persist_lock(), LockLevel::SdkState, "hydra.auth.persist");
    if rev <= *last_rev {
        return Ok(());
    }
    if let Err(e) = atomic_write(&slot_file_path(), bytes) {
        peerparty_hook_rt::log!("hydra auth: persist failed: {e}");
        return Err(e);
    }
    *last_rev = rev;
    Ok(())
}

fn persist_err_response(e: &std::io::Error) -> (u16, Json) {
    let status = if e.kind() == std::io::ErrorKind::InvalidData {
        413
    } else {
        500
    };
    (status, Json::obj(vec![("error", Json::str(e.to_string()))]))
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
            let (write_plan, pairs) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
                ensure_loaded(&mut st);
                let mut undo: Vec<(String, Option<ValidatedJson>)> = Vec::new();
                let mut rev = st.rev;
                if method == "PUT" || method == "POST" {
                    let mut staged: Vec<(String, ValidatedJson)> = Vec::new();
                    let mut new_keys: std::collections::HashSet<&str> =
                        std::collections::HashSet::new();
                    for (k, v) in body.as_obj() {
                        if !st.inventory.contains_key(k) && !new_keys.contains(k.as_str()) {
                            if st.inventory.len() + new_keys.len() >= MAX_OBJECTS {
                                return (
                                    507,
                                    Json::obj(vec![
                                        ("msg", Json::str("Inventory object limit exceeded.")),
                                        ("code", Json::U64(507)),
                                    ]),
                                );
                            }
                            new_keys.insert(k.as_str());
                        }
                        let serialized = ValidatedJson::from_json(v);
                        if serialized.len() > MAX_OBJECT_BYTES {
                            return (
                                413,
                                Json::obj(vec![
                                    ("msg", Json::str("Inventory object exceeds size limit.")),
                                    ("code", Json::U64(413)),
                                ]),
                            );
                        }
                        staged.push((k.clone(), serialized));
                    }
                    for (k, serialized) in staged {
                        let prev = st.inventory.insert(k.clone(), serialized);
                        undo.push((k, prev));
                    }
                    if !undo.is_empty() {
                        st.rev = st.rev.saturating_add(1);
                        rev = st.rev;
                    }
                }
                let write_plan =
                    (!undo.is_empty()).then(|| (rev, undo, serialize_store(&st).into_bytes()));
                let pairs: Vec<(String, Json)> = st
                    .inventory
                    .iter()
                    .filter_map(|(k, v)| Json::parse(v.as_str()).map(|j| (k.clone(), j)))
                    .collect();
                (write_plan, pairs)
            };
            if let Some((rev, undo, bytes)) = write_plan
                && let Err(e) = write_store_snapshot(rev, &bytes)
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
                if st.rev == rev {
                    for (k, prev) in undo.into_iter().rev() {
                        match prev {
                            Some(old) => {
                                st.inventory.insert(k, old);
                            }
                            None => {
                                st.inventory.remove(&k);
                            }
                        }
                    }
                }
                return persist_err_response(&e);
            }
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
    if method == "DELETE" {
        let write_plan = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
            ensure_loaded(&mut st);
            st.objects.remove(&key).map(|prev| {
                st.rev = st.rev.saturating_add(1);
                (st.rev, prev, serialize_store(&st).into_bytes())
            })
        };
        if let Some((rev, prev, bytes)) = write_plan
            && let Err(e) = write_store_snapshot(rev, &bytes)
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
            if st.rev == rev {
                st.objects.insert(key, prev);
            }
            return persist_err_response(&e);
        }
        return (
            200,
            Json::obj(vec![("id", Json::str(&key)), ("deleted", Json::Bool(true))]),
        );
    }
    if clean.ends_with("/upsert") && method != "PUT" && method != "POST" {
        return (
            405,
            Json::obj(vec![
                ("msg", Json::str("Method not allowed.")),
                ("code", Json::U64(405)),
            ]),
        );
    }
    if method == "PUT" || method == "POST" {
        let serialized = ValidatedJson::from_json(body);
        if serialized.len() > MAX_OBJECT_BYTES {
            return (
                413,
                Json::obj(vec![
                    ("msg", Json::str("Object payload exceeds maximum size.")),
                    ("code", Json::U64(413)),
                ]),
            );
        }
        let (rev, prev, to_write) = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
            ensure_loaded(&mut st);
            if st.objects.len() >= MAX_OBJECTS && !st.objects.contains_key(&key) {
                return (
                    507,
                    Json::obj(vec![
                        ("msg", Json::str("Object store capacity exceeded.")),
                        ("code", Json::U64(507)),
                    ]),
                );
            }
            let prev = st.objects.insert(key.clone(), serialized);
            st.rev = st.rev.saturating_add(1);
            (st.rev, prev, serialize_store(&st).into_bytes())
        };
        if let Err(e) = write_store_snapshot(rev, &to_write) {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
            if st.rev == rev {
                match prev {
                    Some(old) => {
                        st.objects.insert(key, old);
                    }
                    None => {
                        st.objects.remove(&key);
                    }
                }
            }
            return persist_err_response(&e);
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
    let existing = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.auth");
        ensure_loaded(&mut st);
        st.objects.get(&key).and_then(|s| Json::parse(s.as_str()))
    };
    if let Some(existing) = existing {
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

    fn serialize_store_ast_baseline(st: &StoreState) -> String {
        let obj_pairs: Vec<(String, Json)> = st
            .objects
            .iter()
            .filter_map(|(k, v)| Json::parse(v.as_str()).map(|j| (k.clone(), j)))
            .collect();
        let inv_pairs: Vec<(String, Json)> = st
            .inventory
            .iter()
            .filter_map(|(k, v)| Json::parse(v.as_str()).map(|j| (k.clone(), j)))
            .collect();
        Json::obj(vec![
            ("objects", Json::Obj(obj_pairs)),
            ("inventory", Json::Obj(inv_pairs)),
        ])
        .to_string()
    }

    fn make_payload_2kb(idx: usize) -> ValidatedJson {
        let pad = "a".repeat(2000);
        ValidatedJson(format!(r#"{{"i":{idx},"ok":true,"pad":"{pad}"}}"#))
    }

    #[test]
    fn serialize_store_matches_ast_on_large_account_and_reloads() {
        let mut st = StoreState::default();
        for i in 0..512 {
            let payload = make_payload_2kb(i);
            st.objects
                .insert(format!("profile/obj_{i:04}"), payload.clone());
            st.inventory.insert(format!("item_{i:04}"), payload);
        }
        let fast = serialize_store(&st);
        let ast = serialize_store_ast_baseline(&st);
        assert_eq!(fast, ast);
        let parsed = Json::parse(&fast);
        assert!(parsed.is_some());
        if let Some(root) = parsed {
            assert_eq!(root.get("objects").as_obj().len(), 512);
            assert_eq!(root.get("inventory").as_obj().len(), 512);
        }
    }

    #[test]
    fn serialize_store_escapes_special_keys_and_rejects_invalid_values() {
        let mut st = StoreState::default();
        let special_key: String = [
            "quote\"here",
            "back\\slash",
            "nl\ncr\rtab\t",
            "unicode_ñ_日本語_🎮",
        ]
        .join("_");
        let mut ctrl_key = String::from("ctrl_");
        for b in 0u8..0x20 {
            ctrl_key.push(b as char);
        }

        // Valid values covering primitives, objects, arrays, numbers.
        let valid_cases = [
            ("k_null", "null"),
            ("k_true", "true"),
            ("k_false", "false"),
            ("k_int", "-42"),
            ("k_zero", "0"),
            ("k_float", "3.25"),
            ("k_str", r#""hello""#),
            ("k_arr", "[1,2,3]"),
            ("k_obj", r#"{"a":1}"#),
            ("k_ws", "  {\"b\":2}  "),
            (special_key.as_str(), r#"{"special":true}"#),
            (ctrl_key.as_str(), r#"{"ctrl":true}"#),
        ];
        for (k, v) in valid_cases {
            if let Some(valid) = ValidatedJson::try_parse(v) {
                st.objects.insert(k.to_string(), valid);
            } else {
                panic!("expected valid JSON for {k}: {v}");
            }
        }

        // Malformed values must be rejected by ValidatedJson::try_parse.
        let invalid_cases = [
            ("bad_empty", ""),
            ("bad_ws", "   \n\t "),
            ("bad_not_json", "not-json"),
            ("bad_trueish", "trueish"),
            ("bad_bool_prefix", "falsex"),
            ("bad_nul", "nul"),
            ("bad_inf", "inf"),
            ("bad_nan", "NaN"),
            ("bad_open_obj", "{"),
            ("bad_open_arr", "["),
            ("bad_open_str", "\""),
            ("bad_brace_body", "{bad}"),
            ("bad_multi_obj", "{},{}"),
            ("bad_multi_arr", "[1],[2]"),
            ("bad_multi_str", "\"a\",\"b\""),
        ];
        for (k, v) in invalid_cases {
            assert!(
                ValidatedJson::try_parse(v).is_none(),
                "expected invalid JSON for {k}: {v}"
            );
        }

        let fast = serialize_store(&st);
        let ast = serialize_store_ast_baseline(&st);
        // `hook_rt::util::json::push_json_str` uses RFC 8259 `\b`/`\f` escapes while `Json::to_string` emits `\u0008`/`\u000c`.
        assert_eq!(
            fast,
            ast.replace(r"\u0008", r"\b").replace(r"\u000c", r"\f")
        );
        let parsed = Json::parse(&fast);
        assert!(parsed.is_some());
        if let Some(root) = parsed {
            assert_eq!(root.get("objects").as_obj().len(), valid_cases.len());
            assert!(root.get("inventory").as_obj().is_empty());
        }
    }

    #[test]
    fn is_refused_path_handles_case_slashes_queries_ssc_and_utf8() {
        let refused = [
            "/commerce",
            "/Commerce",
            "/StOrE/items",
            "/PAYMENTS/charge",
            "///Store/catalog",
            "///commerce",
            "/store?tab=featured",
            "/store/?foo=bar",
            "/purchases/123",
            "/entitlements",
            "/transactions/abc",
            "/billing/invoice",
            "/orders/99",
            "/SSC/Invoke/BuyItem?sku=abc",
            "///SSC/INVOKE/redeem_code",
            "/ssc/invoke/player_dlc_check",
            "/ssc/invoke/currency_grant?amount=10",
            "/ssc/invoke/café_buy",
        ];
        for path in refused {
            assert!(is_refused_path(path), "expected refused: {path}");
        }

        let allowed = [
            "",
            "/",
            "///",
            "?a=b",
            "/stores/list",
            "/ordered",
            "/billing_info",
            "/safe?redirect=/store",
            "/ssc/invoke/",
            "/ssc/invoke/matchmake_join",
            "/ssc/invoke/get_profile?id=1",
            "/café/store",
            "/日本語",
            "/accounts/me",
        ];
        for path in allowed {
            assert!(!is_refused_path(path), "expected allowed: {path}");
        }
    }
}
