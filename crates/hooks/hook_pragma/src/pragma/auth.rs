//! Pragma Engine authentication, backend info, login queue, session baggage,
//! JSON-RPC envelope formatting, and strict store/payment/entitlement refusals.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{base64url, guid, random_text};
use crate::util::json::Json;
use crate::util::time::unix_now;

/// Default local game shard identifier.
pub const DEFAULT_GAME_SHARD_ID: &str = "00000000-0000-0000-0000-000000000001";
/// Default Pragma player gateway port.
pub const PLAYER_GATEWAY_PORT: u16 = 10000;
/// Default Pragma partner gateway port.
pub const PARTNER_GATEWAY_PORT: u16 = 10100;

/// Token lifetime reported in JWT claims (24 hours).
const TOKEN_TTL_SECS: i64 = 86_400;
/// Maximum display name length accepted from requests.
const MAX_DISPLAY_NAME_LEN: usize = 64;
/// Maximum session baggage entries retained per session.
pub const MAX_BAGGAGE_ENTRIES: usize = 64;
/// Maximum length of a single session baggage key.
pub const MAX_BAGGAGE_KEY_LEN: usize = 128;
/// Maximum length of a single session baggage value.
pub const MAX_BAGGAGE_VAL_LEN: usize = 1024;

/// Refused HTTP path prefixes (`LEGAL.md`).
const REFUSED_HTTP_PREFIXES: &[&str] = &[
    "/v1/order",
    "/v1/payment",
    "/v1/store",
    "/v1/entitlement",
    "/v2/order",
    "/v2/payment",
    "/v2/store",
    "/v2/entitlement",
];

/// Refused normalized path segments (`LEGAL.md`).
const REFUSED_HTTP_SEGMENTS: &[&str] = &[
    "order",
    "orders",
    "payment",
    "payments",
    "store",
    "stores",
    "entitlement",
    "entitlements",
    "purchase",
    "purchases",
    "checkout",
    "billing",
    "receipt",
    "receipts",
];

/// Refused RPC service prefixes (`LEGAL.md`).
const REFUSED_RPC_SERVICES: &[&str] = &[
    "orderrpc",
    "paymentrpc",
    "storerpc",
    "entitlementrpc",
    "purchaserpc",
    "billingrpc",
];

/// Inventory RPC method prefixes permitted as read-only empty views.
/// All other `InventoryRpc.*` calls (purchase/grant/craft/entitlement mutations) are refused.
const ALLOWED_READONLY_INVENTORY_PREFIXES: &[&str] = &[
    "getinventory",
    "getplayerinventory",
    "sync",
    "getcatalog",
    "getlimitedgrant",
];

static SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns the next monotonic Pragma wire envelope `sequenceNumber`.
pub fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Formats a Pragma JSON-RPC response envelope.
pub fn rpc_response(request_id: u64, resp_type: &str, payload: Json) -> String {
    Json::obj(vec![
        ("sequenceNumber", Json::u64(next_seq())),
        (
            "response",
            Json::obj(vec![
                ("requestId", Json::u64(request_id)),
                ("type", Json::str(resp_type)),
                ("payload", payload),
            ]),
        ),
    ])
    .to_string()
}

/// Formats a Pragma JSON-RPC WebSocket push notification envelope.
pub fn rpc_notification(notif_type: &str, payload: Json) -> String {
    Json::obj(vec![
        ("sequenceNumber", Json::u64(next_seq())),
        (
            "notification",
            Json::obj(vec![("type", Json::str(notif_type)), ("payload", payload)]),
        ),
    ])
    .to_string()
}

/// Formats a Pragma JSON-RPC serviceError envelope.
pub fn rpc_error(request_id: u64, status: &str, error: &str) -> String {
    Json::obj(vec![
        ("sequenceNumber", Json::u64(next_seq())),
        (
            "serviceError",
            Json::obj(vec![
                ("requestId", Json::u64(request_id)),
                ("status", Json::str(status)),
                ("error", Json::str(error)),
            ]),
        ),
    ])
    .to_string()
}

/// Extracts `(request_id, rpc_type, payload)` from either a flat Pragma JSON-RPC
/// envelope (`{"requestId", "type", "payload"}`) or a nested envelope
/// (`{"request": {"requestId", "type", "payload"}}`).
pub fn extract_rpc_envelope(envelope: &Json) -> (u64, Option<&str>, &Json) {
    let inner = if envelope.get_str("type").is_some() {
        envelope
    } else if !envelope.get("request").is_null() {
        envelope.get("request")
    } else {
        envelope
    };
    let request_id = inner
        .get("requestId")
        .as_u64()
        .or_else(|| envelope.get("requestId").as_u64())
        .unwrap_or(0);
    let rpc_type = inner.get_str("type");
    let payload = inner.get("payload");
    (request_id, rpc_type, payload)
}

