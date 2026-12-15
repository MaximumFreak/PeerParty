//! Account, sign-in, profile, and friends endpoints for Gearbox SHiFT
//! (`account.services.gearboxsoftware.com`).
//!
//! Every player identity derives deterministically from their PeerParty LAN `PeerId`, so
//! every copy on the LAN agrees on every player's SHiFT ID and display name without
//! contacting Gearbox's servers. Tokens handed back are PeerParty's own local strings.

use peerparty_core::PeerId;

use crate::host::Request;
use crate::util::encoding;
use crate::util::json::Json;
use crate::util::time;

use super::Subdomain;

/// How long a locally issued SHiFT session token reports as valid, in seconds.
const TOKEN_TTL: i64 = 21600;
/// Maximum friends returned in a single roster response.
const MAX_FRIENDS: usize = 64;

/// Deterministic non-zero 63-bit SHiFT numeric ID derived from a peer's `PeerId`.
pub fn shift_id_u64(peer: PeerId) -> u64 {
    let raw = u64::from_be_bytes([
        peer.0[0], peer.0[1], peer.0[2], peer.0[3], peer.0[4], peer.0[5], peer.0[6], peer.0[7],
    ]);
    (raw & 0x7fff_ffff_ffff_ffff).max(1)
}

/// Deterministic SHiFT ID formatted as a decimal string.
pub fn shift_id_str(peer: PeerId) -> String {
    shift_id_u64(peer).to_string()
}

/// Deterministic version-4 UUID derived from a peer's `PeerId`.
pub fn shift_uuid(peer: PeerId) -> String {
    let mut b = peer.0;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    encoding::guid(&b)
}

/// Locally issued token string for this peer (never forwarded to external services).
pub fn token_for(peer: PeerId) -> String {
    format!("pp-shift-{}", peer.hex())
}

/// Returns `(PeerId, display_name)` for this copy, falling back cleanly if the LAN engine
/// isn't running yet (such as in standalone unit tests).
pub fn current_identity() -> (PeerId, String) {
    if let Some(lan) = crate::host::net::lan() {
        let name = lan.name();
        let display = if name.trim().is_empty() {
            "Player".to_string()
        } else {
            name.to_string()
        };
        (lan.me(), display)
    } else {
        (PeerId([1; 16]), "Player".to_string())
    }
}

/// Renders one player profile object in common SHiFT and Fellowship field shapes.
pub fn player_json(peer: PeerId, name: &str, online: bool) -> Json {
    let id = shift_id_str(peer);
    let uuid = shift_uuid(peer);
    Json::obj(vec![
        ("id", Json::str(&id)),
        ("friend_id", Json::str(&id)),
        ("shift_id", Json::str(&id)),
        ("shift_service_id", Json::str(&id)),
        ("account_id", Json::str(&id)),
        ("account_uid", Json::str(&id)),
        ("user_id", Json::str(&id)),
        ("linked_service", Json::str("steam")),
        ("linked_service_id", Json::str(&id)),
        ("uuid", Json::str(&uuid)),
        ("name", Json::str(name)),
        ("display_name", Json::str(name)),
        ("username", Json::str(name)),
        ("platform", Json::str("pc")),
        ("service", Json::str("steam")),
        ("groups", Json::Arr(Vec::new())),
        ("online", Json::Bool(online)),
        (
            "status",
            Json::str(if online { "friend" } else { "offline" }),
        ),
    ])
}

