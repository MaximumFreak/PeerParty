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

/// Renders one player profile object in common SHiFT field shapes.
pub fn player_json(peer: PeerId, name: &str, online: bool) -> Json {
    let id = shift_id_str(peer);
    let uuid = shift_uuid(peer);
    Json::obj(vec![
        ("id", Json::str(&id)),
        ("shift_id", Json::str(&id)),
        ("account_id", Json::str(&id)),
        ("user_id", Json::str(&id)),
        ("uuid", Json::str(&uuid)),
        ("display_name", Json::str(name)),
        ("username", Json::str(name)),
        ("platform", Json::str("pc")),
        ("service", Json::str("steam")),
        ("online", Json::Bool(online)),
        (
            "status",
            Json::str(if online { "online" } else { "offline" }),
        ),
    ])
}

/// Handles `account.services.gearboxsoftware.com` and account/friends/profile routes.
pub fn handle(sub: Subdomain, req: &Request, path: &str) -> Option<(&'static str, u16, String)> {
    let lower = path.to_ascii_lowercase();
    let is_account_host = matches!(sub, Subdomain::Account);

    if lower.contains("/logout") || lower.contains("/signout") {
        return Some(("account.logout", 204, String::new()));
    }

    if lower.contains("/friends")
        || lower.contains("/roster")
        || lower.contains("/relationship")
        || lower.contains("/social")
    {
        return Some(("account.friends", 200, friends_body()));
    }

    if lower.contains("/players") || lower.contains("/users") {
        return Some(("account.players", 200, players_body(req)));
    }

    if lower.contains("/display_name")
        || lower.contains("/displayname")
        || lower.contains("/profile")
        || lower.ends_with("/me")
        || lower.contains("/me/")
    {
        return Some(("account.profile", 200, profile_body()));
    }

    if is_account_host
        || lower.starts_with("/verify")
        || lower.contains("/auth")
        || lower.contains("/login")
        || lower.contains("/signin")
        || lower.contains("/token")
        || lower.contains("/account")
        || lower.contains("/eula")
        || lower.contains("/agreement")
    {
        return Some(("account.auth", 200, auth_body(path)));
    }

    None
}

fn auth_body(path: &str) -> String {
    let (me, name) = current_identity();
    let id = shift_id_str(me);
    let uuid = shift_uuid(me);
    let token = token_for(me);
    let now = time::unix_now();
    let expires_at = now.saturating_add(TOKEN_TTL);
    let platform = guess_platform(path);
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("authenticated", Json::Bool(true)),
        ("verified", Json::Bool(true)),
        ("crossplay_enabled", Json::Bool(true)),
        ("eula_accepted", Json::Bool(true)),
        ("token", Json::str(&token)),
        ("access_token", Json::str(&token)),
        ("session_token", Json::str(&token)),
        ("refresh_token", Json::str(&token)),
        ("token_type", Json::str("Bearer")),
        ("expires_in", Json::int(TOKEN_TTL)),
        ("expires_at", Json::int(expires_at)),
        ("server_time", Json::int(now)),
        ("id", Json::str(&id)),
        ("shift_id", Json::str(&id)),
        ("account_id", Json::str(&id)),
        ("user_id", Json::str(&id)),
        ("uuid", Json::str(&uuid)),
        ("display_name", Json::str(&name)),
        ("username", Json::str(&name)),
        ("platform", Json::str(platform)),
        ("account", player_json(me, &name, true)),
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
    let filter = std::str::from_utf8(&req.body)
        .ok()
        .and_then(Json::parse)
        .and_then(|v| {
            v.get("display_name")
                .as_str()
                .or_else(|| v.get("query").as_str())
                .or_else(|| v.get("username").as_str())
                .map(|q| q.trim().to_ascii_lowercase())
        })
        .filter(|q| !q.is_empty());

    let list: Vec<Json> = all
        .into_iter()
        .filter(|(p, n)| match &filter {
            Some(q) => n.to_ascii_lowercase().contains(q) || shift_id_str(*p) == *q,
            None => true,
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
        assert_eq!(v.get("platform").as_str(), Some("steam"));
        assert!(
            v.get("token")
                .as_str()
                .is_some_and(|t| t.starts_with("pp-shift-"))
        );

        let (flabel, fstatus, fbody) =
            handle(Subdomain::Account, &req, "/v2/friends").expect("friends handled");
        assert_eq!(flabel, "account.friends");
        assert_eq!(fstatus, 200);
        let fv = Json::parse(&fbody).expect("json");
        assert_eq!(fv.get("status").as_str(), Some("ok"));
    }
}
