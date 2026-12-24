//! Authentication, session, player state, identity, heartbeat, time, RTT registration,
//! and strict commerce/billing/admin refusal for brainCloud.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;
use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

/// brainCloud reason code for malformed or invalid requests.
pub const REASON_BAD_REQUEST: i64 = 40001;
/// brainCloud reason code for refused or forbidden operations.
pub const REASON_FORBIDDEN: i64 = 40301;
/// brainCloud reason code for missing entities or endpoints.
pub const REASON_NOT_FOUND: i64 = 40401;

const MAX_ATTRIBUTES: usize = 256;
const MAX_IDENTITIES: usize = 32;
const MAX_SUMMARY_BYTES: usize = 32 * 1024;
const MAX_STRING_LEN: usize = 1024;

#[derive(Default)]
struct AuthState {
    player_name: Option<String>,
    language_code: String,
    country_code: String,
    timezone_offset: i64,
    attributes: HashMap<String, String>,
    identities: HashMap<String, String>,
    summary_friend_data: Option<Json>,
    last_game_id: String,
}

fn state() -> &'static Mutex<AuthState> {
    static STATE: OnceLock<Mutex<AuthState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(
            "braincloud.auth",
            AuthState {
                player_name: None,
                language_code: "en".to_string(),
                country_code: "US".to_string(),
                timezone_offset: 0,
                attributes: HashMap::new(),
                identities: HashMap::new(),
                summary_friend_data: None,
                last_game_id: "00000".to_string(),
            },
        )
    })
}