/// Handles `account` / `archway` / `monarchy` / `fellowship` / `portunus` / `mercury` /
/// `tribe` / `news` and generic account/friends/profile routes.
pub fn handle(sub: Subdomain, req: &Request, path: &str) -> Option<(&'static str, u16, String)> {
    let lower = path.to_ascii_lowercase();
    let is_account_host = matches!(sub, Subdomain::Account);

    if lower.contains("/logout") || lower.contains("/signout") {
        return Some(("account.logout", 204, String::new()));
    }

    if matches!(sub, Subdomain::News) || lower.starts_with("/api/v2/articles") {
        return Some((
            "news.articles",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("articles", Json::Arr(Vec::new())),
                ("contents", Json::Arr(Vec::new())),
            ])
            .to_string(),
        ));
    }

    if matches!(sub, Subdomain::Tribe) || (lower.ends_with("/players") && lower.starts_with("/v3/"))
    {
        return Some(("tribe.activity", 204, String::new()));
    }

    if matches!(sub, Subdomain::Portunus) || lower.ends_with("/credentials") {
        return Some(("portunus.credentials", 200, portunus_credentials_body()));
    }

    if matches!(sub, Subdomain::Mercury)
        || lower.ends_with("/tokens")
        || lower.ends_with("/actions")
    {
        return Some(("mercury.voice", 200, mercury_voice_body()));
    }

    if lower.contains("/turn/") || lower.ends_with("/turn") {
        return Some((
            "archway.turn",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("urls", Json::Arr(Vec::new())),
                ("credentials", Json::Arr(Vec::new())),
            ])
            .to_string(),
        ));
    }

    if lower.ends_with("/users/nat") || lower.ends_with("/nat") {
        return Some((
            "account.nat",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("nat_type", Json::str("open")),
            ])
            .to_string(),
        ));
    }

    if lower.contains("/eulas") || lower.contains("/agreement") {
        return Some((
            "account.eulas",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("state", Json::str("NO_AGREEMENTS_TO_SIGN")),
                ("eulas", Json::Arr(Vec::new())),
                ("sign_agreements", Json::str("NO_AGREEMENTS_TO_SIGN")),
                ("eula_accepted", Json::Bool(true)),
            ])
            .to_string(),
        ));
    }

    if matches!(sub, Subdomain::Fellowship)
        || lower.contains("/friends")
        || lower.contains("/roster")
        || lower.contains("/relationship")
        || lower.contains("/social")
    {
        return Some(("account.friends", 200, friends_body()));
    }

    if lower.contains("/session_players") {
        return Some(("account.session_players", 200, session_players_body()));
    }

    if lower.ends_with("/users/me/info")
        || lower.ends_with("/users/me")
        || lower.contains("/display_name")
        || lower.contains("/displayname")
        || lower.contains("/profile")
        || lower.ends_with("/me")
        || lower.contains("/me/")
    {
        return Some(("account.profile", 200, profile_body()));
    }

    if lower.contains("/players") || lower.contains("/users") {
        return Some(("account.players", 200, players_body(req)));
    }

    if is_account_host
        || lower.starts_with("/verify")
        || lower.starts_with("/v1/verify")
        || lower.contains("/auth")
        || lower.contains("/login")
        || lower.contains("/signin")
        || lower.contains("/token")
        || lower.contains("/account")
    {
        return Some(("account.auth", 200, auth_body(path)));
    }

    None
}

fn portunus_credentials_body() -> String {
    let (me, _) = current_identity();
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("cert", Json::str("")),
        ("other_hash", Json::str("")),
        ("shared_secret", Json::str(token_for(me))),
    ])
    .to_string()
}

fn mercury_voice_body() -> String {
    let (me, _) = current_identity();
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("token", Json::str(token_for(me))),
        ("success", Json::Bool(true)),
    ])
    .to_string()
}

fn session_players_body() -> String {
    let (me, my_name) = current_identity();
    let mut entries = vec![session_player_json(me, &my_name)];
    if let Some(lan) = crate::host::net::lan() {
        for (p, n) in lan.peers().into_iter().take(MAX_FRIENDS) {
            if lan.knows(p) {
                entries.push(session_player_json(p, &n));
            }
        }
    }
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("session_players", Json::Arr(entries)),
    ])
    .to_string()
}

fn session_player_json(peer: PeerId, name: &str) -> Json {
    let id = shift_id_str(peer);
    let sid = shift_uuid(peer);
    let service_info = Json::obj(vec![
        ("service", Json::str("steam")),
        ("service_id", Json::str(&id)),
        ("display_name", Json::str(name)),
    ]);
    Json::obj(vec![
        ("session_id", Json::str(&sid)),
        ("account_uid", Json::str(&id)),
        ("shift_service_id", Json::str(&id)),
        ("display_name", Json::str(name)),
        ("platform", Json::str("pc")),
        ("service", Json::str("steam")),
        ("service_id", Json::str(&id)),
        ("local_service_info", service_info.clone()),
        ("linked_service_info", service_info.clone()),
        ("shift_service_info", service_info),
    ])
}

