//! Nakama authentication, JWT session minting, account/profile, users, friends, and IAP refusal.

use std::collections::HashMap;
use std::sync::OnceLock;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::https::Request;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::crypto::{hmac_sha256, random_bytes};
use crate::util::encoding::{base64url, hex};
use crate::util::json::Json;
use crate::util::time::{now_iso, unix_now};

const MAX_FIELD_LEN: usize = 512;
const MAX_METADATA_LEN: usize = 16 * 1024;
const TOKEN_TTL_SECS: i64 = 24 * 60 * 60;
const REFRESH_TTL_SECS: i64 = 7 * 24 * 60 * 60;

/// Local player profile mutable through `PUT /v2/account` and `/v2/account/link/*`.
#[derive(Clone, Debug)]
struct LocalProfile {
    username: String,
    display_name: String,
    avatar_url: String,
    lang_tag: String,
    location: String,
    timezone: String,
    metadata: String,
    custom_id: String,
    email: String,
    devices: Vec<String>,
    create_time: String,
    update_time: String,
}

struct AuthState {
    signing_key: [u8; 32],
    profile: Mutex<Option<LocalProfile>>,
    /// Peers the local user explicitly added/blocked in-session (state: 0 friend, 3 blocked).
    friend_overrides: Mutex<HashMap<String, i32>>,
}

impl AuthState {
    fn new() -> Self {
        let mut key = [0u8; 32];
        let rnd = random_bytes(32);
        let n = rnd.len().min(32);
        key[..n].copy_from_slice(&rnd[..n]);
        Self {
            signing_key: key,
            profile: Mutex::new("nakama.profile", None),
            friend_overrides: Mutex::new("nakama.friends", HashMap::new()),
        }
    }
}

fn state() -> &'static AuthState {
    static STATE: OnceLock<AuthState> = OnceLock::new();
    STATE.get_or_init(AuthState::new)
}

fn clamp_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// Decodes a `%XX` / `+` URL-encoded component.
pub fn url_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Splits a request target into `(path, query_pairs)`.
pub fn split_path_query(target: &str) -> (&str, Vec<(String, String)>) {
    let (path, qs) = target.split_once('?').unwrap_or((target, ""));
    let mut pairs = Vec::new();
    for part in qs.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        pairs.push((url_decode(k), url_decode(v)));
    }
    (path, pairs)
}

pub fn query_one<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

pub fn query_all<'a>(pairs: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    pairs
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}

/// Current local player's `(user_id_uuid, default_username)`.
pub fn local_identity() -> (String, String) {
    if let Some(lan) = crate::net::lan() {
        (super::peer_uuid(lan.me()), lan.name().to_string())
    } else {
        (super::peer_uuid(PeerId([0x11; 16])), "Player".to_string())
    }
}

fn ensure_profile(default_name: &str) -> LocalProfile {
    let mut guard = lock_ordered(&state().profile, LockLevel::SdkState, "nakama.profile");
    if let Some(p) = guard.as_ref() {
        return p.clone();
    }
    let now = now_iso();
    let prof = LocalProfile {
        username: clamp_str(default_name, MAX_FIELD_LEN),
        display_name: clamp_str(default_name, MAX_FIELD_LEN),
        avatar_url: String::new(),
        lang_tag: "en".to_string(),
        location: String::new(),
        timezone: String::new(),
        metadata: "{}".to_string(),
        custom_id: String::new(),
        email: String::new(),
        devices: Vec::new(),
        create_time: now.clone(),
        update_time: now,
    };
    *guard = Some(prof.clone());
    prof
}

/// Returns the local player's current Nakama username.
pub fn local_username() -> String {
    let (_, default_name) = local_identity();
    ensure_profile(&default_name).username
}