fn next_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Current Unix timestamp in milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Short deterministic hex representation of a PeerParty `PeerId`.
pub fn peer_hex(peer_id: PeerId) -> String {
    let mut s = String::with_capacity(16);
    for b in &peer_id.0[..8] {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Local PeerParty LAN peer ID (or deterministic fallback in unit tests).
pub fn local_peer_id() -> PeerId {
    crate::net::lan_if_started()
        .map(|l| l.me())
        .unwrap_or(PeerId([0xbc; 16]))
}

/// Deterministic brainCloud `profileId` for a PeerParty LAN peer ID.
pub fn profile_id_of(peer_id: PeerId) -> String {
    format!("bc-profile-{}", peer_hex(peer_id))
}

/// Deterministic brainCloud RTT `cxId` for a PeerParty LAN peer ID.
pub fn cx_id_of(peer_id: PeerId) -> String {
    format!("bc-cx-{}", peer_hex(peer_id))
}

/// Local player's brainCloud `profileId`.
pub fn local_profile_id() -> String {
    profile_id_of(local_peer_id())
}

/// Local player's brainCloud RTT `cxId`.
pub fn local_cx_id() -> String {
    cx_id_of(local_peer_id())
}

/// Local player's display name (respecting `UPDATE_NAME` overrides and `HookConfig`).
pub fn local_player_name() -> String {
    let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
    if let Some(ref name) = st.player_name
        && !name.is_empty()
    {
        return name.clone();
    }
    if let Some(lan) = crate::net::lan_if_started() {
        let lan_name = lan.name().trim();
        if !lan_name.is_empty() {
            return lan_name.to_string();
        }
    }
    "Player".to_string()
}

/// Iteratively percent-decodes a URL path or token (up to 4 passes) for security checks.
pub fn percent_decode(input: &str) -> String {
    let mut current = input.to_string();
    for _ in 0..4 {
        let mut out = Vec::with_capacity(current.len());
        let bytes = current.as_bytes();
        let mut i = 0;
        let mut changed = false;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                out.push((hi << 4) | lo);
                i += 3;
                changed = true;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        }
        let next = String::from_utf8_lossy(&out).into_owned();
        if !changed || next == current {
            return next;
        }
        current = next;
    }
    current
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Refused HTTP paths: S2S server-to-server dispatcher, admin, billing, store, IAP,
/// currency, wallet, entitlement, redemption, and catalog endpoints (`LEGAL.md`).
pub fn is_refused_http_path(path: &str) -> bool {
    let without_query = path.split(['?', '#']).next().unwrap_or(path);
    let decoded = percent_decode(without_query);
    if decoded.contains('\0') || decoded.contains("..") {
        return true;
    }
    let normalized = decoded.replace('\\', "/").to_ascii_lowercase();
    for raw_seg in normalized.split('/').filter(|s| !s.is_empty()) {
        let seg = raw_seg.split(';').next().unwrap_or(raw_seg);
        if matches!(
            seg,
            "s2sdispatcher"
                | "s2s"
                | "admin"
                | "billing"
                | "store"
                | "appstore"
                | "purchase"
                | "purchases"
                | "iap"
                | "currency"
                | "virtualcurrency"
                | "wallet"
                | "entitlement"
                | "entitlements"
                | "product"
                | "products"
                | "redemption"
                | "redemptioncode"
                | "promotion"
                | "promotions"
                | "catalog"
                | "itemcatalog"
                | "receipt"
                | "receipts"
        ) {
            return true;
        }
    }
    false
}

/// Refused brainCloud dispatcher `(service, operation)` pairs covering commerce, IAP,
/// virtual currency, store, redemption codes, promotions, S2S, and entitlement grants (`LEGAL.md`).
pub fn is_refused_service_op(service: &str, operation: &str) -> bool {
    let svc = service.trim().to_ascii_lowercase();
    let op = operation.trim().to_ascii_lowercase();

    if matches!(
        svc.as_str(),
        "product"
            | "virtualcurrency"
            | "appstore"
            | "itemcatalog"
            | "redemptioncode"
            | "promotion"
            | "campaign"
            | "gamestore"
            | "billing"
            | "s2s"
            | "admin"
            | "entitlement"
            | "entitlements"
            | "wallet"
    ) {
        return true;
    }

    if svc == "useritems"
        && !matches!(
            op.as_str(),
            "get_user_items_page" | "get_user_items_page_offset" | "get_user_item"
        )
    {
        return true;
    }

    const REFUSED_OP_SUBSTRINGS: &[&str] = &[
        "purchase",
        "verify_purchase",
        "verify_receipt",
        "redeem",
        "virtual_currency",
        "award_currency",
        "consume_currency",
        "credit_currency",
        "debit_currency",
        "grant_entitlement",
        "award_user_item",
        "sell_user_item",
        "open_bundle",
        "finalize_purchase",
        "start_steam_transaction",
        "finalize_steam_transaction",
        "get_sales_inventory",
        "get_eligible_promotions",
        "receipt",
        "wallet",
        "entitlement",
        "iap",
        "billing",
        "refund",
        "award_vc",
        "consume_vc",
    ];
    REFUSED_OP_SUBSTRINGS.iter().any(|s| op.contains(s))
}

/// Builds a successful brainCloud message response object (`{ "status": 200, "data": ... }`).
pub fn ok_response(data: Json) -> Json {
    Json::obj(vec![("status", Json::int(200)), ("data", data)])
}

/// Builds an error brainCloud message response object.
pub fn err_response(status: i64, reason_code: i64, message: &str) -> Json {
    Json::obj(vec![
        ("status", Json::int(status)),
        ("reason_code", Json::int(reason_code)),
        ("status_message", Json::str(message)),
        ("severity", Json::str("ERROR")),
    ])
}

/// Truncates a string safely at a UTF-8 character boundary.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn build_player_state_data(game_id: &str, session_id: &str) -> Json {
    let profile_id = local_profile_id();
    let name = local_player_name();
    let now = now_ms();
    let (lang, country, tz, summary) = {
        let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
        (
            st.language_code.clone(),
            st.country_code.clone(),
            st.timezone_offset,
            st.summary_friend_data
                .clone()
                .unwrap_or_else(|| Json::obj(vec![])),
        )
    };

    Json::obj(vec![
        ("id", Json::str(&profile_id)),
        ("profileId", Json::str(&profile_id)),
        ("sessionId", Json::str(session_id)),
        ("gameId", Json::str(game_id)),
        ("playerName", Json::str(&name)),
        ("emailAddress", Json::Null),
        ("pictureUrl", Json::Null),
        ("summaryFriendData", summary),
        ("countryCode", Json::str(&country)),
        ("languageCode", Json::str(&lang)),
        ("timeZoneOffset", Json::int(tz)),
        ("server_time", Json::int(now)),
        ("createdAt", Json::int(now)),
        ("updatedAt", Json::int(now)),
        ("loginCount", Json::int(1)),
        ("experiencePoints", Json::int(0)),
        ("experienceLevel", Json::int(1)),
        ("amountSpent", Json::int(0)),
        ("previousLogin", Json::int(now)),
        ("newUser", Json::str("false")),
        ("isTester", Json::Bool(false)),
        ("maxBundleMsgs", Json::int(64)),
        ("maxKillCount", Json::int(11)),
        ("playerSessionExpiry", Json::int(3600)),
        ("abTestingId", Json::int(0)),
        ("currency", Json::obj(vec![])),
        ("statistics", Json::obj(vec![])),
        ("entities", Json::Arr(Vec::new())),
        ("rewards", Json::obj(vec![])),
    ])
}

/// Handles `authenticationV2`, `playerState`, `identity`, `heartbeat`, `time`, and
/// `rttRegistration` brainCloud dispatcher services.
pub fn handle_message(
    service: &str,
    operation: &str,
    data: &Json,
    session_id: &str,
    game_id: &str,
    host: &str,
) -> Json {
    let svc = service.trim();
    let op = operation.trim().to_ascii_uppercase();

    match svc {
        "authenticationV2" => handle_authentication(&op, data, game_id),
        "playerState" => handle_player_state(&op, data, session_id, game_id),
        "identity" => handle_identity(&op, data),
        "heartbeat" => ok_response(Json::obj(vec![])),
        "time" => ok_response(Json::obj(vec![("server_time", Json::int(now_ms()))])),
        "rttRegistration" => handle_rtt_registration(&op, session_id, game_id, host),
        _ => err_response(404, REASON_NOT_FOUND, "unsupported auth service"),
    }
}

fn handle_authentication(op: &str, data: &Json, game_id: &str) -> Json {
    match op {
        "AUTHENTICATE" => {
            let effective_game = data
                .get_str("gameId")
                .filter(|s| !s.is_empty())
                .unwrap_or(if game_id.is_empty() { "00000" } else { game_id });
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
                st.last_game_id = truncate_utf8(effective_game, 64).to_string();
                if let Some(lang) = data.get_str("languageCode")
                    && !lang.is_empty()
                {
                    st.language_code = truncate_utf8(lang, 16).to_string();
                }
                if let Some(country) = data.get_str("countryCode")
                    && !country.is_empty()
                {
                    st.country_code = truncate_utf8(country, 16).to_string();
                }
                if let Some(tz) = data.get("timeZoneOffset").as_i64() {
                    st.timezone_offset = tz;
                }
            }
            let sess = format!("bc-sess-{}-{}", peer_hex(local_peer_id()), next_seq());
            ok_response(build_player_state_data(effective_game, &sess))
        }
        "RESET_EMAIL_PASSWORD"
        | "RESET_EMAIL_PASSWORD_ADVANCED"
        | "RESET_UNIVERSAL_ID_PASSWORD"
        | "RESET_UNIVERSAL_ID_PASSWORD_ADVANCED" => ok_response(Json::obj(vec![])),
        _ => err_response(
            404,
            REASON_NOT_FOUND,
            "unsupported authentication operation",
        ),
    }
}