fn auth_body(path: &str) -> String {
    let (me, name) = current_identity();
    let id = shift_id_str(me);
    let uuid = shift_uuid(me);
    let token = token_for(me);
    let now = time::unix_now();
    let expires_at = now.saturating_add(TOKEN_TTL);
    let platform = guess_platform(path);
    let req_id = format!("req-{id}");
    let hawk_key = format!("pp-hawk-{}", me.hex());
    let lower = path.to_ascii_lowercase();
    // Archway's `/v1/auth/{title}/{platform}/{service}/{lang}` initiates an async auth job
    // and expects `in_progress: true` + `request_id` so the client advances to `/v1/verify/...`.
    // `/v1/auth/login` (Monarchy) and `/v1/verify/...` complete synchronously.
    let in_progress = lower.starts_with("/v1/auth/") && !lower.starts_with("/v1/auth/login");
    let archway_obj = Json::obj(vec![
        ("state", Json::str("complete")),
        ("in_progress", Json::Bool(in_progress)),
        ("disable_spark", Json::Bool(false)),
        ("timeout", Json::Bool(false)),
        ("has_shift_account", Json::Bool(true)),
        ("is_confirmed", Json::Bool(true)),
        ("account_uid", Json::str(&id)),
        ("display_name", Json::str(&name)),
        ("shift_service_id", Json::str(&id)),
        ("request_id", Json::str(&req_id)),
        ("new_account", Json::Bool(false)),
        ("platforms", Json::Arr(Vec::new())),
        ("entitlements", Json::Arr(Vec::new())),
        ("user_offers", Json::Arr(Vec::new())),
        ("sign_agreements", Json::str("NO_AGREEMENTS_TO_SIGN")),
        ("nat_type", Json::str("open")),
        ("in_queue", Json::Bool(false)),
    ]);
    let shift_obj = Json::obj(vec![
        ("new_account", Json::Bool(false)),
        ("state", Json::str("complete")),
        ("shift_service_id", Json::str(&id)),
        ("display_name", Json::str(&name)),
        ("account_uid", Json::str(&id)),
        ("platforms", Json::Arr(Vec::new())),
        ("entitlements", Json::Arr(Vec::new())),
        ("user_offers", Json::Arr(Vec::new())),
        ("sign_agreements", Json::str("NO_AGREEMENTS_TO_SIGN")),
        ("nat_type", Json::str("open")),
        ("in_queue", Json::Bool(false)),
    ]);
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("success", Json::Bool(true)),
        ("messages", Json::Arr(Vec::new())),
        ("state", Json::str("complete")),
        ("in_progress", Json::Bool(in_progress)),
        ("disable_spark", Json::Bool(false)),
        ("timeout", Json::Bool(false)),
        ("authenticated", Json::Bool(true)),
        ("verified", Json::Bool(true)),
        ("has_shift_account", Json::Bool(true)),
        ("is_confirmed", Json::Bool(true)),
        ("email_confirmed", Json::Bool(true)),
        ("is_provisional", Json::Bool(false)),
        ("new_account", Json::Bool(false)),
        ("banned", Json::Bool(false)),
        ("suspended", Json::Bool(false)),
        ("in_queue", Json::Bool(false)),
        ("nat_type", Json::str("open")),
        ("platforms", Json::Arr(Vec::new())),
        ("entitlements", Json::Arr(Vec::new())),
        ("user_offers", Json::Arr(Vec::new())),
        ("crossplay_enabled", Json::Bool(true)),
        ("eula_accepted", Json::Bool(true)),
        ("request_id", Json::str(&req_id)),
        ("mticket", Json::str(&token)),
        ("token", Json::str(&token)),
        ("access_token", Json::str(&token)),
        ("session_token", Json::str(&token)),
        ("refresh_token", Json::str(&token)),
        ("secret", Json::str(&hawk_key)),
        ("token_type", Json::str("Bearer")),
        ("expires_in", Json::int(TOKEN_TTL)),
        ("expires_at", Json::int(expires_at)),
        ("server_time", Json::int(now)),
        ("id", Json::str(&id)),
        ("shift_id", Json::str(&id)),
        ("shift_service_id", Json::str(&id)),
        ("shift_platform_id", Json::str(&id)),
        ("account_id", Json::str(&id)),
        ("account_uid", Json::str(&id)),
        ("user_id", Json::str(&id)),
        ("service_id", Json::str(&id)),
        ("session_id", Json::str(&uuid)),
        ("uuid", Json::str(&uuid)),
        ("display_name", Json::str(&name)),
        ("username", Json::str(&name)),
        ("platform", Json::str(platform)),
        ("service", Json::str(platform)),
        ("eulas", Json::Arr(Vec::new())),
        ("sign_agreements", Json::str("NO_AGREEMENTS_TO_SIGN")),
        ("archway", archway_obj),
        ("shift", shift_obj),
        ("account", player_json(me, &name, true)),
        ("user", player_json(me, &name, true)),
    ])
    .to_string()
}