/// Derives the response type name from a request type name (e.g.
/// `AccountRpc.GetAccountV1Request` -> `AccountRpc.GetAccountV1Response`).
pub fn response_type_for(req_type: &str) -> String {
    if let Some(prefix) = req_type.strip_suffix("Request") {
        format!("{prefix}Response")
    } else {
        format!("{req_type}Response")
    }
}

/// Deterministic UUID-formatted Pragma Social ID from a `PeerId`.
pub fn social_id_of(peer: PeerId) -> String {
    guid(&peer.0)
}

/// Deterministic UUID-formatted Pragma Player ID from a `PeerId`.
pub fn player_id_of(peer: PeerId) -> String {
    guid(&peer.0)
}

/// Reverses `social_id_of` / `player_id_of` (accepts hyphenated UUID or 32-char hex).
pub fn peer_from_pragma_id(raw: &str) -> Option<PeerId> {
    let hex_only: String = raw.trim().chars().filter(|c| *c != '-').collect();
    if hex_only.len() != 32 || !hex_only.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex_only[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(PeerId(bytes))
}

/// Deterministic 4-digit discriminator (`"0001"`..`"9999"`) derived from a `PeerId`.
pub fn discriminator_of(peer: PeerId) -> String {
    let v = u16::from_be_bytes([peer.0[14], peer.0[15]]);
    format!("{:04}", (v % 9999) + 1)
}

/// Returns the local player's `(PeerId, pragma_id, display_name, discriminator)`.
pub fn local_identity() -> (PeerId, String, String, String) {
    let (peer, default_name) = if let Some(lan) = crate::net::lan_if_started() {
        (lan.me(), lan.name().to_string())
    } else {
        (PeerId([0x5A; 16]), "Player".to_string())
    };
    let id = social_id_of(peer);
    let disc = discriminator_of(peer);
    let custom_name = lock_ordered(state(), LockLevel::SdkState, "pragma.auth")
        .display_name
        .clone();
    let name = custom_name.unwrap_or_else(|| {
        if default_name.trim().is_empty() {
            format!("Player{disc}")
        } else {
            default_name
        }
    });
    (peer, id, name, disc)
}

/// Percent-decodes a URL path up to 3 passes to defeat double-encoded path obfuscation.
fn percent_decode_path(raw: &str) -> String {
    let mut current = raw.to_string();
    for _ in 0..3 {
        let bytes = current.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        let mut changed = false;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let Ok(s) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(v) = u8::from_str_radix(s, 16)
            {
                out.push(v);
                i += 3;
                changed = true;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        }
        current = String::from_utf8_lossy(&out).into_owned();
        if !changed {
            break;
        }
    }
    current
}

/// Normalizes an HTTP path for security checks: strips query/fragment, decodes `%xx`,
/// replaces backslashes, collapses repeated slashes, and resolves `.` / `..`.
fn normalize_path_for_check(path: &str) -> String {
    let no_q = path.split(['?', '#']).next().unwrap_or(path);
    let decoded = percent_decode_path(no_q)
        .replace('\\', "/")
        .to_ascii_lowercase();
    let mut segs: Vec<&str> = Vec::new();
    for seg in decoded.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                segs.pop();
            }
            other => segs.push(other),
        }
    }
    if segs.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segs.join("/"))
    }
}

/// Whether an HTTP path targets a refused order/payment/store/entitlement endpoint (`LEGAL.md`).
pub fn is_refused_http_path(path: &str) -> bool {
    let norm = normalize_path_for_check(path);
    if REFUSED_HTTP_PREFIXES.iter().any(|p| norm.starts_with(p)) {
        return true;
    }
    norm.split('/')
        .filter(|s| !s.is_empty())
        .any(|seg| REFUSED_HTTP_SEGMENTS.contains(&seg))
}

