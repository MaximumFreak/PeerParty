//! Authentication, sessions (Guest, Platform, White-Label, Remote), connected
//! accounts, player profile/lookup, and strict store/commerce refusal for the
//! LootLocker local LAN stand-in.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use peerparty_base::PeerId;
use peerparty_base::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::Json;
use crate::util::time::{now_iso, unix_now};

/// Crockford Base32 alphabet used for LootLocker ULIDs and public UIDs.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Maximum length of a player display name, email, or identifier field.
const MAX_FIELD_LEN: usize = 128;
/// Maximum number of connected account providers tracked per session.
const MAX_CONNECTED: usize = 16;
/// Maximum number of white-label emails tracked in memory.
const MAX_WHITE_LABEL: usize = 32;

/// Path fragments belonging to store, catalog, purchase, currency, wallet,
/// entitlement, grant, loot-box, receipt verification, or server/admin APIs
/// that must be refused in local play (`LEGAL.md`).
const REFUSED_FRAGMENTS: &[&str] = &[
    "/admin/",
    "/apple",
    "/balance",
    "/billing",
    "/catalog",
    "/checkout",
    "/currencies",
    "/currency",
    "/drop-table",
    "/drop_table",
    "/droptable",
    "/entitlement",
    "/google-play",
    "/grant",
    "/iap",
    "/loot-box",
    "/loot_box",
    "/lootbox",
    "/order",
    "/payment",
    "/purchase",
    "/receipt",
    "/redeem",
    "/server/",
    "/steam/verify",
    "/store",
    "/subscription",
    "/wallet",
];

/// Deterministic LootLocker identity for a local or LAN player.
#[derive(Clone, Debug)]
pub struct PlayerIdentity {
    /// Positive numeric LootLocker player ID.
    pub player_id: u64,
    /// 26-character Crockford Base32 player ULID.
    pub player_ulid: String,
    /// 8-character uppercase public UID.
    pub public_uid: String,
    /// Provider- or game-supplied player identifier (defaults to `player_ulid`).
    pub player_identifier: String,
    /// Display name returned by player profile and lookup endpoints.
    pub player_name: String,
}

#[derive(Default)]
struct AuthState {
    session_token: String,
    player_identifier: String,
    player_name: String,
    created_at: String,
    seen_before: bool,
    is_public: bool,
    connected_accounts: HashSet<String>,
    white_label_tokens: HashMap<String, String>,
    remote_lease_code: String,
    remote_lease_nonce: String,
}

fn state() -> &'static Mutex<AuthState> {
    static STATE: OnceLock<Mutex<AuthState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("lootlocker.auth", AuthState::default()))
}

/// Deterministic positive numeric `player_id` derived from a `PeerId`.
pub fn player_id_of(peer: PeerId) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&peer.0[..8]);
    let raw = u64::from_le_bytes(b) & 0x7FFF_FFFF_FFFF_FFFF;
    if raw == 0 { 1 } else { raw }
}

/// Deterministic 26-character Crockford Base32 ULID derived from a `PeerId`.
pub fn ulid_of(peer: PeerId) -> String {
    let mut out = String::with_capacity(26);
    out.push_str("01PP");
    let mut acc: u128 = u128::from_be_bytes(peer.0);
    for _ in 0..22 {
        let idx = (acc & 0x1F) as usize;
        if let Some(&ch) = CROCKFORD.get(idx) {
            out.push(ch as char);
        }
        acc >>= 5;
    }
    out
}

/// Deterministic 8-character uppercase `public_uid` derived from a `PeerId`.
pub fn public_uid_of(peer: PeerId) -> String {
    let mut out = String::with_capacity(8);
    let mut acc = u64::from_le_bytes([
        peer.0[8], peer.0[9], peer.0[10], peer.0[11], peer.0[12], peer.0[13], peer.0[14],
        peer.0[15],
    ]);
    for _ in 0..8 {
        let idx = (acc & 0x1F) as usize;
        if let Some(&ch) = CROCKFORD.get(idx) {
            out.push(ch as char);
        }
        acc >>= 5;
    }
    out
}