fn profile_body() -> String {
    let (me, name) = current_identity();
    let mut fields = match player_json(me, &name, true) {
        Json::Obj(pairs) => pairs,
        _ => Vec::new(),
    };
    fields.push(("status".into(), Json::str("ok")));
    fields.push(("crossplay_enabled".into(), Json::Bool(true)));
    fields.push(("eula_accepted".into(), Json::Bool(true)));
    Json::Obj(fields).to_string()
}

fn friends_body() -> String {
    let friends = live_peers_json();
    let count = friends.len() as i64;
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("count", Json::int(count)),
        ("page", Json::int(1)),
        ("page_size", Json::int(100)),
        ("friends", Json::Arr(friends.clone())),
        ("roster", Json::Arr(friends.clone())),
        ("relationships", Json::Arr(friends)),
        ("pending", Json::Arr(Vec::new())),
        ("blocked", Json::Arr(Vec::new())),
    ])
    .to_string()
}

fn players_body(req: &Request) -> String {
    let (me, my_name) = current_identity();
    let mut all = vec![(me, my_name)];
    if let Some(lan) = crate::host::net::lan() {
        for (p, n) in lan.peers().into_iter().take(MAX_FRIENDS) {
            if lan.knows(p) {
                all.push((p, n));
            }
        }
    }
    let mut id_filters: Vec<String> = Vec::new();
    let mut text_filter: Option<String> = None;
    if let Some(v) = std::str::from_utf8(&req.body).ok().and_then(Json::parse) {
        let qobj = v.get("query");
        text_filter = qobj
            .get("display_name")
            .as_str()
            .or_else(|| qobj.get("username").as_str())
            .or_else(|| v.get("display_name").as_str())
            .or_else(|| qobj.as_str())
            .or_else(|| v.get("username").as_str())
            .map(|q| q.trim().to_ascii_lowercase())
            .filter(|q| !q.is_empty());
        for src in [qobj, &v] {
            if let Some(sid) = src.get("service_id").as_str() {
                let s = sid.trim();
                if !s.is_empty() && id_filters.len() < MAX_FRIENDS {
                    id_filters.push(s.to_string());
                }
            }
            for item in src.get("service_ids").as_arr().iter().take(MAX_FRIENDS) {
                if id_filters.len() >= MAX_FRIENDS {
                    break;
                }
                if let Some(sid) = item.as_str() {
                    let s = sid.trim();
                    if !s.is_empty() {
                        id_filters.push(s.to_string());
                    }
                }
            }
        }
    }

    let list: Vec<Json> = all
        .into_iter()
        .filter(|(p, n)| {
            let sid = shift_id_str(*p);
            let id_ok = id_filters.is_empty() || id_filters.contains(&sid);
            let text_ok = match &text_filter {
                Some(q) => n.to_ascii_lowercase().contains(q) || sid == *q,
                None => true,
            };
            id_ok && text_ok
        })
        .map(|(p, n)| player_json(p, &n, true))
        .collect();
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("players", Json::Arr(list.clone())),
        ("users", Json::Arr(list)),
    ])
    .to_string()
}

fn live_peers_json() -> Vec<Json> {
    let Some(lan) = crate::host::net::lan() else {
        return Vec::new();
    };
    lan.peers()
        .into_iter()
        .filter(|(p, _)| lan.knows(*p))
        .take(MAX_FRIENDS)
        .map(|(p, n)| player_json(p, &n, true))
        .collect()
}