/// Whether a Pragma RPC `type` targets a refused store/order/payment/inventory-mutation RPC (`LEGAL.md`).
pub fn is_refused_rpc_type(rpc_type: &str) -> bool {
    let trimmed = rpc_type.trim();
    let (service_raw, method_raw) = match trimmed.split_once('.') {
        Some((s, m)) => (s.trim(), m.trim()),
        None => (trimmed, ""),
    };
    let service = service_raw.to_ascii_lowercase();
    let method = method_raw.to_ascii_lowercase();

    if REFUSED_RPC_SERVICES.contains(&service.as_str()) {
        return true;
    }
    if service == "inventoryrpc" {
        if method.is_empty() {
            return true;
        }
        return !ALLOWED_READONLY_INVENTORY_PREFIXES
            .iter()
            .any(|p| method.starts_with(p));
    }
    false
}

/// Builds a structurally valid 3-part HS256 JWT (`header.payload.signature`) for
/// `pragmaGameToken` or `pragmaSocialToken`.
pub fn make_jwt(
    social_id: &str,
    player_id: &str,
    display_name: &str,
    discriminator: &str,
    token_kind: &str,
) -> String {
    let now = unix_now();
    let header = Json::obj(vec![("alg", Json::str("HS256")), ("typ", Json::str("JWT"))]);
    let payload = Json::obj(vec![
        ("sub", Json::str(social_id)),
        ("pragmaSocialId", Json::str(social_id)),
        ("pragmaPlayerId", Json::str(player_id)),
        ("displayName", Json::str(display_name)),
        ("discriminator", Json::str(discriminator)),
        ("gameShardId", Json::str(DEFAULT_GAME_SHARD_ID)),
        ("tokenType", Json::str(token_kind)),
        ("iat", Json::int(now)),
        ("exp", Json::int(now + TOKEN_TTL_SECS)),
    ]);
    let h = base64url(header.to_string().as_bytes());
    let p = base64url(payload.to_string().as_bytes());
    let signing_key = format!("peerparty.pragma.{token_kind}");
    let sig_input = format!("{h}.{p}");
    let sig = base64url(&crate::util::crypto::hmac_sha256(
        signing_key.as_bytes(),
        sig_input.as_bytes(),
    ));
    format!("{h}.{p}.{sig}")
}

#[derive(Default)]
struct AuthState {
    display_name: Option<String>,
    game_token: String,
    social_token: String,
    baggage: BTreeMap<String, String>,
}

fn state() -> &'static Mutex<AuthState> {
    static STATE: OnceLock<Mutex<AuthState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pragma.auth", AuthState::default()))
}

fn clamp_str(raw: &str, max_len: usize) -> String {
    raw.trim().chars().take(max_len).collect()
}

fn display_name_json(name: &str, disc: &str) -> Json {
    Json::obj(vec![
        ("displayName", Json::str(name)),
        ("discriminator", Json::str(disc)),
    ])
}

fn account_payload_json(social_id: &str, player_id: &str, name: &str, disc: &str) -> Json {
    Json::obj(vec![
        ("pragmaSocialId", Json::str(social_id)),
        ("pragmaPlayerId", Json::str(player_id)),
        ("displayName", display_name_json(name, disc)),
        ("idProviderAccounts", Json::Arr(Vec::new())),
        (
            "playerIdentities",
            Json::Arr(vec![Json::obj(vec![
                ("gameShardId", Json::str(DEFAULT_GAME_SHARD_ID)),
                ("pragmaPlayerId", Json::str(player_id)),
            ])]),
        ),
    ])
}

/// Handles `GET /v1/info` returning Pragma `BackendInfo` JSON.
pub fn handle_info(host: &str) -> (u16, String) {
    let clean_host = if host.trim().is_empty() {
        "api.pragma.gg".to_string()
    } else {
        super::config::normalize_host(host)
    };
    let resp = Json::obj(vec![
        ("socialHost", Json::str(&clean_host)),
        ("gameHost", Json::str(&clean_host)),
        ("partnerHost", Json::str(&clean_host)),
        ("protocolType", Json::str("https")),
        ("socialPort", Json::int(i64::from(PLAYER_GATEWAY_PORT))),
        ("gamePort", Json::int(i64::from(PLAYER_GATEWAY_PORT))),
        ("partnerPort", Json::int(i64::from(PARTNER_GATEWAY_PORT))),
        ("gameShardId", Json::str(DEFAULT_GAME_SHARD_ID)),
        (
            "socialBackendUrl",
            Json::str(format!("https://{clean_host}")),
        ),
        ("gameBackendUrl", Json::str(format!("https://{clean_host}"))),
        (
            "idProviders",
            Json::Arr(vec![
                Json::str("UNSAFE"),
                Json::str("STEAM"),
                Json::str("EPIC"),
                Json::str("DISCORD"),
                Json::str("CUSTOM"),
            ]),
        ),
        (
            "publicIdProviders",
            Json::Arr(vec![
                Json::obj(vec![
                    ("id", Json::str("UNSAFE")),
                    ("name", Json::str("UNSAFE")),
                ]),
                Json::obj(vec![
                    ("id", Json::str("STEAM")),
                    ("name", Json::str("STEAM")),
                ]),
            ]),
        ),
    ]);
    (200, resp.to_string())
}

