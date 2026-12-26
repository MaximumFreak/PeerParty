//! Bethesda.net authentication, account, game-account, legal document, and strict
//! commerce/entitlement refusal handlers (`LEGAL.md`).

use std::sync::OnceLock;

use peerparty_base::sync::traced::Mutex;

use crate::https::Request;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::Json;
use crate::util::time::{now_iso, unix_now};

use super::sdk_config::{
    display_handle_of, local_identity, read_access_token, read_client_api_key,
};

const TOKEN_TTL_SECS: u64 = 86_400;

/// HTTP path prefixes refused unconditionally so ownership and commerce remain with
/// the store (`LEGAL.md`).
const REFUSED_PREFIXES: &[&str] = &[
    "/entitlements",
    "/fulfillment",
    "/ugc-content/refresh-entitlement",
    "/vccs",
    "/wallet/user_wallets",
];

/// Normalizes a request path for refusal checks and routing: strips query/fragment,
/// iteratively percent-decodes (up to 3 passes), converts backslashes to `/`, resolves
/// `.` and `..` dot-segments, collapses repeated slashes, and lowercases ASCII.
pub(crate) fn normalize_path(path: &str) -> String {
    let mut s = path.split(['?', '#']).next().unwrap_or(path).to_string();
    for _ in 0..3 {
        let decoded = crate::util::http::percent_decode(&s);
        if decoded == s {
            break;
        }
        s = decoded;
    }
    let stripped = s.split(['?', '#']).next().unwrap_or(&s);
    let mut segments: Vec<&str> = Vec::new();
    for part in stripped.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            seg => segments.push(seg),
        }
    }
    if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/")).to_ascii_lowercase()
    }
}

/// Strips a leading `/beam` path segment (`"/beam"` -> `"/"`, `"/beam/..."` -> `"/..."`)
/// while leaving paths like `"/beamable"` intact.
pub(crate) fn strip_beam_prefix(clean: &str) -> &str {
    if clean == "/beam" {
        "/"
    } else if let Some(rest) = clean.strip_prefix("/beam")
        && rest.starts_with('/')
    {
        rest
    } else {
        clean
    }
}

/// Returns `true` when an already-normalized, prefix-stripped path touches refused routes.
pub(crate) fn is_refused_clean_path(clean: &str) -> bool {
    REFUSED_PREFIXES.iter().any(|p| {
        clean
            .strip_prefix(p)
            .is_some_and(|r| r.is_empty() || r.starts_with('/'))
    })
}

/// Returns `true` when a path touches entitlements, fulfillment, wallet, or DLC checks.
pub fn is_refused_path(path: &str) -> bool {
    let normalized = normalize_path(path);
    is_refused_clean_path(strip_beam_prefix(&normalized))
}

/// Standard `503 Service Unavailable` response for refused commerce/entitlement routes.
pub fn commerce_unavailable() -> (u16, Json) {
    (
        503,
        Json::obj(vec![
            (
                "platform",
                Json::obj(vec![
                    ("code", Json::U64(503)),
                    (
                        "message",
                        Json::str(
                            "Commerce, entitlement, and wallet endpoints are unavailable in local LAN mode.",
                        ),
                    ),
                ]),
            ),
            ("code", Json::U64(503)),
            (
                "message",
                Json::str(
                    "Commerce, entitlement, and wallet endpoints are unavailable in local LAN mode.",
                ),
            ),
        ]),
    )
}

#[derive(Default)]
struct AuthState {
    access_token: Option<String>,
    refresh_token: Option<String>,
}

fn state() -> &'static Mutex<AuthState> {
    static STATE: OnceLock<Mutex<AuthState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("bethesda.auth", AuthState::default()))
}

fn now_u64() -> u64 {
    u64::try_from(unix_now()).unwrap_or(0)
}

fn ensure_tokens(incoming_token: Option<&str>) -> (String, String) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "bethesda.auth");
    if let Some(tok) = incoming_token
        && !tok.is_empty()
        && st.access_token.is_none()
    {
        st.access_token = Some(tok.to_string());
    }
    let access = st
        .access_token
        .get_or_insert_with(|| format!("bnet-local-{}", random_text(24, b"0123456789abcdef")))
        .clone();
    let refresh = st
        .refresh_token
        .get_or_insert_with(|| format!("bnet-ref-{}", random_text(24, b"0123456789abcdef")))
        .clone();
    (access, refresh)
}

fn account_summary_json() -> Json {
    let (peer, account_id, user_guid, display_name) = local_identity();
    let handle = display_handle_of(peer);
    Json::obj(vec![
        ("id", Json::str(&account_id)),
        ("buid", Json::str(&user_guid)),
        ("account_id", Json::str(&account_id)),
        ("username", Json::str(&display_name)),
        ("display_name", Json::str(&display_name)),
        ("screen_name", Json::str(&display_name)),
        ("master_id", Json::str(&account_id)),
        ("handle", Json::str(&handle)),
        ("verified", Json::Bool(true)),
        ("language", Json::str("en")),
        ("country", Json::str("US")),
        ("created_at", Json::str(now_iso())),
    ])
}

