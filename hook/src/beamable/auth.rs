//! Beamable authentication, accounts, sessions, realm defaults, and store refusal.

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::Json;

/// Maximum string length accepted for user-supplied account fields.
const MAX_FIELD_LEN: usize = 256;
/// Maximum number of linked device IDs or third-party associations stored per account.
const MAX_ASSOC: usize = 32;
/// Default token lifetime returned in `TokenResponse` (24 hours).
const TOKEN_EXPIRES_IN_SECS: i64 = 86_400;

/// Path segments that target commerce, payments, IAP, or entitlements and must
/// always be refused with `403` in local play (`LEGAL.md`).
const REFUSED_PATH_PREFIXES: &[&str] = &[
    "/basic/payments/",
    "/basic/commerce/",
    "/object/commerce/",
    "/api/payments/",
    "/api/commerce/",
];

const REFUSED_PATH_SEGMENTS: &[&str] = &[
    "/purchase",
    "/entitlement",
    "/billing",
    "/checkout",
    "/receipt",
    "/subscription",
    "/skus",
    "/sku",
    "/store/",
    "/stores/",
    "/wallet",
    "/coupons",
];

const REFUSED_EXACT_SEGMENTS: &[&str] = &[
    "payments",
    "payment",
    "commerce",
    "store",
    "stores",
    "purchase",
    "purchases",
    "entitlement",
    "entitlements",
    "billing",
    "checkout",
    "receipt",
    "receipts",
    "subscription",
    "subscriptions",
    "sku",
    "skus",
    "wallet",
    "wallets",
    "coupon",
    "coupons",
];

/// Current Unix timestamp in seconds.
pub fn unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Current Unix timestamp in milliseconds.
pub fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Formats a Unix timestamp in seconds as an ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn iso_utc(secs: i64) -> String {
    let s = secs.max(0) as u64;
    let days = s / 86_400;
    let rem = s % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    // Civil date from days since 1970-01-01 (Howard Hinnant algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Deterministically derives a positive Beamable gamerTag (`i64`) from a PeerParty `PeerId`.
pub fn gamer_tag_of(peer: PeerId) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in peer.0 {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // Keep within positive 10-digit range (1_000_000_000 .. 2_073_741_823) for clean JS/JSON/C# i64 round-trips.
    1_000_000_000 + (h & 0x3FFF_FFFF) as i64
}

/// Returns the local player's `(gamer_tag, display_name)`.
pub fn local_identity() -> (i64, String) {
    let (peer, name) = if let Some(lan) = crate::net::lan_if_started() {
        (lan.me(), lan.name().to_string())
    } else {
        (PeerId([0x42; 16]), String::new())
    };
    let tag = gamer_tag_of(peer);
    let display = if name.trim().is_empty() {
        format!("Player{}", tag % 10_000)
    } else {
        name
    };
    (tag, display)
}

/// Finds a PeerParty LAN `PeerId` matching a Beamable gamerTag string or integer.
pub fn peer_from_gamer_tag(tag: i64) -> Option<PeerId> {
    let lan = crate::net::lan_if_started()?;
    lan.peers()
        .into_iter()
        .find_map(|(peer_id, _)| (gamer_tag_of(peer_id) == tag).then_some(peer_id))
}

/// Formats a standard Beamable error JSON body (`ProblemDetails` + legacy `error`/`message`).
pub fn error_json(status: u16, code: &str, detail: &str) -> String {
    Json::obj(vec![
        ("status", Json::int(i64::from(status))),
        ("service", Json::str("beamable-lan")),
        ("error", Json::str(code)),
        ("title", Json::str(code)),
        ("detail", Json::str(detail)),
        ("message", Json::str(detail)),
    ])
    .to_string()
}

/// Whether `path` targets a payment, commerce, store, or entitlement endpoint that
/// must be refused in local play (`403`).
pub fn is_commerce_or_payment_path(path: &str) -> bool {
    let clean = path.split('?').next().unwrap_or(path).to_ascii_lowercase();
    if REFUSED_PATH_PREFIXES.iter().any(|p| clean.starts_with(p)) {
        return true;
    }
    if clean
        .split('/')
        .any(|seg| REFUSED_EXACT_SEGMENTS.contains(&seg))
    {
        return true;
    }
    REFUSED_PATH_SEGMENTS.iter().any(|seg| clean.contains(seg))
}

#[derive(Default)]
struct AuthState {
    access_token: String,
    refresh_token: String,
    email: String,
    alias: String,
    language: String,
    country: String,
    device_ids: BTreeSet<String>,
    third_party: BTreeSet<String>,
    external: Vec<(String, String, String)>,
    tokens: HashMap<String, i64>,
    cid: i64,
    pid: String,
}

fn state() -> &'static Mutex<AuthState> {
    static STATE: OnceLock<Mutex<AuthState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("beamable.auth", AuthState::default()))
}