fn handle_player_state(op: &str, data: &Json, session_id: &str, game_id: &str) -> Json {
    match op {
        "READ" => {
            let effective_game = if game_id.is_empty() {
                lock_ordered(state(), LockLevel::SdkState, "braincloud.auth")
                    .last_game_id
                    .clone()
            } else {
                game_id.to_string()
            };
            ok_response(build_player_state_data(&effective_game, session_id))
        }
        "UPDATE_NAME" | "UPDATE_USER_NAME" => {
            let name = data
                .get_str("playerName")
                .or_else(|| data.get_str("name"))
                .unwrap_or("")
                .trim();
            let clean = truncate_utf8(name, 128).to_string();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
                if !clean.is_empty() {
                    st.player_name = Some(clean.clone());
                }
            }
            ok_response(Json::obj(vec![(
                "playerName",
                Json::str(local_player_name()),
            )]))
        }
        "LOGOUT"
        | "PING"
        | "DELETE_USER"
        | "RESET_USER"
        | "UPDATE_CONTACT_EMAIL"
        | "CLEAR_USER_STATUS"
        | "EXTEND_USER_STATUS"
        | "SET_USER_STATUS" => ok_response(Json::obj(vec![])),
        "GET_USER_STATUS" => ok_response(Json::obj(vec![
            ("statusName", Json::str("")),
            ("additionalSeconds", Json::int(0)),
            ("details", Json::obj(vec![])),
        ])),
        "GET_ATTRIBUTES" => {
            let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
            let pairs: Vec<(String, Json)> = st
                .attributes
                .iter()
                .map(|(k, v)| (k.clone(), Json::str(v)))
                .collect();
            ok_response(Json::obj(vec![("attributes", Json::Obj(pairs))]))
        }
        "UPDATE_ATTRIBUTES" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
            if let Json::Obj(entries) = data.get("attributes") {
                for (k, v) in entries {
                    let key = truncate_utf8(k, 128).to_string();
                    if st.attributes.len() >= MAX_ATTRIBUTES && !st.attributes.contains_key(&key) {
                        break;
                    }
                    let val = match v {
                        Json::Str(s) => truncate_utf8(s, MAX_STRING_LEN).to_string(),
                        other => truncate_utf8(&other.to_string(), MAX_STRING_LEN).to_string(),
                    };
                    st.attributes.insert(key, val);
                }
            }
            ok_response(Json::obj(vec![]))
        }
        "REMOVE_ATTRIBUTES" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
            for item in data.get("attributes").as_arr() {
                if let Some(k) = item.as_str() {
                    st.attributes.remove(k);
                }
            }
            ok_response(Json::obj(vec![]))
        }
        "UPDATE_SUMMARY_FRIEND_DATA" => {
            let summary = data.get("summaryFriendData");
            if summary.to_string().len() <= MAX_SUMMARY_BYTES {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
                st.summary_friend_data = Some(summary.clone());
            }
            ok_response(Json::obj(vec![]))
        }
        "UPDATE_TIMEZONE_OFFSET" => {
            if let Some(tz) = data.get("timeZoneOffset").as_i64() {
                lock_ordered(state(), LockLevel::SdkState, "braincloud.auth").timezone_offset = tz;
            }
            ok_response(Json::obj(vec![]))
        }
        "UPDATE_LANGUAGE_CODE" => {
            if let Some(lang) = data.get_str("languageCode") {
                lock_ordered(state(), LockLevel::SdkState, "braincloud.auth").language_code =
                    truncate_utf8(lang, 16).to_string();
            }
            ok_response(Json::obj(vec![]))
        }
        _ => err_response(404, REASON_NOT_FOUND, "unsupported playerState operation"),
    }
}