fn fallback_peer() -> PeerId {
    static FALLBACK: OnceLock<PeerId> = OnceLock::new();
    *FALLBACK.get_or_init(|| {
        let mut raw = [0u8; 16];
        let pid_bytes = std::process::id().to_le_bytes();
        raw[..4].copy_from_slice(&pid_bytes);
        raw[4..12].copy_from_slice(&0x6C6F_6F74_6C6F_636Bu64.to_le_bytes());
        raw[12..16].copy_from_slice(&pid_bytes);
        PeerId(raw)
    })
}

/// Returns the local player's deterministic LootLocker identity.
pub fn local_identity() -> PlayerIdentity {
    let (peer, lan_name) = if let Some(lan) = crate::net::lan_if_started() {
        (lan.me(), lan.name().to_string())
    } else {
        (fallback_peer(), "Player".to_string())
    };
    let ulid = ulid_of(peer);
    let st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
    let player_name = if !st.player_name.is_empty() {
        st.player_name.clone()
    } else {
        lan_name
    };
    let player_identifier = if !st.player_identifier.is_empty() {
        st.player_identifier.clone()
    } else {
        ulid.clone()
    };
    PlayerIdentity {
        player_id: player_id_of(peer),
        player_ulid: ulid,
        public_uid: public_uid_of(peer),
        player_identifier,
        player_name,
    }
}

/// Lists local player + currently connected LAN peers as LootLocker identities.
pub fn all_known_players() -> Vec<PlayerIdentity> {
    let mut out = vec![local_identity()];
    if let Some(lan) = crate::net::lan_if_started() {
        let me = lan.me();
        for (peer_id, peer_name) in lan.peers() {
            if peer_id == me {
                continue;
            }
            let ulid = ulid_of(peer_id);
            out.push(PlayerIdentity {
                player_id: player_id_of(peer_id),
                player_ulid: ulid.clone(),
                public_uid: public_uid_of(peer_id),
                player_identifier: ulid,
                player_name: peer_name,
            });
        }
    }
    out
}

/// Whether `path` targets a store, catalog, purchase, currency, wallet,
/// entitlement, grant, or server/admin endpoint that must be refused.
pub fn is_refused_path(path: &str) -> bool {
    let (clean, has_nul) = crate::util::http::normalize_refusal_path(path);
    if has_nul || clean == "/admin" || clean == "/server" {
        return true;
    }
    REFUSED_FRAGMENTS.iter().any(|frag| clean.contains(frag))
}

/// Standard LootLocker error JSON body.
pub fn error_json(message: &str) -> String {
    let trace_id = random_text(16, b"0123456789abcdef");
    Json::obj(vec![
        ("error", Json::str(message)),
        ("message", Json::str(message)),
        ("trace_id", Json::str(trace_id)),
    ])
    .to_string()
}

use crate::util::baas::clamp_trimmed_chars;

/// Returns the first value matching query parameter `key` (case-insensitive).
pub fn query_param(raw_path: &str, key: &str) -> Option<String> {
    let (_, pairs) = crate::util::http::split_path_query(raw_path);
    crate::util::http::query_one_ignore_case(&pairs, key).map(str::to_string)
}

/// Returns all comma-separated or repeated values for query parameter `key` (or `key[]`).
pub fn query_params_all(raw_path: &str, key: &str) -> Vec<String> {
    let (_, params) = crate::util::http::split_path_query(raw_path);
    let array_key = format!("{key}[]");
    let mut out = Vec::new();
    for (k, v) in params {
        if k.eq_ignore_ascii_case(key) || k.eq_ignore_ascii_case(&array_key) {
            for part in v.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
            }
        }
    }
    out
}

pub use crate::util::http::url_decode as percent_decode;