fn clamp_str(s: &str) -> String {
    s.trim().chars().take(MAX_FIELD_LEN).collect()
}

fn ensure_tokens(st: &mut AuthState, tag: i64) -> (String, String) {
    if st.access_token.is_empty() {
        let sfx = random_text(24, b"abcdefghijklmnopqrstuvwxyz0123456789");
        st.access_token = format!("pp-beam-at-{tag}-{sfx}");
    }
    if st.refresh_token.is_empty() {
        let sfx = random_text(24, b"abcdefghijklmnopqrstuvwxyz0123456789");
        st.refresh_token = format!("pp-beam-rt-{tag}-{sfx}");
    }
    if st.cid == 0 {
        st.cid = 100_000_000;
    }
    if st.pid.is_empty() {
        st.pid = "DE_LAN".to_string();
    }
    st.tokens.insert(st.access_token.clone(), unix_ms());
    (st.access_token.clone(), st.refresh_token.clone())
}

fn parse_scope(scope_header: Option<&str>) -> Option<(i64, String)> {
    let raw = scope_header?.trim();
    let (cid_s, pid_s) = raw.split_once('.')?;
    let cid = cid_s.trim().parse::<i64>().ok()?;
    let pid = clamp_str(pid_s);
    if pid.is_empty() {
        return None;
    }
    Some((cid, pid))
}

fn account_view_json(st: &AuthState, tag: i64, display_name: &str) -> Json {
    let device_ids: Vec<Json> = st.device_ids.iter().map(Json::str).collect();
    let third_party: Vec<Json> = st.third_party.iter().map(Json::str).collect();
    let external: Vec<Json> = st
        .external
        .iter()
        .map(|(svc, uid, ns)| {
            Json::obj(vec![
                ("providerService", Json::str(svc)),
                ("userId", Json::str(uid)),
                ("providerNamespace", Json::str(ns)),
            ])
        })
        .collect();
    let alias = if st.alias.is_empty() {
        display_name
    } else {
        st.alias.as_str()
    };
    let lang = if st.language.is_empty() {
        "en"
    } else {
        st.language.as_str()
    };
    Json::obj(vec![
        ("id", Json::int(tag)),
        ("email", Json::str(&st.email)),
        ("language", Json::str(lang)),
        ("alias", Json::str(alias)),
        ("deviceIds", Json::Arr(device_ids)),
        ("scopes", Json::Arr(vec![Json::str("player")])),
        ("thirdPartyAppAssociations", Json::Arr(third_party)),
        ("external", Json::Arr(external)),
    ])
}

