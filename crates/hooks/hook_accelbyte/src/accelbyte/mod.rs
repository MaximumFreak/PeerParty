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
pub mod config;
pub mod lobby_ws;
pub(crate) mod session;
pub(crate) mod storage;

use crate::config::HookConfig;
use crate::https::Request;
use crate::util::json::Json;

/// PeerParty LAN lobby namespace for AccelByte game sessions.
pub const GAME_SESSION_NS: &str = "accelbyte.session";
/// PeerParty LAN lobby namespace for AccelByte parties.
pub const PARTY_NS: &str = "accelbyte.party";
/// PeerParty LAN lobby namespace for AccelByte matchmaking tickets.
pub const MM_NS: &str = "accelbyte.mm";

/// PeerParty LAN P2P channel socket names for AccelByte realtime traffic.
pub const CHAT_SOCK: &str = "accelbyte:chat";
pub const SIG_SOCK: &str = "accelbyte:sig";
pub const NOTIF_SOCK: &str = "accelbyte:notif";

/// Wildcard SANs covering AGS Public Cloud (`*.prod.gamingservices.accelbyte.io`),
/// dev/stage/private-cloud subdomains, plus any custom hosts from config/env.
pub fn cert_names() -> Vec<&'static str> {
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

fn is_blocked_root_segment(s: &str) -> bool {
    s.eq_ignore_ascii_case("platform")
        || s.eq_ignore_ascii_case("ecommerce")
        || s.eq_ignore_ascii_case("seasonpass")
        || s.eq_ignore_ascii_case("inventory")
}

fn is_blocked_any_segment(s: &str) -> bool {
    s.eq_ignore_ascii_case("entitlement")
        || s.eq_ignore_ascii_case("entitlements")
        || s.eq_ignore_ascii_case("order")
        || s.eq_ignore_ascii_case("orders")
        || s.eq_ignore_ascii_case("wallet")
        || s.eq_ignore_ascii_case("wallets")
        || s.eq_ignore_ascii_case("payment")
        || s.eq_ignore_ascii_case("payments")
        || s.eq_ignore_ascii_case("iap")
        || s.eq_ignore_ascii_case("fulfillment")
        || s.eq_ignore_ascii_case("fulfillments")
        || s.eq_ignore_ascii_case("subscription")
        || s.eq_ignore_ascii_case("subscriptions")
        || s.eq_ignore_ascii_case("dlc")
        || s.eq_ignore_ascii_case("checkout")
        || s.eq_ignore_ascii_case("purchase")
        || s.eq_ignore_ascii_case("purchases")
        || s.eq_ignore_ascii_case("receipt")
        || s.eq_ignore_ascii_case("receipts")
        || s.eq_ignore_ascii_case("redeem")
}

