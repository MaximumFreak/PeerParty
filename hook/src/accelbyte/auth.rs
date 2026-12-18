//! AccelByte IAM v3/v4 OAuth authentication, user profiles, basic time/profile,
//! legal compliance stubs, and strict store/IAP refusal.

use std::collections::HashMap;
use std::sync::OnceLock;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::https::Request;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{base64url, hex};
use crate::util::json::Json;
use crate::util::time::{now_iso, unix_now};

/// Token lifetime reported in OAuth responses (24 hours).
const ACCESS_TTL_SECS: i64 = 86_400;
/// Refresh token lifetime (30 days).
const REFRESH_TTL_SECS: i64 = 30 * 86_400;
/// Maximum display name / namespace string length accepted from a request.
const MAX_FIELD_LEN: usize = 128;

struct ProfileState {
    display_name: Option<String>,
    namespace: String,
    avatar_url: String,
    language: String,
    timezone: String,
    country: String,
}

impl Default for ProfileState {
    fn default() -> Self {
        Self {
            display_name: None,
            namespace: "peerparty".to_string(),
            avatar_url: String::new(),
            language: "en".to_string(),
            timezone: "UTC".to_string(),
            country: "US".to_string(),
        }
    }
}

fn profile() -> &'static Mutex<ProfileState> {
    static STATE: OnceLock<Mutex<ProfileState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("accelbyte.profile", ProfileState::default()))
}

/// Deterministic 32-character lowercase hex AccelByte user ID from a `PeerId`.
pub fn peer_user_id(peer: PeerId) -> String {
    hex(&peer.0)
}

/// Reverses `peer_user_id` (also accepts hyphenated UUIDs).
pub fn peer_from_user_id(raw: &str) -> Option<PeerId> {
    let hex_only: String = raw.chars().filter(|c| *c != '-').collect();
    if hex_only.len() != 32 || !hex_only.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex_only[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(PeerId(bytes))
}

/// Returns `(user_id, display_name)` for the local PeerParty player.
pub fn local_identity() -> (String, String) {
    let (peer, default_name) = if let Some(lan) = crate::net::lan() {
        (lan.me(), lan.name().to_string())
    } else {
        (PeerId([0xAB; 16]), "Player".to_string())
    };
    let uid = peer_user_id(peer);
    let custom = lock_ordered(profile(), LockLevel::SdkState, "accelbyte.profile")
        .display_name
        .clone();
    let name = custom.unwrap_or(default_name);
    (uid, name)
}

/// Current active AccelByte namespace (defaults to `"peerparty"` until seen in a request).
pub fn active_namespace() -> String {
    lock_ordered(profile(), LockLevel::SdkState, "accelbyte.profile")
        .namespace
        .clone()
}

/// Records the namespace observed in an incoming AccelByte URL path or OAuth request.
pub fn note_namespace(ns: &str) {
    let ns = ns.trim();
    if ns.is_empty() || ns.len() > MAX_FIELD_LEN {
        return;
    }
    let mut p = lock_ordered(profile(), LockLevel::SdkState, "accelbyte.profile");
    if p.namespace != ns {
        p.namespace = ns.to_string();
    }
}

/// Percent-decodes a URL path segment or query value.
pub fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(s) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(s, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Splits `/path?query` into `(path, query_pairs)`.
pub fn split_path_query(raw: &str) -> (&str, Vec<(String, String)>) {
    let (path, qs) = match raw.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw, ""),
    };
    (path, parse_form(qs))
}

/// Parses `application/x-www-form-urlencoded` or query-string pairs.
pub fn parse_form(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let k = percent_decode(&k.replace('+', " "));
        let v = percent_decode(&v.replace('+', " "));
        out.push((k, v));
    }
    out
}

/// First value for `key` in a parsed form/query list.
pub fn form_get<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// Extracts a request's form or JSON string field by key.
fn req_field(req: &Request, form: &[(String, String)], key: &str) -> Option<String> {
    if let Some(v) = form_get(form, key)
        && !v.is_empty()
    {
        return Some(v.to_string());
    }
    if let Ok(body) = std::str::from_utf8(&req.body)
        && let Some(json) = Json::parse(body)
        && let Some(v) = json.get_str(key)
        && !v.is_empty()
    {
        return Some(v.to_string());
    }
    None
}