/// Handles `/basic/auth/*` and `/api/auth/*` token issuance and inspection.
pub fn handle_auth(
    method: &str,
    path: &str,
    body: &str,
    scope_header: Option<&str>,
) -> (u16, String) {
    let (tag, default_name) = local_identity();
    let clean = path.split('?').next().unwrap_or(path);
    let parsed = Json::parse(body);

    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.auth");
    if let Some((cid, pid)) = parse_scope(scope_header) {
        st.cid = cid;
        st.pid = pid;
    }
    if st.alias.is_empty() {
        st.alias = clamp_str(&default_name);
    }

    match (method, clean) {
        // Modern Beamable Auth endpoints (/api/auth/tokens/*)
        (
            "POST",
            "/api/auth/tokens/guest"
            | "/api/auth/tokens/password"
            | "/api/auth/tokens/refresh-token"
            | "/api/auth/refresh-token"
            | "/api/auth/server",
        ) => {
            if let Some(obj) = parsed.as_ref() {
                if let Some(email) = obj.get_str("email")
                    && !email.trim().is_empty()
                {
                    st.email = clamp_str(email);
                }
                if let Some(cid) = obj
                    .get_str("customerId")
                    .and_then(|s| s.parse::<i64>().ok())
                {
                    st.cid = cid;
                }
                if let Some(pid) = obj.get_str("realmId")
                    && !pid.trim().is_empty()
                {
                    st.pid = clamp_str(pid);
                }
            }
            let (access, refresh) = ensure_tokens(&mut st, tag);
            let resp = Json::obj(vec![
                ("accessToken", Json::str(access)),
                ("refreshToken", Json::str(refresh)),
            ]);
            (200, resp.to_string())
        }
        // Classic OAuth2-style Beamable token endpoint (/basic/auth/token)
        ("POST", "/basic/auth/token") => {
            if let Some(obj) = parsed.as_ref() {
                if let Some(dev) = obj.get_str("device_id")
                    && !dev.trim().is_empty()
                    && st.device_ids.len() < MAX_ASSOC
                {
                    st.device_ids.insert(clamp_str(dev));
                }
                if let Some(tp) = obj.get_str("third_party")
                    && !tp.trim().is_empty()
                    && st.third_party.len() < MAX_ASSOC
                {
                    st.third_party.insert(clamp_str(tp));
                }
                if let Some(u) = obj.get_str("username")
                    && !u.trim().is_empty()
                {
                    st.email = clamp_str(u);
                }
            }
            let (access, refresh) = ensure_tokens(&mut st, tag);
            let resp = Json::obj(vec![
                ("access_token", Json::str(access)),
                ("refresh_token", Json::str(refresh)),
                ("expires_in", Json::int(TOKEN_EXPIRES_IN_SECS)),
                ("token_type", Json::str("Bearer")),
                ("scopes", Json::Arr(vec![Json::str("player")])),
            ]);
            (200, resp.to_string())
        }
        ("GET", "/basic/auth/token") => {
            let (access, _) = ensure_tokens(&mut st, tag);
            let now = unix_ms();
            let resp = Json::obj(vec![
                ("token", Json::str(access)),
                ("type", Json::str("access")),
                ("cid", Json::int(st.cid)),
                ("pid", Json::str(&st.pid)),
                ("gamerTag", Json::int(tag)),
                ("accountId", Json::int(tag)),
                ("revoked", Json::Bool(false)),
                ("created", Json::int(now)),
                ("expiresMs", Json::int(TOKEN_EXPIRES_IN_SECS * 1000)),
                ("scopes", Json::Arr(vec![Json::str("player")])),
                ("platform", Json::str("pc")),
                ("device", Json::str("desktop")),
            ]);
            (200, resp.to_string())
        }
        ("GET", "/basic/auth/token/list") => {
            let (access, _) = ensure_tokens(&mut st, tag);
            let now = unix_ms();
            let item = Json::obj(vec![
                ("token", Json::str(access)),
                ("type", Json::str("access")),
                ("cid", Json::int(st.cid)),
                ("pid", Json::str(&st.pid)),
                ("gamerTag", Json::int(tag)),
                ("accountId", Json::int(tag)),
                ("revoked", Json::Bool(false)),
                ("created", Json::int(now)),
                ("expiresMs", Json::int(TOKEN_EXPIRES_IN_SECS * 1000)),
            ]);
            (
                200,
                Json::obj(vec![("items", Json::Arr(vec![item]))]).to_string(),
            )
        }
        ("PUT", "/basic/auth/token/revoke") => {
            if let Some(tok) = parsed.as_ref().and_then(|o| o.get_str("token")) {
                st.tokens.remove(tok);
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "auth endpoint not found"),
        ),
    }
}

