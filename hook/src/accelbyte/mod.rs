//! AccelByte Gaming Services (AGS) local LAN stand-in.
//!
//! Answers AccelByte's HTTPS REST APIs (IAM v3/v4 OAuth, Basic time/profile, Legal
//! compliance, Session v1 game sessions & parties, Match2 v1 match tickets, CloudSave v1,
//! Friends/Presence, Social stats, Achievements/Leaderboards/Telemetry) and Lobby
//! WebSocket (`/lobby/`) over PeerParty's local HTTPS/WSS server. Sessions, parties,
//! matchmaking, chat, and P2P signaling run over PeerParty's LAN engine; CloudSave
//! persists per-player on disk; store/IAP/entitlement/wallet/order endpoints are strictly
//! refused (`LEGAL.md`).

pub(crate) mod auth;
pub(crate) mod config;
pub(crate) mod lobby_ws;
pub(crate) mod session;
pub(crate) mod storage;

use crate::config::HookConfig;
use crate::https::{HttpsService, Request};
use crate::net::dns::DnsService;
use crate::util::json::Json;

/// PeerParty LAN lobby namespaces for AccelByte game sessions, parties, and matchmaking.
pub const GAME_SESSION_NS: &str = "accelbyte.session";
pub const PARTY_NS: &str = "accelbyte.party";
pub const MM_NS: &str = "accelbyte.mm";

/// PeerParty LAN P2P channel socket names for AccelByte realtime traffic.
pub const CHAT_SOCK: &str = "accelbyte:chat";
pub const SIG_SOCK: &str = "accelbyte:sig";
pub const NOTIF_SOCK: &str = "accelbyte:notif";

/// Wildcard SANs covering AGS Public Cloud (`*.prod.gamingservices.accelbyte.io`),
/// dev/stage/private-cloud subdomains, plus any custom hosts from config/env.
fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "*.accelbyte.io",
        "*.gamingservices.accelbyte.io",
        "*.prod.gamingservices.accelbyte.io",
        "*.dev.gamingservices.accelbyte.io",
        "*.stage.gamingservices.accelbyte.io",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// AccelByte REST & Lobby WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: HttpsService = HttpsService {
    name: "accelbyte",
    cert_names,
    is_host: config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(lobby_ws::serve_tls),
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for AccelByte cloud and configured private-cloud hosts.
pub static DNS: DnsService = DnsService {
    layer: "accelbyte",
    is_host: config::is_host,
    redirect,
};

/// Whether the AccelByte stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("accelbyte")
        || crate::config::modes::official("accelbyte")
    {
        return false;
    }
    match HookConfig::global().sdk.accelbyte {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Redirects AccelByte hosts to PeerParty's local loopback HTTPS/WSS server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("accelbyte")
        || crate::config::modes::official("accelbyte")
        || HookConfig::global().sdk.accelbyte == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    lobby_ws::ensure_pump();
    Some(ip.to_string())
}

/// Returns true for store, entitlement, wallet, order, payment, IAP, inventory, and
/// season-pass endpoints that must be refused in local play (`LEGAL.md`).
///
/// Normalizes percent-encoding, case, and duplicate slashes so variants like
/// `//platform/...`, `/Platform/...`, or `/%70latform/...` cannot bypass refusal.
fn is_store_or_iap_path(path: &str) -> bool {
    let norm_segs: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| auth::percent_decode(s).to_ascii_lowercase())
        .collect();
    if matches!(
        norm_segs.first().map(String::as_str),
        Some("platform" | "ecommerce" | "seasonpass" | "inventory" | "payment" | "payments")
    ) {
        return true;
    }
    norm_segs.iter().any(|seg| {
        matches!(
            seg.as_str(),
            "entitlement"
                | "entitlements"
                | "order"
                | "orders"
                | "wallet"
                | "wallets"
                | "payment"
                | "payments"
                | "iap"
                | "fulfillment"
                | "fulfillments"
                | "subscription"
                | "subscriptions"
                | "dlc"
                | "checkout"
                | "purchase"
                | "purchases"
                | "receipt"
                | "receipts"
                | "redeem"
        )
    })
}