/// Builds a structurally valid local JWT (`header.payload.signature`).
pub fn make_jwt(user_id: &str, display_name: &str, namespace: &str, ttl: i64) -> String {
    let now = unix_now();
    let header = Json::obj(vec![("alg", Json::str("HS256")), ("typ", Json::str("JWT"))]);
    let payload = Json::obj(vec![
        ("sub", Json::str(user_id)),
        ("display_name", Json::str(display_name)),
        ("namespace", Json::str(namespace)),
        ("client_id", Json::str("peerparty-local")),
        (
            "scope",
            Json::str("commerce account social publishing analytics"),
        ),
        ("jflgs", Json::int(7)),
        ("iat", Json::int(now)),
        ("exp", Json::int(now + ttl)),
    ]);
    let h = base64url(header.to_string().as_bytes());
    let p = base64url(payload.to_string().as_bytes());
    let sig_input = format!("peerparty.accelbyte.{h}.{p}");
    let sig = base64url(&crate::util::crypto::sha256(sig_input.as_bytes()));
    format!("{h}.{p}.{sig}")
}

/// Strict 403 Forbidden refusal for all store, entitlement, IAP, wallet, order, and
/// payment endpoints (`LEGAL.md`).
pub fn refuse_iap(path: &str) -> (u16, String) {
    crate::log!("accelbyte: refused store/IAP endpoint {path}");
    let body = Json::obj(vec![
        ("errorCode", Json::int(20013)),
        (
            "errorMessage",
            Json::str("store, entitlement, and purchase endpoints are disabled in local play"),
        ),
        ("error", Json::str("forbidden")),
        (
            "error_description",
            Json::str("store, entitlement, and purchase endpoints are disabled in local play"),
        ),
    ]);
    (403, body.to_string())
}