/// Handles `POST /game/v2/session/*`, `POST /game/session/*`, and legacy `POST /game/v1/session`.
pub fn handle_session_start(provider: &str, body: &str) -> (u16, String) {
    let req = Json::parse(body).unwrap_or(Json::Null);
    let requested_id = req
        .get_str("player_identifier")
        .or_else(|| req.get_str("steam_id"))
        .or_else(|| req.get_str("email"))
        .map(|s| clamp_trimmed_chars(s, MAX_FIELD_LEN))
        .unwrap_or_default();

    let (peer, lan_name) = if let Some(lan) = crate::net::lan_if_started() {
        (lan.me(), lan.name().to_string())
    } else {
        (fallback_peer(), "Player".to_string())
    };
    let player_id = player_id_of(peer);
    let ulid = ulid_of(peer);
    let public_uid = public_uid_of(peer);

    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
    if st.created_at.is_empty() {
        st.created_at = now_iso();
    }
    if !requested_id.is_empty() {
        st.player_identifier = requested_id;
    } else if st.player_identifier.is_empty() {
        st.player_identifier = ulid.clone();
    }
    if st.player_name.is_empty() {
        st.player_name = lan_name;
    }
    let suffix = random_text(24, b"abcdefghijklmnopqrstuvwxyz0123456789");
    st.session_token = format!("pp-ll-{public_uid}-{suffix}");
    let prov = clamp_trimmed_chars(provider, MAX_FIELD_LEN);
    if !prov.is_empty() && prov != "guest" && st.connected_accounts.len() < MAX_CONNECTED {
        st.connected_accounts.insert(prov);
    }
    let seen = st.seen_before;
    st.seen_before = true;

    (
        200,
        Json::obj(vec![
            ("success", Json::Bool(true)),
            ("session_token", Json::str(&st.session_token)),
            ("player_identifier", Json::str(&st.player_identifier)),
            ("player_id", Json::u64(player_id)),
            ("player_name", Json::str(&st.player_name)),
            ("player_ulid", Json::str(&ulid)),
            ("player_created_at", Json::str(&st.created_at)),
            ("public_uid", Json::str(&public_uid)),
            ("seen_before", Json::Bool(seen)),
            ("check_grant_notifications", Json::Bool(false)),
            ("check_deactivation_notifications", Json::Bool(false)),
        ])
        .to_string(),
    )
}

/// Handles `POST /game/session/remote/lease`.
pub fn handle_remote_lease() -> (u16, String) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
    if st.remote_lease_code.is_empty() {
        st.remote_lease_code = random_text(6, b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789");
        st.remote_lease_nonce = random_text(16, b"abcdefghijklmnopqrstuvwxyz0123456789");
    }
    (
        200,
        Json::obj(vec![
            ("code", Json::str(&st.remote_lease_code)),
            ("nonce", Json::str(&st.remote_lease_nonce)),
            ("qr_url", Json::str("https://api.lootlocker.io/remote")),
            ("lease_status", Json::str("authorized")),
        ])
        .to_string(),
    )
}

/// Handles `GET /game/v1/session/check` and `DELETE /game/v1/session`.
pub fn handle_session_manage(method: &str) -> (u16, String) {
    match method {
        "GET" => (
            200,
            Json::obj(vec![
                ("success", Json::Bool(true)),
                ("valid", Json::Bool(true)),
            ])
            .to_string(),
        ),
        "DELETE" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
            st.session_token.clear();
            (204, String::new())
        }
        _ => (405, error_json("method not allowed")),
    }
}