/// Dispatches AccelByte Gaming Services REST API requests.
pub fn handle(req: &Request) -> (u16, String) {
    let (path, query) = auth::split_path_query(&req.path);
    let method = req.method.as_str();
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    // 1. Strict refusal on all store/IAP/entitlement/wallet/order/payment routes (LEGAL.md).
    if is_store_or_iap_path(path) {
        return auth::refuse_iap(path);
    }

    // 2. IAM v3 / v4 OAuth & User Identity
    if segs.first() == Some(&"iam") {
        return handle_iam(method, &segs, req, &query);
    }

    // 3. Basic (server time & user profiles)
    if segs.first() == Some(&"basic") {
        return handle_basic(method, &segs, req, &query);
    }

    // 4. Legal / Agreements (report compliant so LAN play is never blocked)
    if segs.first() == Some(&"agreement") {
        return match method {
            "GET" => (200, "[]".to_string()),
            "POST" => (201, "{}".to_string()),
            _ => (200, "{}".to_string()),
        };
    }

    // 5. Session v1 (Game Sessions & Parties)
    if segs.first() == Some(&"session") {
        return handle_session(method, &segs, req);
    }

    // 6. Match2 v1 (Matchmaking Tickets)
    if segs.first() == Some(&"match2") {
        return handle_match2(method, &segs, req);
    }

    // 7. CloudSave v1 (Player & Game Records)
    if segs.first() == Some(&"cloudsave") {
        return handle_cloudsave(&segs, req);
    }

    // 8. Friends & Lobby REST (presence, blocked list, notifications)
    if segs.first() == Some(&"friends") {
        let ns = extract_namespace(&segs).unwrap_or("peerparty");
        if segs.last() == Some(&"incoming") || segs.last() == Some(&"outgoing") {
            return (200, r#"{"data":[],"paging":{}}"#.to_string());
        }
        return session::handle_friends(ns, req);
    }
    if segs.first() == Some(&"lobby") {
        if path.contains("/presence") {
            let ns = extract_namespace(&segs).unwrap_or("peerparty");
            return session::get_users_presence(ns, &query);
        }
        if path.contains("/blocked") {
            return (200, r#"{"data":[]}"#.to_string());
        }
        return (200, "{}".to_string());
    }
    if segs.first() == Some(&"notification") {
        return (200, r#"{"data":[],"paging":{}}"#.to_string());
    }

    // 9. Social stats, Achievements, Leaderboards, Groups, Telemetry (local-safe stubs)
    if segs.first() == Some(&"social") {
        let ns = extract_namespace(&segs).unwrap_or("peerparty");
        return storage::handle_stats(ns, req);
    }
    if segs.first() == Some(&"achievement")
        || segs.first() == Some(&"leaderboard")
        || segs.first() == Some(&"group")
        || segs.first() == Some(&"chat")
    {
        return (200, r#"{"data":[],"paging":{}}"#.to_string());
    }
    if segs.first() == Some(&"gametelemetry") {
        return (204, String::new());
    }
    if segs.first() == Some(&"qosm") {
        // QoS server list: report an empty server list so games stay local/P2P.
        return (200, r#"{"servers":[]}"#.to_string());
    }

    crate::log::gap("accelbyte", &format!("http {method} {path}"));
    (200, "{}".to_string())
}

fn extract_namespace<'a>(segs: &[&'a str]) -> Option<&'a str> {
    segs.windows(2).find(|w| w[0] == "namespaces").map(|w| w[1])
}

fn handle_iam(
    method: &str,
    segs: &[&str],
    req: &Request,
    query: &[(String, String)],
) -> (u16, String) {
    // /iam/v3/oauth/token, /iam/v3/oauth/headless/token, /iam/v3/oauth/platforms/{p}/token
    if segs.get(2) == Some(&"oauth") {
        if segs.last() == Some(&"revoke") {
            return (200, "{}".to_string());
        }
        if segs.get(3) == Some(&"platforms") && segs.get(5) == Some(&"token") {
            return auth::oauth_token(req, query, segs.get(4).copied());
        }
        if segs.last() == Some(&"token") {
            return auth::oauth_token(req, query, None);
        }
        if segs.last() == Some(&"jwks") {
            return (200, r#"{"keys":[]}"#.to_string());
        }
        return (200, "{}".to_string());
    }

    if segs.get(2) == Some(&"location") && segs.get(3) == Some(&"country") {
        return auth::location_country();
    }
    if segs.last() == Some(&"currenttime") {
        return auth::server_time();
    }

    let ns = extract_namespace(segs).unwrap_or("peerparty");
    if let Some(u_idx) = segs.iter().position(|s| *s == "users") {
        match segs.get(u_idx + 1).copied() {
            Some("me") => {
                if segs.get(u_idx + 2) == Some(&"platforms") {
                    let (uid, _) = auth::local_identity();
                    return (
                        200,
                        Json::obj(vec![(
                            "data",
                            Json::Arr(vec![Json::obj(vec![
                                ("platformId", Json::str("steam")),
                                ("platformUserId", Json::str(&uid)),
                                ("userId", Json::str(&uid)),
                            ])]),
                        )])
                        .to_string(),
                    );
                }
                return match method {
                    "GET" => auth::get_me(ns),
                    "PUT" | "PATCH" => auth::update_me(ns, req),
                    _ => (200, "{}".to_string()),
                };
            }
            Some("bulk") => return auth::bulk_basic_users(ns, req),
            Some("platforms") => return (200, r#"{"userIdPlatforms":[]}"#.to_string()),
            Some(uid) => return auth::get_user(ns, uid),
            None => {}
        }
    }

    (200, "{}".to_string())
}

fn handle_basic(
    method: &str,
    segs: &[&str],
    req: &Request,
    query: &[(String, String)],
) -> (u16, String) {
    if segs.last() == Some(&"time") {
        return auth::server_time();
    }
    let ns = extract_namespace(segs).unwrap_or("peerparty");
    if segs.last() == Some(&"public") && segs.contains(&"profiles") {
        return auth::public_profiles(ns, query);
    }
    if segs.contains(&"profiles") {
        return auth::basic_profile(ns, req);
    }
    let _ = method;
    (200, "{}".to_string())
}

fn handle_session(method: &str, segs: &[&str], req: &Request) -> (u16, String) {
    let ns = extract_namespace(segs).unwrap_or("peerparty");
    let ns_pos = segs
        .iter()
        .position(|s| *s == "namespaces")
        .map(|i| i + 2)
        .unwrap_or(segs.len());
    let tail = &segs[ns_pos.min(segs.len())..];

    match tail {
        // --- Game Sessions ---
        ["gamesession"] if method == "POST" => session::create_game_session(ns, req),
        ["gamesessions"] if method == "POST" => session::query_game_sessions(ns),
        ["gamesessions", "join", "code"] if method == "POST" => {
            session::join_game_session_by_code(ns, req)
        }
        ["users", "me", "gamesessions"] if method == "GET" => session::my_game_sessions(ns),
        ["gamesessions", sid] => match method {
            "GET" => session::get_game_session(ns, sid),
            "PUT" => session::update_game_session(ns, sid, req, false),
            "PATCH" => session::update_game_session(ns, sid, req, true),
            "DELETE" => session::leave_game_session(ns, sid),
            _ => (200, "{}".to_string()),
        },
        ["gamesessions", sid, "join"] if method == "POST" => session::join_game_session(ns, sid),
        ["gamesessions", sid, "leave"] => session::leave_game_session(ns, sid),
        ["gamesessions", sid, "invite"] if method == "POST" => {
            session::invite_session(ns, sid, false, req)
        }
        ["gamesessions", _, "reject"] => (204, String::new()),
        ["gamesessions", sid, "leader"] if method == "POST" => {
            session::promote_leader(ns, sid, false, req)
        }
        ["gamesessions", sid, "code"] => {
            session::manage_join_code(ns, sid, false, method == "DELETE")
        }
        ["gamesessions", sid, "members", mid, "kick"] => session::kick_member(ns, sid, mid),
        ["gamesessions", _, "secret"] => (200, r#"{"secret":"peerparty-local"}"#.to_string()),

        // --- Parties ---
        ["party"] if method == "POST" => session::create_party(ns, req),
        ["users", "me", "parties"] if method == "GET" => session::my_parties(ns),
        ["parties", "users", "me", "join", "code"] if method == "POST" => {
            session::join_party_by_code(ns, req)
        }
        ["parties", pid] => match method {
            "GET" => session::get_party(ns, pid),
            "PUT" => session::update_party(ns, pid, req, false),
            "PATCH" => session::update_party(ns, pid, req, true),
            _ => (200, "{}".to_string()),
        },
        ["parties", pid, "users", "me", "join"] if method == "POST" => session::join_party(ns, pid),
        ["parties", pid, "users", "me", "leave"] => session::leave_party(ns, pid),
        ["parties", _, "users", "me", "reject"] => (204, String::new()),
        ["parties", pid, "invite"] if method == "POST" => {
            session::invite_session(ns, pid, true, req)
        }
        ["parties", pid, "leader"] if method == "POST" => {
            session::promote_leader(ns, pid, true, req)
        }
        ["parties", pid, "code"] => session::manage_join_code(ns, pid, true, method == "DELETE"),
        ["parties", pid, "users", uid, "kick"] => session::kick_member(ns, pid, uid),
        ["parties", _, "users", _, "cancel"] => (204, String::new()),
        _ => {
            crate::log::gap(
                "accelbyte",
                &format!("session {method} /{}", tail.join("/")),
            );
            (200, "{}".to_string())
        }
    }
}

fn handle_match2(method: &str, segs: &[&str], req: &Request) -> (u16, String) {
    let ns = extract_namespace(segs).unwrap_or("peerparty");
    let ns_pos = segs
        .iter()
        .position(|s| *s == "namespaces")
        .map(|i| i + 2)
        .unwrap_or(segs.len());
    let tail = &segs[ns_pos.min(segs.len())..];

    match tail {
        ["match-tickets"] if method == "POST" => session::create_match_ticket(ns, req),
        ["match-tickets", "me"] if method == "GET" => session::my_match_tickets(ns),
        ["match-tickets", tid] => match method {
            "GET" => session::get_match_ticket_http(ns, tid),
            "DELETE" => session::delete_match_ticket_http(ns, tid),
            _ => (200, "{}".to_string()),
        },
        _ => (200, "{}".to_string()),
    }
}

fn handle_cloudsave(segs: &[&str], req: &Request) -> (u16, String) {
    let ns = extract_namespace(segs).unwrap_or("peerparty");
    let ns_pos = segs
        .iter()
        .position(|s| *s == "namespaces")
        .map(|i| i + 2)
        .unwrap_or(segs.len());
    let tail = &segs[ns_pos.min(segs.len())..];

    match tail {
        ["users", uid, "records"] => storage::list_player_records(ns, uid, false),
        ["users", uid, "records", "public"] => storage::list_player_records(ns, uid, true),
        ["users", uid, "records", "bulk"] | ["users", uid, "records", "public", "bulk"] => {
            storage::bulk_player_records(ns, uid, req)
        }
        ["users", uid, "records", key] => {
            let decoded = auth::percent_decode(key);
            storage::handle_player_record(ns, uid, &decoded, false, req)
        }
        ["users", uid, "records", key, "public"] => {
            let decoded = auth::percent_decode(key);
            storage::handle_player_record(ns, uid, &decoded, true, req)
        }
        ["records", key] => {
            let decoded = auth::percent_decode(key);
            storage::handle_game_record(ns, &decoded, req)
        }
        _ => (200, r#"{"data":[]}"#.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_all_store_and_iap_paths() {
        for path in [
            "/platform/public/namespaces/demo/users/me/entitlements",
            "/platform/public/namespaces/demo/users/me/orders",
            "/platform/public/namespaces/demo/users/me/wallets/USD",
            "/platform/public/namespaces/demo/users/me/iap/steam/sync",
            "/ecommerce/v1/namespaces/demo/orders",
            "/seasonpass/public/namespaces/demo/users/me/passes",
            "//platform/public/namespaces/demo/stores",
            "/Platform/public/namespaces/demo/items",
            "/%70latform/public/namespaces/demo/stores",
            "/inventory/v1/public/namespaces/demo/users/me/items",
            "/iam/v3/public/namespaces/demo/users/me/ENTITLEMENTS",
            "/session/v1/public/namespaces/demo/users/me/dlc",
        ] {
            let req = Request {
                method: "GET".into(),
                path: path.into(),
                headers: vec![],
                body: vec![],
            };
            let (code, _) = handle(&req);
            assert_eq!(code, 403, "expected 403 for {path}");
        }
    }

    #[test]
    fn routes_iam_basic_legal_and_cloudsave() {
        let time_req = Request {
            method: "GET".into(),
            path: "/basic/v1/public/misc/time".into(),
            headers: vec![],
            body: vec![],
        };
        let (code, body) = handle(&time_req);
        assert_eq!(code, 200);
        assert!(Json::parse(&body).unwrap().get_str("currentTime").is_some());

        let legal_req = Request {
            method: "GET".into(),
            path: "/agreement/public/eligibilities/namespaces/demo".into(),
            headers: vec![],
            body: vec![],
        };
        let (code, body) = handle(&legal_req);
        assert_eq!(code, 200);
        assert_eq!(body, "[]");

        let me_req = Request {
            method: "GET".into(),
            path: "/iam/v3/public/namespaces/demo/users/me".into(),
            headers: vec![],
            body: vec![],
        };
        let (code, body) = handle(&me_req);
        assert_eq!(code, 200);
        assert_eq!(
            Json::parse(&body).unwrap().get_str("namespace"),
            Some("demo")
        );
    }

    #[test]
    fn cert_names_include_multi_level_ags_wildcards() {
        let names = cert_names();
        assert!(names.contains(&"*.accelbyte.io"));
        assert!(names.contains(&"*.prod.gamingservices.accelbyte.io"));
    }
}