/// Mints an HS256 JWT with Nakama's standard payload claims (`uid`, `usn`, `exp`, `iat`, `vrs`).
pub fn mint_jwt(uid: &str, username: &str, ttl_secs: i64) -> String {
    let iat = unix_now();
    let exp = iat.saturating_add(ttl_secs);
    let header = r#"{"alg":"HS256","typ":"JWT"}"#;
    let payload = Json::obj(vec![
        ("uid", Json::str(uid)),
        ("usn", Json::str(username)),
        ("exp", Json::int(exp)),
        ("iat", Json::int(iat)),
        ("vrs", Json::obj(vec![])),
    ])
    .to_string();
    let signing_input = format!(
        "{}.{}",
        base64url(header.as_bytes()),
        base64url(payload.as_bytes())
    );
    let sig = hmac_sha256(&state().signing_key, signing_input.as_bytes());
    format!("{signing_input}.{}", base64url(&sig))
}

fn user_json(
    uid: &str,
    username: &str,
    display_name: &str,
    online: bool,
    prof: Option<&LocalProfile>,
) -> Json {
    let now = now_iso();
    let (avatar, lang, loc, tz, meta, created, updated) = match prof {
        Some(p) => (
            p.avatar_url.as_str(),
            p.lang_tag.as_str(),
            p.location.as_str(),
            p.timezone.as_str(),
            p.metadata.as_str(),
            p.create_time.as_str(),
            p.update_time.as_str(),
        ),
        None => ("", "en", "", "", "{}", now.as_str(), now.as_str()),
    };
    Json::obj(vec![
        ("id", Json::str(uid)),
        ("username", Json::str(username)),
        ("display_name", Json::str(display_name)),
        ("avatar_url", Json::str(avatar)),
        ("lang_tag", Json::str(lang)),
        ("location", Json::str(loc)),
        ("timezone", Json::str(tz)),
        ("metadata", Json::str(meta)),
        ("online", Json::Bool(online)),
        ("edge_count", Json::int(0)),
        ("create_time", Json::str(created)),
        ("update_time", Json::str(updated)),
    ])
}

/// `POST /v2/account/authenticate*` — authenticates locally as this copy's PeerParty player.
pub fn authenticate(req: &Request, query: &[(String, String)]) -> (u16, String) {
    let (uid, default_name) = local_identity();
    let body = Json::parse(&String::from_utf8_lossy(&req.body));
    let requested_username = query_one(query, "username")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut prof = ensure_profile(&default_name);
    {
        let mut guard = lock_ordered(&state().profile, LockLevel::SdkState, "nakama.profile");
        let p = guard.get_or_insert_with(|| prof.clone());
        if let Some(u) = requested_username {
            p.username = clamp_str(u, MAX_FIELD_LEN);
        }
        if let Some(ref j) = body {
            if let Some(id) = j.get_str("id").filter(|s| !s.is_empty()) {
                let id_s = clamp_str(id, MAX_FIELD_LEN);
                if req.path.contains("/device") {
                    if !p.devices.contains(&id_s) && p.devices.len() < 16 {
                        p.devices.push(id_s);
                    }
                } else if req.path.contains("/custom") {
                    p.custom_id = id_s;
                }
            }
            if let Some(email) = j.get_str("email").filter(|s| !s.is_empty()) {
                p.email = clamp_str(email, MAX_FIELD_LEN);
            }
        }
        p.update_time = now_iso();
        prof = p.clone();
    }

    let token = mint_jwt(&uid, &prof.username, TOKEN_TTL_SECS);
    let refresh_token = mint_jwt(&uid, &prof.username, REFRESH_TTL_SECS);
    let out = Json::obj(vec![
        ("created", Json::Bool(false)),
        ("token", Json::str(token)),
        ("refresh_token", Json::str(refresh_token)),
    ]);
    (200, out.to_string())
}