/// Handles `/white-label-login/*` endpoints.
pub fn handle_white_label(method: &str, clean_path: &str, body: &str) -> (u16, String) {
    if method != "POST" {
        return (405, error_json("method not allowed"));
    }
    let req = Json::parse(body).unwrap_or(Json::Null);
    let email = req
        .get_str("email")
        .map(|s| clamp_trimmed_chars(s, MAX_FIELD_LEN))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "player@local.lan".to_string());
    let id = local_identity().player_id;
    let now = now_iso();

    let white_label_user = |token: Option<String>| {
        let mut fields = vec![
            ("id", Json::u64(id)),
            ("game_id", Json::int(1)),
            ("email", Json::str(email.clone())),
            ("created_at", Json::str(&now)),
            ("updated_at", Json::str(&now)),
            ("deleted_at", Json::Null),
            ("validated_at", Json::str(&now)),
        ];
        if let Some(tok) = token {
            fields.push(("session_token", Json::str(tok)));
        }
        (200, Json::obj(fields).to_string())
    };
    let mint_wl_token = || {
        format!(
            "pp-wl-{}",
            random_text(24, b"abcdefghijklmnopqrstuvwxyz0123456789")
        )
    };

    match clean_path {
        "/white-label-login/sign-up" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
            if !st.white_label_tokens.contains_key(&email)
                && st.white_label_tokens.len() >= MAX_WHITE_LABEL
            {
                return (429, error_json("white-label account limit reached"));
            }
            st.white_label_tokens
                .entry(email.clone())
                .or_insert_with(mint_wl_token);
            drop(st);
            white_label_user(None)
        }
        "/white-label-login/login" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
            let tok = if let Some(existing) = st.white_label_tokens.get(&email) {
                existing.clone()
            } else {
                if st.white_label_tokens.len() >= MAX_WHITE_LABEL {
                    return (429, error_json("white-label session limit reached"));
                }
                let fresh = mint_wl_token();
                st.white_label_tokens.insert(email.clone(), fresh.clone());
                fresh
            };
            drop(st);
            white_label_user(Some(tok))
        }
        "/white-label-login/verify-session" => {
            let tok = req
                .get_str("session_token")
                .or_else(|| req.get_str("token"))
                .unwrap_or("");
            let valid = {
                let st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
                !tok.is_empty()
                    && st
                        .white_label_tokens
                        .get(&email)
                        .is_some_and(|expected| expected == tok)
            };
            if !valid {
                return (401, error_json("invalid white-label session"));
            }
            (
                200,
                Json::obj(vec![
                    ("email", Json::str(email)),
                    ("status", Json::Bool(true)),
                ])
                .to_string(),
            )
        }
        "/white-label-login/request-verification" | "/white-label-login/request-reset-password" => {
            (204, String::new())
        }
        _ => (404, error_json("white-label endpoint not found")),
    }
}

/// Handles `/game/v1/connected-accounts` and `/game/v1/connected-accounts/{provider}`.
pub fn handle_connected_accounts(method: &str, clean_path: &str) -> (u16, String) {
    let provider = clean_path
        .strip_prefix("/game/v1/connected-accounts/")
        .or_else(|| clean_path.strip_prefix("/game/connected-accounts/"))
        .map(|s| clamp_trimmed_chars(s, MAX_FIELD_LEN));
    let me = local_identity();

    match (method, provider) {
        ("GET", None) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
            let mut items: Vec<String> = st.connected_accounts.iter().cloned().collect();
            items.sort_unstable();
            let arr: Vec<Json> = items
                .into_iter()
                .map(|p| {
                    Json::obj(vec![
                        ("provider", Json::str(p)),
                        ("platform_id", Json::str(&me.player_identifier)),
                        ("player_ulid", Json::str(&me.player_ulid)),
                    ])
                })
                .collect();
            (
                200,
                Json::obj(vec![("connected_accounts", Json::Arr(arr))]).to_string(),
            )
        }
        ("PUT" | "POST", Some(prov)) if !prov.is_empty() => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
            if st.connected_accounts.len() < MAX_CONNECTED {
                st.connected_accounts.insert(prov.clone());
            }
            (
                200,
                Json::obj(vec![
                    ("provider", Json::str(prov)),
                    ("platform_id", Json::str(&me.player_identifier)),
                    ("player_ulid", Json::str(&me.player_ulid)),
                ])
                .to_string(),
            )
        }
        ("DELETE", Some(prov)) if !prov.is_empty() => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
            st.connected_accounts.remove(&prov);
            (204, String::new())
        }
        _ => (404, error_json("connected accounts endpoint not found")),
    }
}