fn guess_platform(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.contains("/epic") {
        "epic"
    } else if lower.contains("/steam") {
        "steam"
    } else if lower.contains("/xbox") || lower.contains("/gdk") {
        "xbox"
    } else {
        "pc"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_ids_are_deterministic_and_nonzero() {
        let zero = PeerId([0; 16]);
        assert_eq!(shift_id_u64(zero), 1);
        let a = PeerId([0x12; 16]);
        let b = PeerId([0x34; 16]);
        assert_ne!(shift_id_u64(a), shift_id_u64(b));
        assert_eq!(shift_id_str(a), shift_id_str(a));
        assert_eq!(shift_uuid(a).len(), 36);
        assert!(token_for(a).starts_with("pp-shift-"));
    }

    #[test]
    fn account_auth_and_friends_return_valid_json() {
        let req = Request {
            method: "POST".into(),
            path: "/verify/testtitle/pc/steam/int/".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let (label, status, body) =
            handle(Subdomain::Account, &req, &req.path).expect("auth handled");
        assert_eq!(label, "account.auth");
        assert_eq!(status, 200);
        let v = Json::parse(&body).expect("json");
        assert_eq!(v.get("authenticated").as_bool(), Some(true));
        assert_eq!(v.get("success").as_bool(), Some(true));
        assert_eq!(v.get("archway").get("in_progress").as_bool(), Some(false));
        assert_eq!(v.get("platform").as_str(), Some("steam"));
        assert!(
            v.get("token")
                .as_str()
                .is_some_and(|t| t.starts_with("pp-shift-"))
        );

        let auth_req = Request {
            method: "POST".into(),
            path: "/v1/auth/testtitle/pc/steam/en?player_region=us&license_type=full".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let (alabel, astatus, abody) = handle(
            Subdomain::Account,
            &auth_req,
            "/v1/auth/testtitle/pc/steam/en",
        )
        .expect("archway auth handled");
        assert_eq!(alabel, "account.auth");
        assert_eq!(astatus, 200);
        let av = Json::parse(&abody).expect("json");
        assert_eq!(av.get("archway").get("in_progress").as_bool(), Some(true));

        let (flabel, fstatus, fbody) =
            handle(Subdomain::Fellowship, &req, "/v1/fellowship/friends/fetch")
                .expect("friends handled");
        assert_eq!(flabel, "account.friends");
        assert_eq!(fstatus, 200);
        let fv = Json::parse(&fbody).expect("json");
        assert_eq!(fv.get("status").as_str(), Some("ok"));
        assert_eq!(fv.get("page").as_i64(), Some(1));
    }

    #[test]
    fn auth_includes_required_verify_fields_and_nat_route() {
        let req = Request {
            method: "GET".into(),
            path: "/v1/verify/testtitle/pc/steam/en/req-1".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let (_, status, body) =
            handle(Subdomain::Account, &req, &req.path).expect("verify handled");
        assert_eq!(status, 200);
        let v = Json::parse(&body).expect("json");
        assert_eq!(
            v.get("sign_agreements").as_str(),
            Some("NO_AGREEMENTS_TO_SIGN")
        );
        assert_eq!(v.get("nat_type").as_str(), Some("open"));
        assert_eq!(v.get("in_queue").as_bool(), Some(false));
        assert!(v.get("platforms").as_arr().is_empty());
        assert!(v.get("entitlements").as_arr().is_empty());
        assert!(v.get("user_offers").as_arr().is_empty());

        let nat_req = Request {
            method: "PUT".into(),
            path: "/v1/users/nat".into(),
            headers: Vec::new(),
            body: br#"{"nat_type":"open"}"#.to_vec(),
        };
        let (label, nstatus, nbody) =
            handle(Subdomain::Account, &nat_req, &nat_req.path).expect("nat handled");
        assert_eq!(label, "account.nat");
        assert_eq!(nstatus, 200);
        assert_eq!(
            Json::parse(&nbody).unwrap().get("nat_type").as_str(),
            Some("open")
        );
    }

    #[test]
    fn users_search_filters_nested_query_service_ids_and_display_name() {
        let (me, _) = current_identity();
        let my_id = shift_id_str(me);

        let match_req = Request {
            method: "POST".into(),
            path: "/v1/users/search".into(),
            headers: Vec::new(),
            body: format!(
                r#"{{"query":{{"email":"","display_name":"","service_id":"","service_ids":["{my_id}"]}}}}"#
            )
            .into_bytes(),
        };
        let (label, status, body) =
            handle(Subdomain::Account, &match_req, &match_req.path).expect("search handled");
        assert_eq!(label, "account.players");
        assert_eq!(status, 200);
        let v = Json::parse(&body).expect("json");
        assert_eq!(v.get("users").as_arr().len(), 1);
        assert_eq!(
            v.get("users").as_arr()[0].get("shift_service_id").as_str(),
            Some(my_id.as_str())
        );

        let miss_req = Request {
            method: "POST".into(),
            path: "/v1/users/search".into(),
            headers: Vec::new(),
            body: br#"{"query":{"email":"","display_name":"","service_id":"","service_ids":["9999999999"]}}"#
                .to_vec(),
        };
        let (_, _, miss_body) =
            handle(Subdomain::Account, &miss_req, &miss_req.path).expect("search handled");
        assert!(
            Json::parse(&miss_body)
                .unwrap()
                .get("users")
                .as_arr()
                .is_empty()
        );
    }
}