/// `POST /v2/account/session/refresh`
pub fn refresh_session() -> (u16, String) {
    let (uid, default_name) = local_identity();
    let prof = ensure_profile(&default_name);
    let token = mint_jwt(&uid, &prof.username, TOKEN_TTL_SECS);
    let refresh_token = mint_jwt(&uid, &prof.username, REFRESH_TTL_SECS);
    let out = Json::obj(vec![
        ("created", Json::Bool(false)),
        ("token", Json::str(token)),
        ("refresh_token", Json::str(refresh_token)),
    ]);
    (200, out.to_string())
}

/// `GET /v2/account`
pub fn get_account() -> (u16, String) {
    let (uid, default_name) = local_identity();
    let prof = ensure_profile(&default_name);
    let devices: Vec<Json> = prof
        .devices
        .iter()
        .map(|id| Json::obj(vec![("id", Json::str(id)), ("vars", Json::obj(vec![]))]))
        .collect();
    let out = Json::obj(vec![
        (
            "user",
            user_json(&uid, &prof.username, &prof.display_name, true, Some(&prof)),
        ),
        ("wallet", Json::str("{}")),
        ("email", Json::str(&prof.email)),
        ("devices", Json::Arr(devices)),
        ("custom_id", Json::str(&prof.custom_id)),
        ("verify_time", Json::str(&prof.create_time)),
    ]);
    (200, out.to_string())
}

/// `PUT /v2/account`
pub fn update_account(req: &Request) -> (u16, String) {
    let (_, default_name) = local_identity();
    let _ = ensure_profile(&default_name);
    if let Some(j) = Json::parse(&String::from_utf8_lossy(&req.body)) {
        let mut guard = lock_ordered(&state().profile, LockLevel::SdkState, "nakama.profile");
        if let Some(p) = guard.as_mut() {
            if let Some(v) = j.get_str("username").filter(|s| !s.is_empty()) {
                p.username = clamp_str(v, MAX_FIELD_LEN);
            }
            if let Some(v) = j.get_str("display_name") {
                p.display_name = clamp_str(v, MAX_FIELD_LEN);
            }
            if let Some(v) = j.get_str("avatar_url") {
                p.avatar_url = clamp_str(v, MAX_FIELD_LEN);
            }
            if let Some(v) = j.get_str("lang_tag") {
                p.lang_tag = clamp_str(v, 64);
            }
            if let Some(v) = j.get_str("location") {
                p.location = clamp_str(v, MAX_FIELD_LEN);
            }
            if let Some(v) = j.get_str("timezone") {
                p.timezone = clamp_str(v, 128);
            }
            if let Some(v) = j.get_str("metadata") {
                p.metadata = clamp_str(v, MAX_METADATA_LEN);
            }
            p.update_time = now_iso();
        }
    }
    (200, "{}".to_string())
}

/// `GET /v2/user?ids=...&usernames=...`
pub fn get_users(query: &[(String, String)]) -> (u16, String) {
    let ids = query_all(query, "ids");
    let usernames = query_all(query, "usernames");
    let (my_uid, default_name) = local_identity();
    let prof = ensure_profile(&default_name);

    let mut users = Vec::new();
    let matches_me = ids.iter().any(|i| i.eq_ignore_ascii_case(&my_uid))
        || usernames
            .iter()
            .any(|u| u.eq_ignore_ascii_case(&prof.username));
    if matches_me || (ids.is_empty() && usernames.is_empty()) {
        users.push(user_json(
            &my_uid,
            &prof.username,
            &prof.display_name,
            true,
            Some(&prof),
        ));
    }

    if let Some(lan) = crate::net::lan() {
        for (peer, name) in lan.peers() {
            let pid = super::peer_uuid(peer);
            let want = ids.iter().any(|i| i.eq_ignore_ascii_case(&pid))
                || usernames.iter().any(|u| u.eq_ignore_ascii_case(&name));
            if want {
                users.push(user_json(&pid, &name, &name, true, None));
            }
        }
    }

    (
        200,
        Json::obj(vec![("users", Json::Arr(users))]).to_string(),
    )
}