/// Handles `GET /game/ping`.
pub fn handle_ping() -> (u16, String) {
    (
        200,
        Json::obj(vec![
            ("date", Json::str(now_iso())),
            ("timestamp", Json::int(unix_now())),
        ])
        .to_string(),
    )
}

/// Handles `GET`/`PATCH` `/game/player/name` (and `/game/v1/player/name`).
pub fn handle_player_name(method: &str, body: &str) -> (u16, String) {
    match method {
        "GET" => {
            let me = local_identity();
            (
                200,
                Json::obj(vec![("name", Json::str(me.player_name))]).to_string(),
            )
        }
        "PATCH" | "POST" | "PUT" => {
            let req = Json::parse(body).unwrap_or(Json::Null);
            let name = req
                .get_str("name")
                .map(|s| clamp_trimmed_chars(s, MAX_FIELD_LEN))
                .unwrap_or_default();
            if name.is_empty() {
                return (400, error_json("name must not be empty"));
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
            st.player_name = name.clone();
            (200, Json::obj(vec![("name", Json::str(name))]).to_string())
        }
        _ => (405, error_json("method not allowed")),
    }
}

/// Handles `GET /game/v1/player/info` (and `/game/player/info`).
pub fn handle_player_info() -> (u16, String) {
    let me = local_identity();
    let is_public = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth").is_public;
    (
        200,
        Json::obj(vec![
            ("success", Json::Bool(true)),
            ("player_id", Json::u64(me.player_id)),
            ("player_ulid", Json::str(me.player_ulid)),
            ("public_uid", Json::str(me.public_uid)),
            ("name", Json::str(me.player_name)),
            ("is_public", Json::Bool(is_public)),
            ("xp", Json::int(0)),
            ("level", Json::int(1)),
            (
                "level_thresholds",
                Json::obj(vec![("current", Json::int(0)), ("next", Json::int(100))]),
            ),
            ("account_balance", Json::str("0")),
        ])
        .to_string(),
    )
}

/// Handles `POST /game/player/profile/public` and `/game/player/profile/private`.
pub fn handle_profile_visibility(public: bool) -> (u16, String) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.auth");
    st.is_public = public;
    (
        200,
        Json::obj(vec![
            ("success", Json::Bool(true)),
            ("is_public", Json::Bool(public)),
        ])
        .to_string(),
    )
}

fn parse_canonical_ids(filters: &[String]) -> HashSet<u64> {
    filters
        .iter()
        .filter_map(|f| {
            let canonical = f == "0"
                || (!f.is_empty() && !f.starts_with('0') && f.bytes().all(|b| b.is_ascii_digit()));
            if canonical {
                f.parse::<u64>().ok()
            } else {
                None
            }
        })
        .collect()
}