/// Handles `POST /v1/loginqueue/getinqueuev1` and `POST /v1/loginqueue/checkticketv1`.
pub fn handle_login_queue() -> (u16, String) {
    let pass = format!(
        "pp-pragma-lq-{}",
        random_text(24, b"abcdefghijklmnopqrstuvwxyz0123456789")
    );
    let resp = Json::obj(vec![
        ("isAllowedIn", Json::Bool(true)),
        ("loginQueuePassToken", Json::str(pass)),
        ("eta", Json::int(0)),
        ("etaInSeconds", Json::int(0)),
        ("positionInQueue", Json::int(0)),
        ("pollIntervalMs", Json::int(1000)),
    ]);
    (200, resp.to_string())
}

/// Issues or refreshes Pragma game/social JWTs and returns the JSON payload.
pub fn issue_auth_payload(body: Option<&Json>) -> Json {
    if let Some(obj) = body
        && let Some(dn) = obj
            .get_str("displayName")
            .or_else(|| obj.get("displayName").get_str("displayName"))
    {
        let clean = clamp_str(dn, MAX_DISPLAY_NAME_LEN);
        if !clean.is_empty() {
            lock_ordered(state(), LockLevel::SdkState, "pragma.auth").display_name = Some(clean);
        }
    }

    let (peer, social_id, name, disc) = local_identity();
    let player_id = player_id_of(peer);
    let game_tok = make_jwt(&social_id, &player_id, &name, &disc, "game");
    let social_tok = make_jwt(&social_id, &player_id, &name, &disc, "social");

    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.auth");
        st.game_token = game_tok.clone();
        st.social_token = social_tok.clone();
    }

    Json::obj(vec![
        (
            "pragmaTokens",
            Json::obj(vec![
                ("pragmaGameToken", Json::str(&game_tok)),
                ("pragmaSocialToken", Json::str(&social_tok)),
            ]),
        ),
        ("pragmaGameToken", Json::str(game_tok)),
        ("pragmaSocialToken", Json::str(social_tok)),
        ("pragmaSocialId", Json::str(social_id)),
        ("pragmaPlayerId", Json::str(player_id)),
        ("displayName", display_name_json(&name, &disc)),
        ("gameShardId", Json::str(DEFAULT_GAME_SHARD_ID)),
    ])
}

/// Handles `POST /v1/account/authenticateorcreatev2`, `v1`, and `refreshv1`.
pub fn handle_authenticate_http(body: &str) -> (u16, String) {
    let parsed = Json::parse(body);
    (200, issue_auth_payload(parsed.as_ref()).to_string())
}

