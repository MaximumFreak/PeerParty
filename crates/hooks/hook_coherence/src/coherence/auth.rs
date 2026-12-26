//! Authentication, Player Accounts, identity linking, and store/billing refusal
//! for the coherence 2.x local LAN stand-in.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{hex, random_text};
use crate::util::json::Json;

/// Alphabet for one-time account linking codes.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Maximum length of a player display name, username, email, or avatar URL.
const MAX_FIELD_LEN: usize = 128;
/// Maximum number of linked identity providers tracked in memory.
const MAX_LINKED: usize = 16;
/// Maximum number of active one-time codes kept in memory.
const MAX_CODES: usize = 32;

/// Path prefixes that belong to billing, store, entitlement, or purchase flows
/// and must be refused in local play (`LEGAL.md`).
const REFUSED_SEGMENTS: &[&str] = &[
    "/billing",
    "/checkout",
    "/credits",
    "/entitlement",
    "/iap",
    "/order",
    "/payment",
    "/purchase",
    "/receipt",
    "/store",
    "/subscription",
    "/wallet",
];

#[derive(Default)]
struct AccountState {
    session_token: String,
    username: String,
    display_name: String,
    email: String,
    avatar_url: String,
    profile_key: String,
    profile_group_id: String,
    linked: HashSet<String>,
    one_time_codes: HashMap<String, i64>,
}

fn state() -> &'static Mutex<AccountState> {
    static STATE: OnceLock<Mutex<AccountState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.auth", AccountState::default()))
}

/// Current UNIX timestamp in seconds.
pub fn unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Current UNIX timestamp in milliseconds.
pub fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Encodes a `PeerId` as a 32-character lowercase hex coherence `PlayerAccountId`.
pub fn player_id_of(peer: PeerId) -> String {
    hex(&peer.0)
}

/// Reverses a 32-character hex coherence `PlayerAccountId` back into a `PeerId`.
pub fn peer_from_player_id(id: &str) -> Option<PeerId> {
    let bytes = id.as_bytes();
    if bytes.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = from_hex_nibble(bytes[i * 2])?;
        let lo = from_hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(PeerId(out))
}

fn from_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Returns `(player_id, display_name)` for the local player.
pub fn local_identity() -> (String, String) {
    if let Some(lan) = crate::net::lan_if_started() {
        let pid = player_id_of(lan.me());
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
        let name = if !st.display_name.is_empty() {
            st.display_name.clone()
        } else {
            lan.name().to_string()
        };
        return (pid, name);
    }
    static FALLBACK_ID: OnceLock<String> = OnceLock::new();
    let pid = FALLBACK_ID
        .get_or_init(|| {
            let mut raw = [0u8; 16];
            let pid_bytes = std::process::id().to_le_bytes();
            raw[..4].copy_from_slice(&pid_bytes);
            raw[4..12].copy_from_slice(&0x636f_6865_7265_6e63u64.to_le_bytes());
            hex(&raw)
        })
        .clone();
    let st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
    let name = if !st.display_name.is_empty() {
        st.display_name.clone()
    } else {
        "Player".to_string()
    };
    (pid, name)
}