fn handle_identity(op: &str, data: &Json) -> Json {
    match op {
        "GET_IDENTITIES" => {
            let pid = local_profile_id();
            let mut pairs = vec![("Universal".to_string(), Json::str(&pid))];
            let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
            for (k, v) in &st.identities {
                if k != "Universal" {
                    pairs.push((k.clone(), Json::str(v)));
                }
            }
            ok_response(Json::obj(vec![("identities", Json::Obj(pairs))]))
        }
        "GET_EXPIRED_IDENTITIES" => ok_response(Json::obj(vec![("identities", Json::obj(vec![]))])),
        "GET_IDENTITY_STATUS" => ok_response(Json::obj(vec![("status", Json::str("VALID"))])),
        "ATTACH" | "ATTACH_NONLOGIN_UNIVERSAL_ID" | "ATTACH_PARENT_WITH_IDENTITY" => {
            let auth_type = data.get_str("authenticationType").unwrap_or("").trim();
            let ext_id = data
                .get_str("externalId")
                .filter(|s| !s.is_empty())
                .map(|s| truncate_utf8(s, 128).to_string())
                .unwrap_or_else(local_profile_id);
            if !auth_type.is_empty() {
                let key = truncate_utf8(auth_type, 64).to_string();
                let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.auth");
                if st.identities.len() < MAX_IDENTITIES || st.identities.contains_key(&key) {
                    st.identities.insert(key, ext_id);
                }
                crate::log!("braincloud: identity.ATTACH type={auth_type}");
            }
            ok_response(Json::obj(vec![]))
        }
        "DETACH" => {
            if let Some(auth_type) = data.get_str("authenticationType") {
                lock_ordered(state(), LockLevel::SdkState, "braincloud.auth")
                    .identities
                    .remove(auth_type.trim());
            }
            ok_response(Json::obj(vec![]))
        }
        "REFRESH_IDENTITY"
        | "MERGE"
        | "UPDATE_UNIVERSAL_ID_LOGIN"
        | "SWITCH_TO_CHILD_PROFILE"
        | "SWITCH_TO_PARENT_PROFILE" => ok_response(Json::obj(vec![])),
        _ => err_response(404, REASON_NOT_FOUND, "unsupported identity operation"),
    }
}