/// Handles `/basic/accounts/*` and `/object/accounts/{objectId}/*` endpoints.
pub fn handle_accounts(method: &str, path: &str, body: &str) -> (u16, String) {
    let (tag, default_name) = local_identity();
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body);

    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.auth");
    if st.alias.is_empty() {
        st.alias = clamp_str(&default_name);
    }

    if let ["object", "accounts", _, rest @ ..] = segs.as_slice() {
        return match (method, rest) {
            ("GET", [] | ["me"]) => (200, account_view_json(&st, tag, &default_name).to_string()),
            ("PUT", [] | ["me"]) => {
                if let Some(obj) = parsed.as_ref() {
                    if let Some(lang) = obj.get_str("language")
                        && !lang.trim().is_empty()
                    {
                        st.language = clamp_str(lang);
                    }
                    if let Some(country) = obj.get_str("country")
                        && !country.trim().is_empty()
                    {
                        st.country = clamp_str(country);
                    }
                    if let Some(u) = obj.get_str("userName")
                        && !u.trim().is_empty()
                    {
                        st.alias = clamp_str(u);
                    }
                }
                (200, account_view_json(&st, tag, &default_name).to_string())
            }
            ("GET", ["available", ..]) => (
                200,
                Json::obj(vec![("available", Json::Bool(true))]).to_string(),
            ),
            ("GET", ["search" | "find"]) => {
                let mut accounts = vec![account_view_json(&st, tag, &default_name)];
                drop(st);
                if let Some(lan) = crate::net::lan_if_started() {
                    for (peer_id, peer_name) in lan.peers() {
                        let pt = gamer_tag_of(peer_id);
                        if pt != tag {
                            accounts.push(Json::obj(vec![
                                ("id", Json::int(pt)),
                                ("alias", Json::str(&peer_name)),
                                ("deviceIds", Json::Arr(Vec::new())),
                                ("scopes", Json::Arr(vec![Json::str("player")])),
                                ("thirdPartyAppAssociations", Json::Arr(Vec::new())),
                            ]));
                        }
                    }
                }
                (
                    200,
                    Json::obj(vec![("accounts", Json::Arr(accounts))]).to_string(),
                )
            }
            _ => (
                404,
                error_json(404, "ERR_NOT_FOUND", "account endpoint not found"),
            ),
        };
    }

    match (method, clean) {
        ("GET", "/basic/accounts/me") => {
            (200, account_view_json(&st, tag, &default_name).to_string())
        }
        ("PUT", "/basic/accounts/me") => {
            if let Some(obj) = parsed.as_ref() {
                if let Some(lang) = obj.get_str("language")
                    && !lang.trim().is_empty()
                {
                    st.language = clamp_str(lang);
                }
                if let Some(country) = obj.get_str("country")
                    && !country.trim().is_empty()
                {
                    st.country = clamp_str(country);
                }
                if let Some(u) = obj.get_str("userName")
                    && !u.trim().is_empty()
                {
                    st.alias = clamp_str(u);
                }
                if let Some(dev) = obj.get_str("deviceId")
                    && !dev.trim().is_empty()
                    && st.device_ids.len() < MAX_ASSOC
                {
                    st.device_ids.insert(clamp_str(dev));
                }
                if let Some(tp) = obj.get_str("thirdParty")
                    && !tp.trim().is_empty()
                    && st.third_party.len() < MAX_ASSOC
                {
                    st.third_party.insert(clamp_str(tp));
                }
                for ext in obj.get("external").as_arr() {
                    if let (Some(svc), Some(uid)) =
                        (ext.get_str("providerService"), ext.get_str("userId"))
                        && st.external.len() < MAX_ASSOC
                    {
                        let ns = ext.get_str("providerNamespace").unwrap_or("");
                        let entry = (clamp_str(svc), clamp_str(uid), clamp_str(ns));
                        if !st.external.contains(&entry) {
                            st.external.push(entry);
                        }
                    }
                }
            }
            (200, account_view_json(&st, tag, &default_name).to_string())
        }
        ("POST", "/basic/accounts/register" | "/basic/accounts/signup") => {
            if let Some(obj) = parsed.as_ref()
                && let Some(email) = obj.get_str("email")
                && !email.trim().is_empty()
            {
                st.email = clamp_str(email);
            }
            (200, account_view_json(&st, tag, &default_name).to_string())
        }
        ("DELETE", "/basic/accounts/me/device") => {
            if let Some(dev) = parsed.as_ref().and_then(|o| o.get_str("deviceId")) {
                st.device_ids.remove(dev.trim());
            } else {
                st.device_ids.clear();
            }
            (200, account_view_json(&st, tag, &default_name).to_string())
        }
        ("DELETE", "/basic/accounts/me/third-party") => {
            if let Some(tp) = parsed.as_ref().and_then(|o| o.get_str("thirdParty")) {
                st.third_party.remove(tp.trim());
            }
            (200, account_view_json(&st, tag, &default_name).to_string())
        }
        ("POST", "/basic/accounts/external_identity") => {
            if let Some(obj) = parsed.as_ref()
                && let Some(svc) = obj
                    .get_str("provider_service")
                    .or_else(|| obj.get_str("providerService"))
                && !svc.trim().is_empty()
                && st.external.len() < MAX_ASSOC
            {
                let ns = obj
                    .get_str("provider_namespace")
                    .or_else(|| obj.get_str("providerNamespace"))
                    .unwrap_or("");
                let uid = obj
                    .get_str("user_id")
                    .or_else(|| obj.get_str("userId"))
                    .filter(|s| !s.trim().is_empty())
                    .map(clamp_str)
                    .unwrap_or_else(|| tag.to_string());
                let entry = (clamp_str(svc), uid, clamp_str(ns));
                if !st.external.contains(&entry) {
                    st.external.push(entry);
                }
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        ("DELETE", "/basic/accounts/external_identity") => {
            if let Some(obj) = parsed.as_ref() {
                let svc = obj
                    .get_str("provider_service")
                    .or_else(|| obj.get_str("providerService"))
                    .map(clamp_str);
                let uid = obj
                    .get_str("user_id")
                    .or_else(|| obj.get_str("userId"))
                    .map(clamp_str);
                let ns = obj
                    .get_str("provider_namespace")
                    .or_else(|| obj.get_str("providerNamespace"))
                    .map(clamp_str);
                let has_filter = svc.as_deref().is_some_and(|s| !s.is_empty())
                    || uid.as_deref().is_some_and(|s| !s.is_empty())
                    || ns.as_deref().is_some_and(|s| !s.is_empty());
                if has_filter {
                    st.external.retain(|(es, eu, en)| {
                        if let Some(s) = svc.as_deref()
                            && es != s
                        {
                            return true;
                        }
                        if let Some(u) = uid.as_deref()
                            && eu != u
                        {
                            return true;
                        }
                        if let Some(n) = ns.as_deref()
                            && !n.is_empty()
                            && en != n
                        {
                            return true;
                        }
                        false
                    });
                }
            }
            (200, account_view_json(&st, tag, &default_name).to_string())
        }
        (
            "GET",
            "/basic/accounts/available"
            | "/basic/accounts/available/device-id"
            | "/basic/accounts/available/third-party"
            | "/basic/accounts/available/external_identity",
        ) => (
            200,
            Json::obj(vec![("available", Json::Bool(true))]).to_string(),
        ),
        ("GET", "/basic/accounts/search" | "/basic/accounts/find") => {
            let mut accounts = vec![account_view_json(&st, tag, &default_name)];
            drop(st);
            if let Some(lan) = crate::net::lan_if_started() {
                for (peer_id, peer_name) in lan.peers() {
                    let pt = gamer_tag_of(peer_id);
                    if pt != tag {
                        accounts.push(Json::obj(vec![
                            ("id", Json::int(pt)),
                            ("alias", Json::str(&peer_name)),
                            ("deviceIds", Json::Arr(Vec::new())),
                            ("scopes", Json::Arr(vec![Json::str("player")])),
                            ("thirdPartyAppAssociations", Json::Arr(Vec::new())),
                        ]));
                    }
                }
            }
            (
                200,
                Json::obj(vec![("accounts", Json::Arr(accounts))]).to_string(),
            )
        }
        (
            "POST",
            "/basic/accounts/email-update/init"
            | "/basic/accounts/email-update/confirm"
            | "/basic/accounts/password-update/init"
            | "/basic/accounts/password-update/confirm",
        ) => {
            if let Some(email) = parsed.as_ref().and_then(|o| o.get_str("newEmail"))
                && !email.trim().is_empty()
            {
                st.email = clamp_str(email);
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "account endpoint not found"),
        ),
    }
}

/// Handles `/basic/session/*` endpoints.
pub fn handle_session(method: &str, path: &str, _body: &str) -> (u16, String) {
    let (tag, default_name) = local_identity();
    let clean = path.split('?').next().unwrap_or(path);
    let now = unix_secs();

    match (method, clean) {
        ("POST", "/basic/session/" | "/basic/session") => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.auth");
            let alias = if st.alias.is_empty() {
                default_name.clone()
            } else {
                st.alias.clone()
            };
            let email = st.email.clone();
            let lang = if st.language.is_empty() {
                "en".to_string()
            } else {
                st.language.clone()
            };
            let cid = if st.cid == 0 {
                "100000000".to_string()
            } else {
                st.cid.to_string()
            };
            drop(st);

            let user = Json::obj(vec![
                ("id", Json::int(tag)),
                ("gamerTag", Json::int(tag)),
                ("name", Json::str(&alias)),
                ("username", Json::str(&alias)),
                ("firstName", Json::str(&alias)),
                ("lastName", Json::str("")),
                ("email", Json::str(&email)),
                ("cid", Json::str(cid)),
                ("lang", Json::str(lang)),
                ("heartbeat", Json::int(now)),
                ("password", Json::str("")),
            ]);
            let gamer = Json::obj(vec![
                ("tag", Json::int(tag)),
                ("alias", Json::str(&alias)),
                ("added", Json::int(now)),
                ("platform", Json::str("pc")),
                ("trials", Json::Arr(Vec::new())),
                ("user", user),
            ]);
            let resp = Json::obj(vec![("result", Json::str("ok")), ("gamer", gamer)]);
            (200, resp.to_string())
        }
        ("POST", "/basic/session/heartbeat") => {
            let resp = Json::obj(vec![("gt", Json::int(tag)), ("heartbeat", Json::int(now))]);
            (200, resp.to_string())
        }
        ("GET", "/basic/session/status") => (
            200,
            Json::obj(vec![
                ("online", Json::Bool(true)),
                ("gamerTag", Json::int(tag)),
                ("heartbeat", Json::int(now)),
            ])
            .to_string(),
        ),
        ("GET", "/basic/session/history" | "/basic/session/client/history") => (
            200,
            Json::obj(vec![
                ("daysPlayed", Json::int(1)),
                ("payments", Json::Arr(Vec::new())),
                ("sessions", Json::Arr(Vec::new())),
            ])
            .to_string(),
        ),
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "session endpoint not found"),
        ),
    }
}