fn login_response(req: &Request) -> (u16, Json) {
    let has_token = read_access_token(req).is_some();
    let has_api_key = read_client_api_key(req).is_some();
    let (access_token, refresh_token) = ensure_tokens(read_access_token(req));
    let (peer, account_id, user_guid, display_name) = local_identity();
    let handle = display_handle_of(peer);
    let expires_at = now_u64().saturating_add(TOKEN_TTL_SECS);
    let resp = Json::obj(vec![
        ("token", Json::str(&access_token)),
        ("access_token", Json::str(&access_token)),
        ("refresh_token", Json::str(&refresh_token)),
        ("token_type", Json::str("Bearer")),
        ("expires_in", Json::U64(TOKEN_TTL_SECS)),
        ("expires_at", Json::U64(expires_at)),
        ("user_id", Json::str(&account_id)),
        ("buid", Json::str(&user_guid)),
        ("account_id", Json::str(&account_id)),
        ("username", Json::str(&display_name)),
        ("display_name", Json::str(&display_name)),
        ("handle", Json::str(&handle)),
        ("anonymous", Json::Bool(false)),
        ("has_client_key", Json::Bool(has_api_key)),
        ("has_access_token", Json::Bool(has_token)),
        ("account", account_summary_json()),
    ]);
    (200, resp)
}

/// Handles `/login/*` and `/cdp-user/auth`.
pub fn handle_login(clean_path: &str, req: &Request) -> Option<(u16, Json)> {
    match clean_path {
        "/login/anonymous" | "/login/token-login" | "/cdp-user/auth" => Some(login_response(req)),
        _ => None,
    }
}

/// Handles `/accounts/*` routes.
pub fn handle_accounts(clean_path: &str, req: &Request) -> Option<(u16, Json)> {
    match clean_path {
        "/accounts/me" => Some((200, account_summary_json())),
        "/accounts/login" | "/accounts/external_login" | "/accounts/link" => {
            Some(login_response(req))
        }
        "/accounts/retrieve_external_account" => {
            let (_, account_id, user_guid, display_name) = local_identity();
            Some((
                200,
                Json::obj(vec![
                    ("id", Json::str(&account_id)),
                    ("buid", Json::str(&user_guid)),
                    ("external_id", Json::str(&account_id)),
                    ("display_name", Json::str(&display_name)),
                    ("linked", Json::Bool(true)),
                ]),
            ))
        }
        _ => None,
    }
}

/// Handles `/game-account/*` routes.
pub fn handle_game_account(clean_path: &str, req: &Request) -> Option<(u16, Json)> {
    match clean_path {
        "/game-account/login"
        | "/game-account/external-login"
        | "/game-account/game-code-login"
        | "/game-account/link"
        | "/game-account/external-link" => Some(login_response(req)),
        "/game-account/link/resolve" | "/game-account/external-link/resolve" => {
            let (_, account_id, user_guid, display_name) = local_identity();
            Some((
                200,
                Json::obj(vec![
                    ("status", Json::str("resolved")),
                    ("account_id", Json::str(&account_id)),
                    ("buid", Json::str(&user_guid)),
                    ("display_name", Json::str(&display_name)),
                    ("linked", Json::Bool(true)),
                ]),
            ))
        }
        _ => None,
    }
}

/// Handles `/legal_documents/*` routes.
pub fn handle_legal_documents(clean_path: &str) -> Option<(u16, Json)> {
    match clean_path {
        "/legal_documents/required" => Some((
            200,
            Json::obj(vec![
                ("documents", Json::Arr(Vec::new())),
                ("required", Json::Arr(Vec::new())),
            ]),
        )),
        "/legal_documents/accept" => Some((200, Json::obj(vec![("accepted", Json::Bool(true))]))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::is_refused_clean_path;

    #[test]
    fn refused_clean_path_exact_matches() {
        assert!(is_refused_clean_path("/entitlements"));
        assert!(is_refused_clean_path("/fulfillment"));
        assert!(is_refused_clean_path("/ugc-content/refresh-entitlement"));
        assert!(is_refused_clean_path("/vccs"));
        assert!(is_refused_clean_path("/wallet/user_wallets"));
    }

    #[test]
    fn refused_clean_path_nested_matches() {
        assert!(is_refused_clean_path("/entitlements/items/123"));
        assert!(is_refused_clean_path("/fulfillment/claim"));
        assert!(is_refused_clean_path(
            "/ugc-content/refresh-entitlement/all"
        ));
        assert!(is_refused_clean_path("/vccs/balance"));
        assert!(is_refused_clean_path("/wallet/user_wallets/balance"));
    }

    #[test]
    fn refused_clean_path_near_misses_and_allowed() {
        assert!(!is_refused_clean_path("/entitlements_extra"));
        assert!(!is_refused_clean_path("/vccs2"));
        assert!(!is_refused_clean_path("/wallet/other"));
        assert!(!is_refused_clean_path("/wallet/user_wallets_backup"));
        assert!(!is_refused_clean_path("/accounts/me/profile"));
        assert!(!is_refused_clean_path("/"));
    }
}