/// Iteratively percent-decodes (up to 4 passes), converts `\` to `/`, strips matrix
/// parameters, collapses `//`, resolves `.`/`..` dot-segments, and lowercases `path`.
/// Returns `(normalized_path, saw_nul)`.
fn normalize_refusal_path(path: &str) -> (String, bool) {
    let without_query = path.split(['?', '#']).next().unwrap_or(path);
    let mut decoded = without_query.to_string();
    for _ in 0..4 {
        let next = crate::util::http::percent_decode(&decoded);
        if next == decoded {
            break;
        }
        decoded = next;
    }
    let has_nul = decoded.contains('\0');
    let replaced = decoded.replace('\\', "/").to_ascii_lowercase();
    let mut resolved: Vec<&str> = Vec::new();
    for raw_seg in replaced.split('/') {
        let seg = raw_seg.split(';').next().unwrap_or(raw_seg);
        match seg {
            "" | "." => {}
            ".." => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    (format!("/{}", resolved.join("/")), has_nul)
}

/// Whether `path` targets a billing, store, purchase, or entitlement endpoint that
/// must be refused in local play.
pub fn is_store_or_billing_path(path: &str) -> bool {
    let (normalized, has_nul) = normalize_refusal_path(path);
    if has_nul {
        return true;
    }
    if REFUSED_SEGMENTS.iter().any(|seg| normalized.contains(seg)) {
        return true;
    }
    let raw_lower = path
        .split(['?', '#'])
        .next()
        .unwrap_or(path)
        .replace('\\', "/")
        .to_ascii_lowercase();
    REFUSED_SEGMENTS.iter().any(|seg| raw_lower.contains(seg))
}

/// Builds a standard coherence Cloud error JSON body matching `RequestException`.
pub fn error_json(code: &str, message: &str) -> String {
    Json::obj(vec![
        ("error", Json::str(code)),
        ("message", Json::str(message)),
    ])
    .to_string()
}

fn clamp_str(s: &str) -> String {
    s.trim().chars().take(MAX_FIELD_LEN).collect()
}

fn ensure_session_token(st: &mut AccountState, player_id: &str) -> String {
    if st.session_token.is_empty() {
        let suffix = random_text(24, b"abcdefghijklmnopqrstuvwxyz0123456789");
        st.session_token = format!("pp-coh-{player_id}-{suffix}");
    }
    st.session_token.clone()
}

fn build_login_response(
    st: &mut AccountState,
    player_id: &str,
    default_name: &str,
    kv: Vec<Json>,
    lobbies: Vec<Json>,
) -> String {
    let token = ensure_session_token(st, player_id);
    if st.display_name.is_empty() {
        st.display_name = clamp_str(default_name);
    }
    if st.username.is_empty() {
        st.username = st.display_name.clone();
    }
    if st.profile_group_id.is_empty() {
        st.profile_group_id = format!("grp-{player_id}");
    }

    Json::obj(vec![
        ("session_token", Json::str(token)),
        ("id", Json::str(player_id)),
        ("username", Json::str(&st.username)),
        ("email", Json::str(&st.email)),
        ("display_name", Json::str(&st.display_name)),
        ("avatar_url", Json::str(&st.avatar_url)),
        ("verified", Json::Bool(true)),
        ("new_player", Json::Bool(false)),
        ("profile_key", Json::str(&st.profile_key)),
        ("profile_group_id", Json::str(&st.profile_group_id)),
        ("kv", Json::Arr(kv)),
        ("lobbies", Json::Arr(lobbies)),
    ])
    .to_string()
}

/// Handles `POST /login/*`, `POST /account`, and `POST /session`.
pub fn handle_login(path: &str, body: &str) -> (u16, String) {
    let (player_id, default_name) = local_identity();
    let parsed = Json::parse(body);
    // Fetch sibling module state before acquiring coherence.auth (same LockLevel::SdkState).
    let kv = super::storage::kv_json_array(&player_id);
    let lobbies: Vec<Json> = super::lobbies::local_lobby_ids()
        .into_iter()
        .map(Json::str)
        .collect();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");

    if let Some(obj) = parsed.as_ref() {
        if let Some(u) = obj.get_str("username")
            && !u.trim().is_empty()
        {
            st.username = clamp_str(u);
        }
        if let Some(d) = obj.get_str("display_name")
            && !d.trim().is_empty()
        {
            st.display_name = clamp_str(d);
        }
        if let Some(e) = obj.get_str("email")
            && !e.trim().is_empty()
        {
            st.email = clamp_str(e);
        }
        if let Some(pk) = obj.get_str("profile_key") {
            st.profile_key = clamp_str(pk);
        }
        if let Some(code) = obj.get_str("code")
            && path.ends_with("/code")
        {
            let now = unix_secs();
            st.one_time_codes.retain(|_, exp| *exp > now);
            st.one_time_codes.remove(code);
        }
    }

    if let Some(provider) = path.strip_prefix("/login/")
        && !provider.is_empty()
        && st.linked.len() < MAX_LINKED
    {
        st.linked.insert(provider.to_ascii_lowercase());
    }

    let json = build_login_response(&mut st, &player_id, &default_name, kv, lobbies);
    (200, json)
}

/// Handles `/account/*` and `/link/*` account management endpoints.
pub fn handle_account(method: &str, path: &str, body: &str) -> (u16, String) {
    let (player_id, default_name) = local_identity();
    let parsed = Json::parse(body);

    match (method, path) {
        ("GET", "/account/info") => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            if st.display_name.is_empty() {
                st.display_name = clamp_str(&default_name);
            }
            let linked: Vec<Json> = st.linked.iter().map(Json::str).collect();
            let resp = Json::obj(vec![
                ("id", Json::str(&player_id)),
                ("username", Json::str(&st.username)),
                ("email", Json::str(&st.email)),
                ("display_name", Json::str(&st.display_name)),
                ("avatar_url", Json::str(&st.avatar_url)),
                ("verified", Json::Bool(true)),
                ("linked_identities", Json::Arr(linked)),
            ]);
            (200, resp.to_string())
        }
        ("POST" | "PUT", "/account/display") => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            if let Some(obj) = parsed.as_ref() {
                if let Some(dn) = obj.get_str("display_name") {
                    st.display_name = clamp_str(dn);
                }
                if let Some(av) = obj.get_str("avatar_url") {
                    st.avatar_url = clamp_str(av);
                }
            }
            let resp = Json::obj(vec![
                ("display_name", Json::str(&st.display_name)),
                ("avatar_url", Json::str(&st.avatar_url)),
                ("filtered", Json::Bool(false)),
            ]);
            (200, resp.to_string())
        }
        ("DELETE", "/account/display") => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            st.display_name.clear();
            st.avatar_url.clear();
            let resp = Json::obj(vec![
                ("display_name", Json::str("")),
                ("filtered", Json::Bool(false)),
            ]);
            (200, resp.to_string())
        }
        ("POST" | "PUT", "/account/email") => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            if let Some(email) = parsed.as_ref().and_then(|o| o.get_str("email")) {
                st.email = clamp_str(email);
            }
            let resp = Json::obj(vec![
                ("email", Json::str(&st.email)),
                ("verified", Json::Bool(true)),
            ]);
            (200, resp.to_string())
        }
        ("DELETE", "/account/email") => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            st.email.clear();
            (200, "{}".to_string())
        }
        ("GET", "/account/profiles") => {
            let st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            let profile = Json::obj(vec![
                ("id", Json::str(&player_id)),
                ("profile_key", Json::str(&st.profile_key)),
                (
                    "display_name",
                    Json::str(if st.display_name.is_empty() {
                        &default_name
                    } else {
                        &st.display_name
                    }),
                ),
            ]);
            (
                200,
                Json::obj(vec![("profiles", Json::Arr(vec![profile]))]).to_string(),
            )
        }
        ("POST", "/link/code") => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            let now = unix_secs();
            st.one_time_codes.retain(|_, exp| *exp > now);
            if st.one_time_codes.len() >= MAX_CODES
                && let Some(first) = st.one_time_codes.keys().next().cloned()
            {
                st.one_time_codes.remove(&first);
            }
            let code = random_text(6, CODE_ALPHABET);
            let expires_at = now + 300;
            st.one_time_codes.insert(code.clone(), expires_at);
            let resp = Json::obj(vec![
                ("code", Json::str(code)),
                ("expires_at", Json::int(expires_at)),
            ]);
            (200, resp.to_string())
        }
        ("POST", p) if p.starts_with("/link/") => {
            let provider = p.trim_start_matches("/link/").to_ascii_lowercase();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            if !provider.is_empty() && st.linked.len() < MAX_LINKED {
                st.linked.insert(provider);
            }
            (200, "{}".to_string())
        }
        ("DELETE", p) if p.starts_with("/link/") => {
            let provider = p.trim_start_matches("/link/").to_ascii_lowercase();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.auth");
            st.linked.remove(&provider);
            (200, "{}".to_string())
        }
        _ => (
            404,
            error_json("ERR_NOT_FOUND", "account endpoint not found"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_id_roundtrips_through_player_id() {
        let peer = PeerId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba,
            0xdc, 0xfe,
        ]);
        let pid = player_id_of(peer);
        assert_eq!(pid, "0123456789abcdef1032547698badcfe");
        assert_eq!(peer_from_player_id(&pid), Some(peer));
        assert_eq!(peer_from_player_id("short"), None);
        assert_eq!(peer_from_player_id(&"z".repeat(32)), None);
    }

    #[test]
    fn refuses_billing_and_entitlement_paths() {
        assert!(is_store_or_billing_path("/v1/play/billing/status"));
        assert!(is_store_or_billing_path("/entitlements/check?foo=1"));
        assert!(is_store_or_billing_path("/store/purchases"));
        assert!(!is_store_or_billing_path("/login/guest"));
        assert!(!is_store_or_billing_path("/lobbies/search"));
    }

    #[test]
    fn refuses_encoded_and_traversal_billing_bypasses() {
        for bypass in [
            "/v1/play/%62illing/status",
            "/v1/play/%2562illing/status",
            "/v1/play/health/../billing/plan",
            "/v1/play/health/%2e%2e/%62illing",
            "/v1/play/health/%252e%252e/billing",
            r"/v1/play\billing\status",
            r"/v1/play\store\purchases",
            "/v1/play//billing///status",
            "/v1/play/./billing/status",
            "/v1/play/billing;v=1/status",
            "/v1/play/billing/../health",
            "/v1/play/billing%00/status",
        ] {
            assert!(
                is_store_or_billing_path(bypass),
                "expected billing bypass to be refused: {bypass}"
            );
        }
        assert!(!is_store_or_billing_path("/v1/play/health/../lobbies"));
    }

    #[test]
    fn guest_login_and_display_name_roundtrip() {
        let (code, body) = handle_login("/login/guest", r#"{"username":"alice"}"#);
        assert_eq!(code, 200);
        let j = Json::parse(&body).expect("valid json");
        assert!(
            j.get_str("session_token")
                .is_some_and(|t| t.starts_with("pp-coh-"))
        );
        assert_eq!(j.get_str("username"), Some("alice"));
        assert_eq!(j.get_bool("verified"), Some(true));

        let (c2, b2) = handle_account("POST", "/account/display", r#"{"display_name":"Alice"}"#);
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("valid json");
        assert_eq!(j2.get_str("display_name"), Some("Alice"));
        assert_eq!(j2.get_bool("filtered"), Some(false));
    }
}