/// Dispatches `AccountRpc.*`, `PlayerSessionRpc.*`, `PartnerSessionRpc.*`, and `SessionRpc.*`.
pub fn handle_rpc(request_id: u64, rpc_type: &str, payload: &Json) -> (u16, String) {
    let (peer, social_id, name, disc) = local_identity();
    let player_id = player_id_of(peer);
    let resp_type = response_type_for(rpc_type);

    match rpc_type {
        "AccountRpc.AuthenticateOrCreateV2Request"
        | "AccountRpc.AuthenticateOrCreateV1Request"
        | "AccountRpc.AuthenticateV1Request" => (
            200,
            rpc_response(request_id, &resp_type, issue_auth_payload(Some(payload))),
        ),
        "AccountRpc.GetAccountV1Request" | "AccountRpc.ViewAccountV1Request" => {
            let acct = account_payload_json(&social_id, &player_id, &name, &disc);
            let body = Json::obj(vec![("pragmaAccount", acct.clone()), ("account", acct)]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "AccountRpc.GetDisplayNameForPlayerIdV1Request" => {
            let requested = payload
                .get_str("playerId")
                .or_else(|| payload.get_str("pragmaPlayerId"))
                .unwrap_or(&player_id);
            let (found_name, found_disc) = resolve_display_name(requested, &name, &disc);
            let body = Json::obj(vec![
                ("displayName", display_name_json(&found_name, &found_disc)),
                ("playerId", Json::str(requested)),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "AccountRpc.UpdateDisplayNameV1Request" => {
            let requested = payload
                .get_str("displayName")
                .or_else(|| payload.get("displayName").get_str("displayName"))
                .unwrap_or("");
            let clean = clamp_str(requested, MAX_DISPLAY_NAME_LEN);
            let final_name = if clean.is_empty() {
                name
            } else {
                lock_ordered(state(), LockLevel::SdkState, "pragma.auth").display_name =
                    Some(clean.clone());
                clean
            };
            let body = Json::obj(vec![
                ("displayName", display_name_json(&final_name, &disc)),
                ("pragmaSocialId", Json::str(social_id)),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "AccountRpc.GetPublicIdProvidersV1Request" => {
            let body = Json::obj(vec![(
                "idProviders",
                Json::Arr(vec![
                    Json::str("UNSAFE"),
                    Json::str("STEAM"),
                    Json::str("EPIC"),
                    Json::str("DISCORD"),
                ]),
            )]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PlayerSessionRpc.HeartbeatV1Request"
        | "PartnerSessionRpc.HeartbeatV1Request"
        | "SessionRpc.HeartbeatV1Request" => {
            let body = Json::obj(vec![("serverTimeMillis", Json::int(unix_now() * 1000))]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PlayerSessionRpc.UpdateSessionBaggageV1Request"
        | "PartnerSessionRpc.UpdateSessionBaggageV1Request"
        | "SessionRpc.UpdateSessionBaggageV1Request" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.auth");
            for (k, v) in payload.get("baggage").as_obj() {
                let key = clamp_str(k, MAX_BAGGAGE_KEY_LEN);
                if key.is_empty() {
                    continue;
                }
                if st.baggage.len() >= MAX_BAGGAGE_ENTRIES && !st.baggage.contains_key(&key) {
                    break;
                }
                let val_raw = v
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string());
                let val = clamp_str(&val_raw, MAX_BAGGAGE_VAL_LEN);
                st.baggage.insert(key, val);
            }
            for item in payload.get("removeKeys").as_arr() {
                if let Some(k) = item.as_str() {
                    st.baggage.remove(k.trim());
                }
            }
            let pairs: Vec<(String, Json)> = st
                .baggage
                .iter()
                .map(|(k, v)| (k.clone(), Json::str(v)))
                .collect();
            let body = Json::obj(vec![("baggage", Json::Obj(pairs))]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PlayerSessionRpc.RefreshSessionV1Request"
        | "PartnerSessionRpc.RefreshSessionV1Request"
        | "SessionRpc.RefreshSessionV1Request" => (
            200,
            rpc_response(request_id, &resp_type, issue_auth_payload(None)),
        ),
        _ => (
            404,
            rpc_error(
                request_id,
                "ERROR_NOT_FOUND",
                "unsupported pragma auth or session rpc",
            ),
        ),
    }
}

/// Resolves a display name and discriminator for a Pragma ID (local or LAN peer).
pub fn resolve_display_name(
    pragma_id: &str,
    fallback_name: &str,
    fallback_disc: &str,
) -> (String, String) {
    if let Some(target_peer) = peer_from_pragma_id(pragma_id) {
        let target_disc = discriminator_of(target_peer);
        if let Some(lan) = crate::net::lan_if_started() {
            if lan.me() == target_peer {
                return (fallback_name.to_string(), fallback_disc.to_string());
            }
            for (p, pname) in lan.peers() {
                if p == target_peer {
                    let n = if pname.trim().is_empty() {
                        format!("Player{target_disc}")
                    } else {
                        pname
                    };
                    return (n, target_disc);
                }
            }
        }
        return (format!("Player{target_disc}"), target_disc);
    }
    (fallback_name.to_string(), fallback_disc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_and_peer_id_roundtrip() {
        let peer = PeerId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba,
            0xdc, 0xfe,
        ]);
        let sid = social_id_of(peer);
        let pid = player_id_of(peer);
        assert_eq!(sid, "01234567-89ab-cdef-1032-547698badcfe");
        assert_eq!(pid, sid);
        assert_eq!(peer_from_pragma_id(&sid), Some(peer));
        assert_eq!(
            peer_from_pragma_id("0123456789abcdef1032547698badcfe"),
            Some(peer)
        );
        assert_eq!(peer_from_pragma_id("not-a-uuid"), None);
        assert_eq!(discriminator_of(peer).len(), 4);
    }

    #[test]
    fn jwt_has_three_parts_and_valid_claims() {
        let tok = make_jwt("social-1", "player-1", "Alice", "0042", "game");
        let parts: Vec<&str> = tok.split('.').collect();
        assert_eq!(parts.len(), 3);
        let payload_bytes = crate::util::encoding::base64_decode(parts[1]).expect("b64");
        let payload =
            Json::parse(std::str::from_utf8(&payload_bytes).expect("utf8")).expect("json");
        assert_eq!(payload.get_str("pragmaSocialId"), Some("social-1"));
        assert_eq!(payload.get_str("pragmaPlayerId"), Some("player-1"));
        assert_eq!(payload.get_str("displayName"), Some("Alice"));
        assert_eq!(payload.get_str("discriminator"), Some("0042"));
    }

    #[test]
    fn refuses_commerce_http_paths_including_obfuscated() {
        for path in [
            "/v1/order/create",
            "/v1/payment/checkout",
            "/v1/store/catalog",
            "/v1/entitlements/list",
            "/v1/%73%74%6f%72%65/buy",
            "/v1/%2570%2561%2579%256d%2565%256e%2574/confirm",
            "/v1/foo/../order/submit",
            "/v1\\store\\items",
        ] {
            assert!(is_refused_http_path(path), "expected refusal for {path}");
        }
        assert!(!is_refused_http_path("/v1/info"));
        assert!(!is_refused_http_path("/v1/rpc"));
        assert!(!is_refused_http_path("/v1/account/authenticateorcreatev2"));
    }

    #[test]
    fn refuses_commerce_and_inventory_mutation_rpcs() {
        assert!(is_refused_rpc_type("OrderRpc.CreateOrderV1Request"));
        assert!(is_refused_rpc_type("PaymentRpc.CompletePurchaseV1Request"));
        assert!(is_refused_rpc_type("StoreRpc.PurchaseV1Request"));
        assert!(is_refused_rpc_type("EntitlementRpc.FulfillV1Request"));
        assert!(is_refused_rpc_type("PurchaseRpc.CheckoutV1Request"));
        assert!(is_refused_rpc_type("BillingRpc.ChargeV1Request"));
        assert!(is_refused_rpc_type("InventoryRpc.StorePurchaseV4Request"));
        assert!(is_refused_rpc_type(
            "InventoryRpc.GrantItemsPartnerV1Request"
        ));
        assert!(is_refused_rpc_type("InventoryRpc.CraftV1Request"));
        assert!(!is_refused_rpc_type("InventoryRpc.GetInventoryV2Request"));
        assert!(!is_refused_rpc_type("PartyRpc.CreateV1Request"));
    }

    #[test]
    fn login_queue_and_auth_and_baggage_bounds() {
        let (c_lq, b_lq) = handle_login_queue();
        assert_eq!(c_lq, 200);
        let j_lq = Json::parse(&b_lq).expect("json");
        assert_eq!(j_lq.get_bool("isAllowedIn"), Some(true));
        assert_eq!(j_lq.get("positionInQueue").as_i64(), Some(0));

        let (c_auth, b_auth) = handle_authenticate_http(r#"{"displayName":"Tester"}"#);
        assert_eq!(c_auth, 200);
        let j_auth = Json::parse(&b_auth).expect("json");
        assert!(
            j_auth
                .get("pragmaTokens")
                .get_str("pragmaGameToken")
                .is_some_and(|t| t.split('.').count() == 3)
        );
        assert!(
            j_auth
                .get("pragmaTokens")
                .get_str("pragmaSocialToken")
                .is_some_and(|t| t.split('.').count() == 3)
        );

        let mut bag_entries = Vec::new();
        for i in 0..(MAX_BAGGAGE_ENTRIES + 10) {
            bag_entries.push((format!("k{i}"), Json::str("v")));
        }
        let req = Json::obj(vec![("baggage", Json::Obj(bag_entries))]);
        let (c_bag, b_bag) = handle_rpc(7, "PlayerSessionRpc.UpdateSessionBaggageV1Request", &req);
        assert_eq!(c_bag, 200);
        let j_bag = Json::parse(&b_bag).expect("json");
        let bag_obj = j_bag.get("response").get("payload").get("baggage").as_obj();
        assert!(bag_obj.len() <= MAX_BAGGAGE_ENTRIES);
    }
}