/// Returns true for store, entitlement, wallet, order, payment, IAP, inventory, and
/// season-pass endpoints that must be refused in local play (`LEGAL.md`).
///
/// Normalizes percent-encoding, case, backslashes, dot-segments, and duplicate slashes
/// so variants like `//platform/...`, `/Platform/...`, `/%70latform/...`, or
/// `/%2570latform/...` cannot bypass refusal. Rejects NUL bytes.
fn is_store_or_iap_path(path: &str) -> bool {
    let (normalized, has_nul) = crate::util::http::normalize_refusal_path(path);
    if has_nul {
        return true;
    }
    normalized
        .split('/')
        .filter(|s| !s.is_empty())
        .enumerate()
        .any(|(idx, s)| (idx == 0 && is_blocked_root_segment(s)) || is_blocked_any_segment(s))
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
    _method: &str,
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
        ["gamesessions", sid, "leave"] if matches!(method, "POST" | "DELETE") => {
            session::leave_game_session(ns, sid)
        }
        ["gamesessions", _, "leave"] => (
            405,
            r#"{"errorCode":20002,"errorMessage":"method not allowed"}"#.to_string(),
        ),
        ["gamesessions", sid, "invite"] if method == "POST" => {
            session::invite_session(ns, sid, false, req)
        }
        ["gamesessions", _, "reject"] => (204, String::new()),
        ["gamesessions", sid, "leader"] if method == "POST" => {
            session::promote_leader(ns, sid, false, req)
        }
        ["gamesessions", sid, "code"] if matches!(method, "POST" | "DELETE") => {
            session::manage_join_code(ns, sid, false, method == "DELETE")
        }
        ["gamesessions", _, "code"] => (
            405,
            r#"{"errorCode":20002,"errorMessage":"method not allowed"}"#.to_string(),
        ),
        ["gamesessions", sid, "members", mid, "kick"] if method == "DELETE" => {
            session::kick_member(ns, sid, mid)
        }
        ["gamesessions", _, "members", _, "kick"] => (
            405,
            r#"{"errorCode":20002,"errorMessage":"method not allowed"}"#.to_string(),
        ),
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
        ["parties", pid, "users", "me", "leave"] if matches!(method, "POST" | "DELETE") => {
            session::leave_party(ns, pid)
        }
        ["parties", _, "users", "me", "leave"] => (
            405,
            r#"{"errorCode":20002,"errorMessage":"method not allowed"}"#.to_string(),
        ),
        ["parties", _, "users", "me", "reject"] => (204, String::new()),
        ["parties", pid, "invite"] if method == "POST" => {
            session::invite_session(ns, pid, true, req)
        }
        ["parties", pid, "leader"] if method == "POST" => {
            session::promote_leader(ns, pid, true, req)
        }
        ["parties", pid, "code"] if matches!(method, "POST" | "DELETE") => {
            session::manage_join_code(ns, pid, true, method == "DELETE")
        }
        ["parties", _, "code"] => (
            405,
            r#"{"errorCode":20002,"errorMessage":"method not allowed"}"#.to_string(),
        ),
        ["parties", pid, "users", uid, "kick"] if method == "DELETE" => {
            session::kick_member(ns, pid, uid)
        }
        ["parties", _, "users", _, "kick"] => (
            405,
            r#"{"errorCode":20002,"errorMessage":"method not allowed"}"#.to_string(),
        ),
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
        ["users", uid, "records", "bulk"] => storage::bulk_player_records(ns, uid, false, req),
        ["users", uid, "records", "public", "bulk"] => {
            storage::bulk_player_records(ns, uid, true, req)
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

    #[test]
    fn is_store_or_iap_path_classifies_store_and_allowed_paths() {
        let cases = [
            // Empty & slash edge cases
            ("", false),
            ("/", false),
            ("///", false),
            // First-segment hits & case / slash variants
            ("/platform/public/namespaces/ns1/items", true),
            ("/Platform/public/namespaces/ns1/items", true),
            ("//platform/public/namespaces/demo/stores", true),
            ("///ECOMMERCE/v1/items", true),
            ("seasonpass/", true),
            ("/inventory/v1/public/namespaces/ns1/users/me", true),
            ("/payment/v1/charge", true),
            ("/PAYMENTS/v1/status", true),
            // Root-only keywords in non-root position
            ("/lobby/v1/public/platform/status", false),
            ("/iam/v3/public/ecommerce/info", false),
            ("/session/v1/seasonpass/meta", false),
            ("/basic/v1/inventory/note", false),
            // Mid-path / multi-segment hits
            ("/iam/v3/public/namespaces/ns1/entitlement", true),
            ("/iam/v3/public/namespaces/ns1/ENTITLEMENTS", true),
            ("/basic/v1/order", true),
            ("/basic/v1/orders/123", true),
            ("/lobby/v1/wallet/usd", true),
            ("/lobby/v1/wallets", true),
            ("/session/v1/payment/callback", true),
            ("/session/v1/payments", true),
            ("/session/v1/iap/steam/sync", true),
            ("/match2/v1/fulfillment", true),
            ("/match2/v1/fulfillments", true),
            ("/cloudsave/v1/subscription", true),
            ("/cloudsave/v1/subscriptions", true),
            ("/session/v1/public/namespaces/demo/users/me/dlc", true),
            ("/lobby/v1/checkout/start", true),
            ("/lobby/v1/purchase", true),
            ("/lobby/v1/purchases/me", true),
            ("/lobby/v1/receipt", true),
            ("/lobby/v1/receipts/42", true),
            ("/lobby/v1/redeem/code", true),
            // Percent-encoding & malformed escapes
            ("/%70latform/public/namespaces/demo/stores", true),
            ("/%50latform/public/namespaces/demo/stores", true),
            ("/iam/v3/%6f%72%64%65%72", true),
            ("/iam/v3/public/%49%41%50/verify", true),
            ("/%2Fplatform/public/namespaces/ns1", true),
            ("/%2570latform/public/namespaces/ns1", true),
            ("\\platform\\public\\namespaces\\ns1", true),
            ("/lobby/../platform/public/namespaces/ns1", true),
            ("/%00platform/public/namespaces/ns1", true),
            ("/lobby/v1/sessions\0", true),
            ("/%ZZlatform/public/namespaces/ns1", false),
            // Literal '+' preserved by percent_decode
            ("/+platform/public/namespaces/ns1", false),
            ("/plat+form/public/namespaces/ns1", false),
            ("/lobby/v1/sessions+active", false),
            // Query strings passed directly vs split
            ("/lobby/v1/namespaces/ns1/sessions?foo=bar", false),
            ("/Platform/public/namespaces/ns1/items?foo=bar", true),
            // Allowed lobby/session/iam/basic/cloudsave paths
            ("/lobby/v1/public/namespaces/ns1/sessions/active", false),
            ("/iam/v3/public/namespaces/demo/users/me", false),
            ("/basic/v1/public/misc/time", false),
            ("/cloudsave/v1/namespaces/ns1/records/save1", false),
        ];

        for (path, expected) in cases {
            assert_eq!(is_store_or_iap_path(path), expected, "mismatch for {path}");
        }
    }
}