/// Handles `/game/player/lookup/name`, `/game/player/lookup/ids`, and `/game/player/lookup/ulids`.
pub fn handle_player_lookup(raw_path: &str) -> (u16, String) {
    let id_filters = query_params_all(raw_path, "player_id");
    let ulid_filters = query_params_all(raw_path, "player_ulid");
    let uid_filters = query_params_all(raw_path, "player_public_uid");
    let name_filters = query_params_all(raw_path, "player_name");
    let has_filter = !id_filters.is_empty()
        || !ulid_filters.is_empty()
        || !uid_filters.is_empty()
        || !name_filters.is_empty();
    let id_set = parse_canonical_ids(&id_filters);

    let players: Vec<Json> = all_known_players()
        .into_iter()
        .filter(|p| {
            if !has_filter {
                return true;
            }
            id_set.contains(&p.player_id)
                || ulid_filters
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case(&p.player_ulid))
                || uid_filters
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case(&p.public_uid))
                || name_filters
                    .iter()
                    .any(|f| p.player_name.eq_ignore_ascii_case(f))
        })
        .map(|p| {
            Json::obj(vec![
                ("player_id", Json::u64(p.player_id)),
                ("player_ulid", Json::str(p.player_ulid)),
                ("public_uid", Json::str(&p.public_uid)),
                ("player_public_uid", Json::str(p.public_uid)),
                ("player_identifier", Json::str(p.player_identifier)),
                ("name", Json::str(p.player_name)),
                ("last_active_platform", Json::str("steam")),
            ])
        })
        .collect();

    (
        200,
        Json::obj(vec![("players", Json::Arr(players))]).to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::query_param;

    #[test]
    fn query_param_handles_edge_cases() {
        let cases = [
            ("/game/player", "a", None),
            ("/game/player?", "a", None),
            ("/game/player?", "", None),
            ("/game/player?=val", "", Some("val")),
            ("/game/player?foo=bar&baz=qux", "foo", Some("bar")),
            ("/game/player?FOO=bar&baz=qux", "foo", Some("bar")),
            ("/game/player?%61=1&b=2", "a", Some("1")),
            ("/game/player?%61=1&b=2", "A", Some("1")),
            ("/game/player?%41=2", "a", Some("2")),
            (
                "/game/player?msg=hello+world%21",
                "msg",
                Some("hello world!"),
            ),
            ("/game/player?a+b=space+val", "a b", Some("space val")),
            ("/game/player?&flag&&a=1&", "flag", Some("")),
            ("/game/player?&a=1&&b=2&", "b", Some("2")),
            (
                "/game/player?dup=first&DUP=second&dup=third",
                "dup",
                Some("first"),
            ),
            (
                "/game/player?%64up=encoded&dup=plain",
                "dup",
                Some("encoded"),
            ),
            ("/game/player?a=1?2&b=3", "a", Some("1?2")),
            ("/game/player?a=1&b=2", "missing", None),
        ];

        for (raw_path, key, expected) in cases {
            let expected = expected.map(str::to_string);
            let actual = query_param(raw_path, key);
            assert_eq!(actual, expected, "path={raw_path:?} key={key:?}");
        }
    }

    #[test]
    fn refused_path_normalizes_obfuscated_variants() {
        for p in [
            "/game/v1/iap",
            "/game/v1/%69ap",
            "/game/v1/%2569ap",
            "/game/%252fstore",
            "/\\wallet",
            "/game\\billing",
            "/game/v1/x/../iap",
            "/game/v1//store",
            "/game/v1/%00ok",
            "/ADMIN",
            "/server",
        ] {
            assert!(super::is_refused_path(p), "expected refused: {p}");
        }
        assert!(!super::is_refused_path("/game/v1/player/info"));
        assert!(!super::is_refused_path("/game/ping"));
    }

    #[test]
    fn parse_canonical_ids_rejects_leading_zeros_and_non_decimal() {
        let filters: Vec<String> = ["0", "42", "042", "+42", " 42", "abc"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let set = super::parse_canonical_ids(&filters);
        assert!(set.contains(&0));
        assert!(set.contains(&42));
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn white_label_returns_429_for_new_email_at_cap() {
        for i in 0..super::MAX_WHITE_LABEL {
            let body = format!(r#"{{"email":"u{i}@local.lan"}}"#);
            let (code, _) = super::handle_white_label("POST", "/white-label-login/login", &body);
            assert_eq!(code, 200, "email {i} should fit under MAX_WHITE_LABEL");
        }
        let overflow = r#"{"email":"overflow@local.lan"}"#;
        let (signup_code, _) =
            super::handle_white_label("POST", "/white-label-login/sign-up", overflow);
        assert_eq!(signup_code, 429);
        let (login_code, _) =
            super::handle_white_label("POST", "/white-label-login/login", overflow);
        assert_eq!(login_code, 429);
        // Existing email continues to succeed while at capacity.
        let existing = r#"{"email":"u0@local.lan"}"#;
        let (existing_code, _) =
            super::handle_white_label("POST", "/white-label-login/login", existing);
        assert_eq!(existing_code, 200);
    }
}