/// Handles `/basic/realms/client/defaults`, `/basic/realms/config`, and
/// `/api/customers/{cid}/realms/{rid}/client-defaults`.
pub fn handle_realm_defaults(host: &str) -> (u16, String) {
    let clean_host = if host.trim().is_empty() {
        "api.beamable.com".to_string()
    } else {
        super::config::normalize_host(host)
    };
    let ws_uri = format!("wss://{clean_host}/connect");
    let resp = Json::obj(vec![
        (
            "websocketConfig",
            Json::obj(vec![
                ("provider", Json::str("beamable")),
                ("uri", Json::str(ws_uri)),
            ]),
        ),
        (
            "microserviceURI",
            Json::str(format!("https://{clean_host}")),
        ),
        ("portalURI", Json::str(format!("https://{clean_host}"))),
        ("microserviceEcrURI", Json::str("")),
        (
            "storageBrowserURI",
            Json::str(format!("https://{clean_host}")),
        ),
        ("environment", Json::str("lan")),
    ]);
    (200, resp.to_string())
}

/// Handles `/basic/notification/*` endpoints.
pub fn handle_notification(method: &str, path: &str, body: &str) -> (u16, String) {
    let (tag, _) = local_identity();
    let clean = path.split('?').next().unwrap_or(path);
    match (method, clean) {
        ("GET", "/basic/notification/" | "/basic/notification") => {
            let player_ch = format!("player.{tag}");
            let resp = Json::obj(vec![
                ("customChannelPrefix", Json::str("custom.")),
                ("playerForRealmChannel", Json::str(format!("realm.{tag}"))),
                ("authenticationKey", Json::str("pp-beam-notif-key")),
                ("playerChannels", Json::Arr(vec![Json::str(&player_ch)])),
                ("gameGlobalNotificationChannel", Json::str("game.global")),
                ("gameNotificationChannel", Json::str("game.local")),
                ("subscribeKey", Json::str("pp-beam-sub-key")),
                ("playerChannel", Json::str(player_ch)),
            ]);
            (200, resp.to_string())
        }
        (
            "POST",
            "/basic/notification/player"
            | "/basic/notification/custom"
            | "/basic/notification/generic"
            | "/basic/notification/game"
            | "/basic/notification/channel"
            | "/basic/notification/server",
        ) => {
            if let Some(parsed) = Json::parse(body) {
                let ctx = parsed
                    .get_str("context")
                    .or_else(|| parsed.get_str("channel"))
                    .unwrap_or("custom.notification");
                let msg = parsed
                    .get_str("messageFull")
                    .or_else(|| parsed.get_str("payload"))
                    .unwrap_or("{}");
                super::ws::broadcast_notification(ctx, msg);
            }
            (
                200,
                Json::obj(vec![("result", Json::str("ok"))]).to_string(),
            )
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "notification endpoint not found"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_and_basic_token_login_succeed() {
        let (c1, b1) = handle_auth(
            "POST",
            "/api/auth/tokens/guest",
            "{}",
            Some("12345.DE_TEST"),
        );
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("json");
        assert!(
            j1.get_str("accessToken")
                .is_some_and(|t| t.starts_with("pp-beam-at-"))
        );

        let (c2, b2) = handle_auth(
            "POST",
            "/basic/auth/token",
            r#"{"grant_type":"guest","device_id":"dev-1"}"#,
            None,
        );
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("json");
        assert_eq!(j2.get_str("token_type"), Some("Bearer"));
    }

    #[test]
    fn commerce_and_payment_paths_are_refused() {
        assert!(is_commerce_or_payment_path(
            "/basic/payments/steam/purchase/begin"
        ));
        assert!(is_commerce_or_payment_path("/basic/payments"));
        assert!(is_commerce_or_payment_path("/basic/commerce"));
        assert!(is_commerce_or_payment_path("/basic/commerce/catalog"));
        assert!(is_commerce_or_payment_path("/object/commerce/123/purchase"));
        assert!(is_commerce_or_payment_path("/api/store/items"));
        assert!(is_commerce_or_payment_path("/api/store"));
        assert!(is_commerce_or_payment_path("/api/stores"));
        assert!(!is_commerce_or_payment_path("/api/lobbies"));
        assert!(!is_commerce_or_payment_path("/basic/cloudsaving/"));
    }

    #[test]
    fn realm_defaults_advertise_beamable_websocket() {
        let (code, body) = handle_realm_defaults("api.beamable.com:443");
        assert_eq!(code, 200);
        let j = Json::parse(&body).expect("json");
        assert_eq!(
            j.get("websocketConfig").get_str("provider"),
            Some("beamable")
        );
        assert_eq!(
            j.get("websocketConfig").get_str("uri"),
            Some("wss://api.beamable.com/connect")
        );
    }

    #[test]
    fn iso_utc_formats_epoch_and_known_date() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn object_accounts_endpoints_return_account_and_availability() {
        let (c1, b1) = handle_accounts("GET", "/object/accounts/12345/", "");
        assert_eq!(c1, 200);
        assert!(Json::parse(&b1).expect("json").get("id").as_i64().is_some());

        let (c2, b2) = handle_accounts(
            "PUT",
            "/object/accounts/12345/me",
            r#"{"userName":"AuditPlayer","language":"en"}"#,
        );
        assert_eq!(c2, 200);
        assert_eq!(
            Json::parse(&b2).expect("json").get_str("alias"),
            Some("AuditPlayer")
        );

        let (c3, b3) = handle_accounts("GET", "/object/accounts/12345/available/device-id", "");
        assert_eq!(c3, 200);
        assert_eq!(
            Json::parse(&b3).expect("json").get_bool("available"),
            Some(true)
        );
    }

    #[test]
    fn external_identity_attach_and_detach_round_trips() {
        let (c1, b1) = handle_accounts(
            "POST",
            "/basic/accounts/external_identity",
            r#"{"provider_service":"test_service","provider_namespace":"ns1","external_token":"tok"}"#,
        );
        assert_eq!(c1, 200);
        assert_eq!(
            Json::parse(&b1).expect("json").get_str("result"),
            Some("ok")
        );

        let (c2, b2) = handle_accounts("GET", "/basic/accounts/me", "");
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("json");
        assert!(
            j2.get("external")
                .as_arr()
                .iter()
                .any(|e| e.get_str("providerService") == Some("test_service")
                    && e.get_str("providerNamespace") == Some("ns1"))
        );

        let (c3, b3) = handle_accounts(
            "DELETE",
            "/basic/accounts/external_identity",
            r#"{"provider_service":"test_service","provider_namespace":"ns1"}"#,
        );
        assert_eq!(c3, 200);
        let j3 = Json::parse(&b3).expect("json");
        assert!(
            !j3.get("external")
                .as_arr()
                .iter()
                .any(|e| e.get_str("providerService") == Some("test_service"))
        );
    }

    #[test]
    fn external_identity_delete_ignores_empty_filters_and_clamps_long_fields() {
        let long_svc = "s".repeat(MAX_FIELD_LEN + 32);
        let clamped_svc = clamp_str(&long_svc);
        let post_body =
            format!(r#"{{"provider_service":"{long_svc}","provider_namespace":"ns_guard"}}"#);
        let (c1, _) = handle_accounts("POST", "/basic/accounts/external_identity", &post_body);
        assert_eq!(c1, 200);

        for empty_body in ["{}", r#"{"provider_namespace":""}"#] {
            let (cd, bd) =
                handle_accounts("DELETE", "/basic/accounts/external_identity", empty_body);
            assert_eq!(cd, 200);
            let jd = Json::parse(&bd).expect("json");
            assert!(
                jd.get("external")
                    .as_arr()
                    .iter()
                    .any(
                        |e| e.get_str("providerService") == Some(clamped_svc.as_str())
                            && e.get_str("providerNamespace") == Some("ns_guard")
                    )
            );
        }

        let del_body =
            format!(r#"{{"provider_service":"{long_svc}","provider_namespace":"ns_guard"}}"#);
        let (c2, b2) = handle_accounts("DELETE", "/basic/accounts/external_identity", &del_body);
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("json");
        assert!(
            !j2.get("external")
                .as_arr()
                .iter()
                .any(|e| e.get_str("providerService") == Some(clamped_svc.as_str()))
        );
    }
}