/// `POST /iam/v3/oauth/token`, `/iam/v3/oauth/platforms/{platformId}/token`,
/// `/iam/v3/oauth/headless/token`, and `/iam/v4/oauth/...`.
pub fn oauth_token(
    req: &Request,
    query: &[(String, String)],
    platform_hint: Option<&str>,
) -> (u16, String) {
    let body_form = std::str::from_utf8(&req.body)
        .map(parse_form)
        .unwrap_or_default();
    let mut combined = body_form;
    combined.extend(query.iter().cloned());

    let ns = req_field(req, &combined, "namespace")
        .or_else(|| {
            req.header("x-ab-namespace")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(active_namespace);
    note_namespace(&ns);

    let grant_type = req_field(req, &combined, "grant_type").unwrap_or_default();
    let platform_id = platform_hint
        .map(str::to_string)
        .or_else(|| req_field(req, &combined, "platform_id"))
        .unwrap_or_default();

    let (user_id, display_name) = local_identity();
    let access_token = make_jwt(&user_id, &display_name, &ns, ACCESS_TTL_SECS);
    let refresh_token = make_jwt(&user_id, &display_name, &ns, REFRESH_TTL_SECS);

    let is_client_creds = grant_type.eq_ignore_ascii_case("client_credentials")
        || grant_type
            .eq_ignore_ascii_case("urn:ietf:params:oauth:grant-type:extend_client_credentials");

    let mut fields = vec![
        ("access_token", Json::str(&access_token)),
        ("token_type", Json::str("Bearer")),
        ("expires_in", Json::int(ACCESS_TTL_SECS)),
        ("refresh_token", Json::str(&refresh_token)),
        ("refresh_expires_in", Json::int(REFRESH_TTL_SECS)),
        ("namespace", Json::str(&ns)),
        (
            "scope",
            Json::str("commerce account social publishing analytics"),
        ),
        ("permissions", Json::Arr(vec![])),
        ("roles", Json::Arr(vec![])),
        ("namespace_roles", Json::Arr(vec![])),
        ("bans", Json::Arr(vec![])),
        ("is_comply", Json::Bool(true)),
        ("jflgs", Json::int(7)),
    ];
    if !is_client_creds {
        fields.push(("user_id", Json::str(&user_id)));
        fields.push(("display_name", Json::str(&display_name)));
        fields.push(("unique_display_name", Json::str(&display_name)));
        if !platform_id.is_empty() {
            fields.push(("platform_id", Json::str(&platform_id)));
            fields.push(("platform_user_id", Json::str(&user_id)));
        }
    }

    (200, Json::obj(fields).to_string())
}

/// Builds an AccelByte IAM user JSON object for `(user_id, display_name, namespace)`.
pub fn user_json(user_id: &str, display_name: &str, namespace: &str) -> Json {
    let now = now_iso();
    let (avatar_url, country) = {
        let p = lock_ordered(profile(), LockLevel::SdkState, "accelbyte.profile");
        (p.avatar_url.clone(), p.country.clone())
    };
    Json::obj(vec![
        ("userId", Json::str(user_id)),
        ("namespace", Json::str(namespace)),
        ("displayName", Json::str(display_name)),
        ("uniqueDisplayName", Json::str(display_name)),
        ("userName", Json::str(display_name)),
        ("avatarUrl", Json::str(&avatar_url)),
        ("country", Json::str(&country)),
        ("authType", Json::str("EMAILPASSWD")),
        ("emailVerified", Json::Bool(true)),
        ("enabled", Json::Bool(true)),
        ("createdAt", Json::str(&now)),
        ("lastDateOfBirthChangedTime", Json::str(&now)),
        ("bans", Json::Arr(vec![])),
        ("roles", Json::Arr(vec![])),
    ])
}

/// `GET /iam/v3/public/namespaces/{ns}/users/me` and `/iam/v4/.../users/me`.
pub fn get_me(ns: &str) -> (u16, String) {
    note_namespace(ns);
    let (uid, name) = local_identity();
    (200, user_json(&uid, &name, ns).to_string())
}

/// `PUT/PATCH /iam/v3/public/namespaces/{ns}/users/me` and `/iam/v4/...`.
pub fn update_me(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    if let Ok(body) = std::str::from_utf8(&req.body)
        && let Some(json) = Json::parse(body)
    {
        let mut p = lock_ordered(profile(), LockLevel::SdkState, "accelbyte.profile");
        if let Some(dn) = json
            .get_str("displayName")
            .or_else(|| json.get_str("uniqueDisplayName"))
            .or_else(|| json.get_str("userName"))
        {
            let dn = dn.trim();
            if !dn.is_empty() && dn.len() <= MAX_FIELD_LEN {
                p.display_name = Some(dn.to_string());
            }
        }
        if let Some(av) = json.get_str("avatarUrl")
            && av.len() <= 512
        {
            p.avatar_url = av.to_string();
        }
        if let Some(c) = json.get_str("country")
            && c.len() <= 16
        {
            p.country = c.to_string();
        }
    }
    get_me(ns)
}

/// Resolves a user ID (local or LAN peer) to `(user_id, display_name)`.
pub fn resolve_user(uid: &str) -> (String, String) {
    let (me_id, me_name) = local_identity();
    if uid.eq_ignore_ascii_case(&me_id) || uid == "me" {
        return (me_id, me_name);
    }
    if let Some(peer) = peer_from_user_id(uid)
        && let Some(lan) = crate::net::lan()
        && let Some(name) = lan.peer_name(peer)
    {
        return (peer_user_id(peer), name);
    }
    let short: String = uid.chars().take(8).collect();
    (uid.to_string(), format!("Player-{short}"))
}

/// `GET /iam/v3/public/namespaces/{ns}/users/{userId}`.
pub fn get_user(ns: &str, uid: &str) -> (u16, String) {
    note_namespace(ns);
    let (id, name) = resolve_user(uid);
    (200, user_json(&id, &name, ns).to_string())
}

/// `POST /iam/v3/public/namespaces/{ns}/users/bulk/basic`.
pub fn bulk_basic_users(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    let mut ids = Vec::new();
    if let Ok(body) = std::str::from_utf8(&req.body)
        && let Some(json) = Json::parse(body)
    {
        for item in json.get("userIds").as_arr() {
            if ids.len() >= 100 {
                break;
            }
            if let Some(id) = item.as_str() {
                ids.push(id.to_string());
            }
        }
    }
    let data: Vec<Json> = ids
        .into_iter()
        .map(|uid| {
            let (id, name) = resolve_user(&uid);
            Json::obj(vec![
                ("userId", Json::str(&id)),
                ("displayName", Json::str(&name)),
                ("publicId", Json::str(&id)),
                ("namespace", Json::str(ns)),
            ])
        })
        .collect();
    (200, Json::obj(vec![("data", Json::Arr(data))]).to_string())
}

/// `GET /iam/v3/location/country`.
pub fn location_country() -> (u16, String) {
    let country = lock_ordered(profile(), LockLevel::SdkState, "accelbyte.profile")
        .country
        .clone();
    (
        200,
        Json::obj(vec![
            ("countryCode", Json::str(&country)),
            ("countryName", Json::str("Local")),
        ])
        .to_string(),
    )
}

/// `GET /basic/v1/public/misc/time` and `/iam/v3/public/misc/currenttime`.
pub fn server_time() -> (u16, String) {
    let now = now_iso();
    (
        200,
        Json::obj(vec![
            ("currentTime", Json::str(&now)),
            ("currentTimeMillis", Json::int(unix_now() * 1000)),
        ])
        .to_string(),
    )
}

/// `GET/POST/PUT/PATCH /basic/v1/public/namespaces/{ns}/users/me/profiles`.
pub fn basic_profile(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    if matches!(req.method.as_str(), "POST" | "PUT" | "PATCH")
        && let Ok(body) = std::str::from_utf8(&req.body)
        && let Some(json) = Json::parse(body)
    {
        let mut p = lock_ordered(profile(), LockLevel::SdkState, "accelbyte.profile");
        if let Some(lang) = json.get_str("language")
            && lang.len() <= 32
        {
            p.language = lang.to_string();
        }
        if let Some(tz) = json.get_str("timeZone")
            && tz.len() <= 64
        {
            p.timezone = tz.to_string();
        }
        if let Some(av) = json
            .get_str("avatarLargeUrl")
            .or_else(|| json.get_str("avatarUrl"))
            && av.len() <= 512
        {
            p.avatar_url = av.to_string();
        }
    }
    let (uid, name) = local_identity();
    let (language, timezone, avatar_url) = {
        let p = lock_ordered(profile(), LockLevel::SdkState, "accelbyte.profile");
        (p.language.clone(), p.timezone.clone(), p.avatar_url.clone())
    };
    let body = Json::obj(vec![
        ("userId", Json::str(&uid)),
        ("namespace", Json::str(ns)),
        ("firstName", Json::str(&name)),
        ("lastName", Json::str("")),
        ("language", Json::str(&language)),
        ("timeZone", Json::str(&timezone)),
        ("avatarSmallUrl", Json::str(&avatar_url)),
        ("avatarUrl", Json::str(&avatar_url)),
        ("avatarLargeUrl", Json::str(&avatar_url)),
        ("status", Json::str("ACTIVE")),
        ("customAttributes", Json::obj(vec![])),
    ]);
    let status = if req.method == "POST" { 201 } else { 200 };
    (status, body.to_string())
}

/// `GET /basic/v1/public/namespaces/{ns}/profiles/public?userIds=...`.
pub fn public_profiles(ns: &str, query: &[(String, String)]) -> (u16, String) {
    note_namespace(ns);
    let mut seen = HashMap::new();
    let mut out = Vec::new();
    if let Some(raw) = form_get(query, "userIds") {
        for uid in raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(100)
        {
            if seen.insert(uid.to_ascii_lowercase(), ()).is_some() {
                continue;
            }
            let (id, name) = resolve_user(uid);
            out.push(Json::obj(vec![
                ("userId", Json::str(&id)),
                ("namespace", Json::str(ns)),
                ("publicId", Json::str(&id)),
                ("firstName", Json::str(&name)),
                ("timeZone", Json::str("UTC")),
                ("customAttributes", Json::obj(vec![])),
            ]));
        }
    }
    (200, Json::Arr(out).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_user_id_round_trips() {
        let p = PeerId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ]);
        let uid = peer_user_id(p);
        assert_eq!(uid, "0123456789abcdeffedcba9876543210");
        assert_eq!(peer_from_user_id(&uid), Some(p));
        assert_eq!(
            peer_from_user_id("01234567-89ab-cdef-fedc-ba9876543210"),
            Some(p)
        );
        assert_eq!(peer_from_user_id("not-hex"), None);
        // 32-byte multi-byte UTF-8 input must not panic on byte-index slicing.
        let non_ascii_32b = format!("a{}b", "é".repeat(15));
        assert_eq!(non_ascii_32b.len(), 32);
        assert_eq!(peer_from_user_id(&non_ascii_32b), None);
    }

    #[test]
    fn oauth_token_issues_valid_three_part_jwt() {
        let req = Request {
            method: "POST".into(),
            path: "/iam/v3/oauth/platforms/steam/token".into(),
            headers: vec![],
            body: b"namespace=demo-game&platform_token=abc".to_vec(),
        };
        let (code, body) = oauth_token(&req, &[], Some("steam"));
        assert_eq!(code, 200);
        let j = Json::parse(&body).unwrap();
        let tok = j.get_str("access_token").unwrap();
        assert_eq!(tok.split('.').count(), 3);
        assert_eq!(j.get_str("namespace"), Some("demo-game"));
        assert_eq!(j.get_str("platform_id"), Some("steam"));
        assert_eq!(j.get("is_comply").as_bool(), Some(true));
    }

    #[test]
    fn refuse_iap_returns_403() {
        let (code, body) = refuse_iap("/platform/public/namespaces/ns/users/me/entitlements");
        assert_eq!(code, 403);
        let j = Json::parse(&body).unwrap();
        assert_eq!(j.get("errorCode").as_i64(), Some(20013));
    }
}