fn handle_rtt_registration(op: &str, session_id: &str, game_id: &str, host: &str) -> Json {
    match op {
        "REQUEST_SYSTEM_CONNECTION" | "REQUEST_CLIENT_CONNECTION" => {
            let clean_host = super::config::normalize_host(host);
            let target_host = if clean_host.is_empty() {
                "api.braincloudservers.com".to_string()
            } else {
                clean_host
            };
            let effective_game = if game_id.is_empty() {
                lock_ordered(state(), LockLevel::SdkState, "braincloud.auth")
                    .last_game_id
                    .clone()
            } else {
                game_id.to_string()
            };
            let profile_id = local_profile_id();
            let cx_id = local_cx_id();
            let ticket = format!("bc-rtt-ticket-{}", next_seq());

            ok_response(Json::obj(vec![
                (
                    "endpoints",
                    Json::Arr(vec![
                        Json::obj(vec![
                            ("protocol", Json::str("ws")),
                            ("host", Json::str(&target_host)),
                            ("port", Json::int(443)),
                            ("ssl", Json::Bool(true)),
                        ]),
                        Json::obj(vec![
                            ("protocol", Json::str("ws")),
                            ("host", Json::str(&target_host)),
                            ("port", Json::int(80)),
                            ("ssl", Json::Bool(false)),
                        ]),
                    ]),
                ),
                (
                    "auth",
                    Json::obj(vec![
                        ("appId", Json::str(&effective_game)),
                        ("profileId", Json::str(&profile_id)),
                        ("sessionId", Json::str(session_id)),
                        ("ticket", Json::str(&ticket)),
                    ]),
                ),
                ("cxId", Json::str(&cx_id)),
            ]))
        }
        _ => err_response(
            404,
            REASON_NOT_FOUND,
            "unsupported rttRegistration operation",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_commerce_billing_s2s_and_admin_paths_and_ops() {
        assert!(is_refused_http_path("/s2sdispatcher"));
        assert!(is_refused_http_path("/S2SDispatcher"));
        assert!(is_refused_http_path("/%732sdispatcher"));
        assert!(is_refused_http_path("/admin/users"));
        assert!(is_refused_http_path("/v1/purchase/verify"));
        assert!(is_refused_http_path("/dispatcherv2/../s2sdispatcher"));
        assert!(is_refused_http_path("/s2sdispatcher#frag"));
        assert!(is_refused_http_path("/\\s2sdispatcher"));
        assert!(is_refused_http_path("/billing;v=1"));
        assert!(is_refused_service_op("custom", "AWARD_VC"));
        assert!(is_refused_service_op("custom", "REFUND_ORDER"));
        assert!(!is_refused_http_path("/dispatcherv2"));
        assert!(!is_refused_http_path("/dispatcherv2?foo=bar"));

        assert!(is_refused_service_op("product", "GET_SALES_INVENTORY"));
        assert!(is_refused_service_op("virtualCurrency", "AWARD_VC"));
        assert!(is_refused_service_op("appStore", "VERIFY_PURCHASE"));
        assert!(is_refused_service_op(
            "itemCatalog",
            "GET_CATALOG_ITEMS_PAGE"
        ));
        assert!(is_refused_service_op("redemptionCode", "REDEEM_CODE"));
        assert!(is_refused_service_op("userItems", "AWARD_USER_ITEM"));
        assert!(is_refused_service_op("userItems", "PURCHASE_USER_ITEM"));
        assert!(!is_refused_service_op("userItems", "GET_USER_ITEMS_PAGE"));
        assert!(!is_refused_service_op("authenticationV2", "AUTHENTICATE"));
        assert!(!is_refused_service_op("lobby", "CREATE_LOBBY"));
    }

    #[test]
    fn authenticate_and_rtt_registration_return_valid_payloads() {
        let auth = handle_message(
            "authenticationV2",
            "AUTHENTICATE",
            &Json::obj(vec![("gameId", Json::str("12345"))]),
            "",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(auth.get("status").as_i64(), Some(200));
        assert!(auth.get("data").get_str("profileId").is_some());
        assert!(auth.get("data").get_str("sessionId").is_some());

        let rtt = handle_message(
            "rttRegistration",
            "REQUEST_SYSTEM_CONNECTION",
            &Json::obj(vec![]),
            "sess-1",
            "12345",
            "api.braincloudservers.com:443",
        );
        assert_eq!(rtt.get("status").as_i64(), Some(200));
        let eps = rtt.get("data").get("endpoints").as_arr();
        assert!(!eps.is_empty());
        assert_eq!(eps[0].get_str("host"), Some("api.braincloudservers.com"));
        assert_eq!(eps[0].get("port").as_i64(), Some(443));

        let client_rtt = handle_message(
            "rttRegistration",
            "REQUEST_CLIENT_CONNECTION",
            &Json::obj(vec![]),
            "sess-2",
            "12345",
            "api.braincloudservers.com:443",
        );
        assert_eq!(client_rtt.get("status").as_i64(), Some(200));
        assert!(!client_rtt.get("data").get("endpoints").as_arr().is_empty());
    }

    #[test]
    fn identity_attach_persists_until_detach() {
        let attach = handle_message(
            "identity",
            "ATTACH",
            &Json::obj(vec![
                ("authenticationType", Json::str("Steam")),
                ("externalId", Json::str("76561198000000001")),
            ]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(attach.get("status").as_i64(), Some(200));

        let list = handle_message(
            "identity",
            "GET_IDENTITIES",
            &Json::obj(vec![]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(list.get("status").as_i64(), Some(200));
        let ids = list.get("data").get("identities");
        assert_eq!(ids.get_str("Steam"), Some("76561198000000001"));
        assert!(ids.get_str("Universal").is_some());

        let detach = handle_message(
            "identity",
            "DETACH",
            &Json::obj(vec![("authenticationType", Json::str("Steam"))]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(detach.get("status").as_i64(), Some(200));

        let list_after = handle_message(
            "identity",
            "GET_IDENTITIES",
            &Json::obj(vec![]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert!(
            list_after
                .get("data")
                .get("identities")
                .get_str("Steam")
                .is_none()
        );
    }

    #[test]
    fn percent_decode_and_truncate_utf8_handle_edge_cases() {
        assert_eq!(percent_decode("hello%20world"), "hello world");
        assert_eq!(percent_decode("%252e%252e"), "..");
        assert_eq!(percent_decode("bad%ZZhex%2"), "bad%ZZhex%2");
        assert_eq!(truncate_utf8("abcdef", 3), "abc");
        // Multi-byte UTF-8 boundary must not split code points or panic.
        assert_eq!(truncate_utf8("aé€", 2), "a");
        assert_eq!(truncate_utf8("aé€", 3), "aé");
        assert_eq!(truncate_utf8("aé€", 5), "aé");
        assert_eq!(truncate_utf8("aé€", 6), "aé€");
    }

    #[test]
    fn player_state_attributes_name_and_locale_roundtrip() {
        let name = handle_message(
            "playerState",
            "UPDATE_NAME",
            &Json::obj(vec![("name", Json::str("LanPlayer"))]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(name.get("status").as_i64(), Some(200));

        let upd_attr = handle_message(
            "playerState",
            "UPDATE_ATTRIBUTES",
            &Json::obj(vec![
                (
                    "attributes",
                    Json::obj(vec![
                        ("rank", Json::str("gold")),
                        ("region", Json::str("lan")),
                    ]),
                ),
                ("wipeExisting", Json::Bool(false)),
            ]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(upd_attr.get("status").as_i64(), Some(200));

        let get_attr = handle_message(
            "playerState",
            "GET_ATTRIBUTES",
            &Json::obj(vec![]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(get_attr.get("status").as_i64(), Some(200));
        assert_eq!(
            get_attr.get("data").get("attributes").get_str("rank"),
            Some("gold")
        );

        let rm_attr = handle_message(
            "playerState",
            "REMOVE_ATTRIBUTES",
            &Json::obj(vec![("attributes", Json::Arr(vec![Json::str("rank")]))]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(rm_attr.get("status").as_i64(), Some(200));

        let after = handle_message(
            "playerState",
            "GET_ATTRIBUTES",
            &Json::obj(vec![]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert!(
            after
                .get("data")
                .get("attributes")
                .get_str("rank")
                .is_none()
        );
        assert_eq!(
            after.get("data").get("attributes").get_str("region"),
            Some("lan")
        );

        let tz = handle_message(
            "playerState",
            "UPDATE_TIMEZONE_OFFSET",
            &Json::obj(vec![("timeZoneOffset", Json::int(-5))]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(tz.get("status").as_i64(), Some(200));

        let lang = handle_message(
            "playerState",
            "UPDATE_LANGUAGE_CODE",
            &Json::obj(vec![("languageCode", Json::str("en"))]),
            "sess-1",
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(lang.get("status").as_i64(), Some(200));
    }
}