/// `GET /v2/friend` — lists connected LAN peers as mutual friends (`state: 0`).
pub fn list_friends(query: &[(String, String)]) -> (u16, String) {
    let filter_state = query_one(query, "state").and_then(|s| s.parse::<i32>().ok());
    let overrides = lock_ordered(
        &state().friend_overrides,
        LockLevel::SdkState,
        "nakama.friends",
    );
    let now = now_iso();
    let mut friends = Vec::new();
    if let Some(lan) = crate::net::lan() {
        for (peer, name) in lan.peers() {
            let pid = super::peer_uuid(peer);
            let st = overrides.get(&pid).copied().unwrap_or(0);
            if filter_state.is_some_and(|want| want != st) {
                continue;
            }
            friends.push(Json::obj(vec![
                ("user", user_json(&pid, &name, &name, true, None)),
                ("state", Json::int(i64::from(st))),
                ("update_time", Json::str(&now)),
            ]));
        }
    }
    let out = Json::obj(vec![
        ("friends", Json::Arr(friends)),
        ("cursor", Json::str("")),
    ]);
    (200, out.to_string())
}

/// `POST /v2/friend`, `POST /v2/friend/block`, `DELETE /v2/friend`
pub fn mutate_friends(query: &[(String, String)], new_state: Option<i32>) -> (u16, String) {
    let ids = query_all(query, "ids");
    let mut overrides = lock_ordered(
        &state().friend_overrides,
        LockLevel::SdkState,
        "nakama.friends",
    );
    for id in ids {
        let id_lc = id.to_ascii_lowercase();
        if overrides.len() >= 256 && !overrides.contains_key(&id_lc) {
            break;
        }
        match new_state {
            Some(st) => {
                overrides.insert(id_lc, st);
            }
            None => {
                overrides.remove(&id_lc);
            }
        }
    }
    (200, "{}".to_string())
}

/// Refuses all IAP / receipt validation / subscription endpoints (`LEGAL.md`).
pub fn refuse_iap(path: &str) -> (u16, String) {
    crate::log!("nakama: refused store/IAP endpoint {path}");
    let body = Json::obj(vec![
        ("code", Json::int(7)),
        (
            "message",
            Json::str("In-app purchase validation is unavailable in PeerParty LAN mode"),
        ),
    ]);
    (403, body.to_string())
}

/// Computes a deterministic short SHA-256 hex digest (used for storage version tags).
pub fn version_hash(data: &[u8]) -> String {
    let digest = crate::util::crypto::sha256(data);
    hex(&digest[..16])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::encoding::base64_decode;

    #[test]
    fn jwt_contains_standard_nakama_claims() {
        let uid = "11111111-1111-1111-1111-111111111111";
        let tok = mint_jwt(uid, "Alice", 3600);
        let parts: Vec<&str> = tok.split('.').collect();
        assert_eq!(parts.len(), 3);
        let payload_bytes = base64_decode(parts[1]).expect("valid base64url payload");
        let payload = Json::parse(&String::from_utf8_lossy(&payload_bytes)).expect("json payload");
        assert_eq!(payload.get_str("uid"), Some(uid));
        assert_eq!(payload.get_str("usn"), Some("Alice"));
        assert!(
            payload.get("exp").as_i64().unwrap_or(0) > payload.get("iat").as_i64().unwrap_or(0)
        );
        assert!(!payload.get("vrs").is_null());
    }

    #[test]
    fn url_query_parsing_and_iap_refusal() {
        let (path, pairs) = split_path_query("/v2/user?ids=a&ids=b%20c&usernames=foo+bar");
        assert_eq!(path, "/v2/user");
        assert_eq!(query_all(&pairs, "ids"), ["a", "b c"]);
        assert_eq!(query_one(&pairs, "usernames"), Some("foo bar"));

        let (status, body) = refuse_iap("/v2/iap/purchase/steam");
        assert_eq!(status, 403);
        let j = Json::parse(&body).expect("json error");
        assert_eq!(j.get("code").as_i64(), Some(7));
    }
}
