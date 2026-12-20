//! LootLocker Game API local LAN stand-in.
//!
//! Answers LootLocker Game API HTTPS endpoints (`api.lootlocker.io`,
//! `<domain_key>.api.lootlocker.io`, `api.lootlocker.com`,
//! `<domain_key>.api.lootlocker.com`, `*.lootlocker.io`, `*.lootlocker.com`,
//! or configured custom hosts)
//! for Guest/Platform/White-Label/Remote sessions, connected accounts, player name,
//! profile & lookup, friends/blocks backed by PeerParty LAN peers, persistent player
//! KV storage, player files, leaderboards, progressions, metadata, and benign triggers.
//! Store, catalog, currency, wallet, purchase, grant, loot-box, receipt verification,
//! and server/admin endpoints are strictly refused with `403` (`LEGAL.md`).

pub(crate) mod auth;
pub(crate) mod config;
pub(crate) mod social;
pub(crate) mod storage;

use crate::config::HookConfig;
use crate::https::{HttpsService, Request};
use crate::net::dns::DnsService;

/// Maximum accepted HTTP request body size (2 MiB).
const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;

/// Wildcard SANs covering LootLocker Game API hosts plus any custom configured hosts.
fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "lootlocker.io",
        "*.lootlocker.io",
        "api.lootlocker.io",
        "*.api.lootlocker.io",
        "lootlocker.com",
        "*.lootlocker.com",
        "api.lootlocker.com",
        "*.api.lootlocker.com",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// LootLocker Game API service on PeerParty's local HTTPS server.
pub static HTTPS: HttpsService = HttpsService {
    name: "lootlocker",
    cert_names,
    is_host: config::is_host,
    handle: |req| handle(req).into(),
    upgrade: None,
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for LootLocker hosts and configured custom hosts.
pub static DNS: DnsService = DnsService {
    layer: "lootlocker",
    is_host: config::is_host,
    redirect,
};

/// Whether the LootLocker stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("lootlocker")
        || crate::config::modes::official("lootlocker")
    {
        return false;
    }
    match HookConfig::global().sdk.lootlocker {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Redirects LootLocker hosts to PeerParty's local loopback HTTPS server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("lootlocker")
        || crate::config::modes::official("lootlocker")
        || HookConfig::global().sdk.lootlocker == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    Some(ip.to_string())
}

/// Answers LootLocker Game API HTTP/HTTPS requests on PeerParty's local HTTPS server.
pub fn handle(req: &Request) -> (u16, String) {
    if req.body.len() > MAX_HTTP_BODY {
        return (413, auth::error_json("request body exceeds maximum size"));
    }
    if auth::is_refused_path(&req.path) {
        return (
            403,
            auth::error_json(
                "store, catalog, currency, purchase, and entitlement endpoints are disabled in local play",
            ),
        );
    }

    let method = req.method.to_ascii_uppercase();
    let raw_path = req.path.as_str();
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let body = std::str::from_utf8(&req.body).unwrap_or("");

    match (method.as_str(), clean) {
        ("GET", "/game/ping") => auth::handle_ping(),
        ("POST", "/game/session/remote/lease") => auth::handle_remote_lease(),
        ("POST", "/game/session/remote") => auth::handle_session_start("remote", body),
        ("POST", "/game/v1/session" | "/game/session") => {
            auth::handle_session_start("legacy", body)
        }
        ("POST", p) if p.starts_with("/game/v2/session/") => {
            let prov = p.strip_prefix("/game/v2/session/").unwrap_or("guest");
            auth::handle_session_start(prov, body)
        }
        ("POST", p) if p.starts_with("/game/session/") => {
            let prov = p.strip_prefix("/game/session/").unwrap_or("guest");
            auth::handle_session_start(prov, body)
        }
        (
            "GET" | "DELETE",
            "/game/v1/session" | "/game/session" | "/game/v1/session/check" | "/game/session/check",
        ) => auth::handle_session_manage(&method),
        (_, p) if p.starts_with("/white-label-login/") => {
            auth::handle_white_label(&method, p, body)
        }
        (_, p)
            if p == "/game/v1/connected-accounts"
                || p.starts_with("/game/v1/connected-accounts/")
                || p == "/game/connected-accounts"
                || p.starts_with("/game/connected-accounts/") =>
        {
            auth::handle_connected_accounts(&method, p)
        }
        (_, "/game/player/name" | "/game/v1/player/name") => {
            auth::handle_player_name(&method, body)
        }
        ("GET", "/game/v1/player/info" | "/game/player/info") => auth::handle_player_info(),
        ("POST", "/game/player/profile/public" | "/game/v1/player/profile/public") => {
            auth::handle_profile_visibility(true)
        }
        ("POST", "/game/player/profile/private" | "/game/v1/player/profile/private") => {
            auth::handle_profile_visibility(false)
        }
        ("GET", p)
            if p.starts_with("/game/player/lookup/")
                || p.starts_with("/game/v1/player/lookup/") =>
        {
            auth::handle_player_lookup(raw_path)
        }
        (_, p)
            if p == "/game/v1/player/friends"
                || p.starts_with("/game/v1/player/friends/")
                || p == "/game/player/friends"
                || p.starts_with("/game/player/friends/") =>
        {
            social::handle_friends(&method, p, body)
        }
        (_, p)
            if p == "/game/v1/player/blocks"
                || p.starts_with("/game/v1/player/blocks/")
                || p == "/game/player/blocks"
                || p.starts_with("/game/player/blocks/") =>
        {
            social::handle_blocks(&method, p)
        }
        (_, "/game/v1/player/storage" | "/game/player/storage") => {
            storage::handle_player_storage(&method, raw_path, body)
        }
        (_, p)
            if p == "/game/player/files"
                || p.starts_with("/game/player/files/")
                || p == "/game/v1/player/files"
                || p.starts_with("/game/v1/player/files/") =>
        {
            storage::handle_player_files(&method, p, &req.body)
        }
        (_, p)
            if p.starts_with("/game/leaderboards/") || p.starts_with("/game/v1/leaderboards/") =>
        {
            storage::handle_leaderboards(&method, raw_path, p, body)
        }
        (_, p)
            if p == "/game/player/progressions"
                || p.starts_with("/game/player/progressions/")
                || p == "/game/v1/player/progressions"
                || p.starts_with("/game/v1/player/progressions/")
                || p == "/game/progressions"
                || p == "/game/v1/progressions" =>
        {
            storage::handle_progressions(&method, p, body)
        }
        (_, p) if p.starts_with("/game/v1/metadata/") || p.starts_with("/game/metadata/") => {
            storage::handle_metadata(&method)
        }
        (_, "/game/v1/triggers" | "/game/triggers") => storage::handle_triggers(&method),
        _ => (404, auth::error_json("endpoint not found")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::json::Json;

    fn make_req(method: &str, path: &str, body: &str) -> Request {
        Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: vec![
                ("Host".to_string(), "api.lootlocker.io".to_string()),
                ("LL-Version".to_string(), "2021-03-01".to_string()),
            ],
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn guest_session_ping_name_and_lookup_work() {
        let (code, body) = handle(&make_req(
            "POST",
            "/game/v2/session/guest",
            r#"{"game_key":"dev_test","game_version":"1.0.0"}"#,
        ));
        assert_eq!(code, 200);
        let j = Json::parse(&body).expect("session json");
        assert_eq!(j.get_bool("success"), Some(true));
        assert!(
            j.get_str("session_token")
                .is_some_and(|s| s.starts_with("pp-ll-"))
        );
        assert!(j.get_u64("player_id").is_some_and(|id| id > 0));
        assert_eq!(j.get_str("player_ulid").map(str::len), Some(26));
        assert_eq!(j.get_str("public_uid").map(str::len), Some(8));
        assert_eq!(j.get_bool("check_grant_notifications"), Some(false));

        let (pc, pb) = handle(&make_req("GET", "/game/ping", ""));
        assert_eq!(pc, 200);
        assert!(
            Json::parse(&pb)
                .and_then(|v| v.get_str("date").map(String::from))
                .is_some()
        );

        let (nc, nb) = handle(&make_req("PATCH", "/game/player/name", r#"{"name":"Ace"}"#));
        assert_eq!(nc, 200);
        assert_eq!(
            Json::parse(&nb)
                .and_then(|v| v.get_str("name").map(String::from))
                .as_deref(),
            Some("Ace")
        );

        let (lc, lb) = handle(&make_req(
            "GET",
            "/game/player/lookup/name?player_name=Ace",
            "",
        ));
        assert_eq!(lc, 200);
        let lj = Json::parse(&lb).expect("lookup json");
        let players = lj.get("players").as_arr();
        assert!(!players.is_empty());
        assert_eq!(
            players[0].get_str("player_public_uid"),
            players[0].get_str("public_uid")
        );
        assert_eq!(
            players[0].get_str("player_public_uid").map(str::len),
            Some(8)
        );
    }

    #[test]
    fn white_label_and_connected_accounts_roundtrip() {
        let (sc, sb) = handle(&make_req(
            "POST",
            "/white-label-login/sign-up",
            r#"{"email":"tester@local.lan","password":"secret"}"#,
        ));
        assert_eq!(sc, 200);
        assert_eq!(
            Json::parse(&sb)
                .and_then(|v| v.get_str("email").map(String::from))
                .as_deref(),
            Some("tester@local.lan")
        );

        let (lc, lb) = handle(&make_req(
            "POST",
            "/white-label-login/login",
            r#"{"email":"tester@local.lan","password":"secret","remember":true}"#,
        ));
        assert_eq!(lc, 200);
        let tok = Json::parse(&lb)
            .and_then(|v| v.get_str("session_token").map(String::from))
            .expect("wl token");
        assert!(tok.starts_with("pp-wl-"));

        let (vc, vb) = handle(&make_req(
            "POST",
            "/white-label-login/verify-session",
            &format!(r#"{{"email":"tester@local.lan","token":"{tok}"}}"#),
        ));
        assert_eq!(vc, 200);
        assert_eq!(
            Json::parse(&vb).and_then(|v| v.get_bool("status")),
            Some(true)
        );

        let (cc, _) = handle(&make_req("PUT", "/game/v1/connected-accounts/steam", "{}"));
        assert_eq!(cc, 200);
        let (gc, gb) = handle(&make_req("GET", "/game/v1/connected-accounts", ""));
        assert_eq!(gc, 200);
        assert!(gb.contains("\"steam\""));
        let (dc, _) = handle(&make_req("DELETE", "/game/v1/connected-accounts/steam", ""));
        assert_eq!(dc, 204);
    }

    #[test]
    fn storage_files_leaderboards_progressions_and_friends_work() {
        let (wc, _) = handle(&make_req(
            "POST",
            "/game/v1/player/storage",
            r#"{"payload":[{"key":"slot1","value":"level-3","is_public":true,"order":1}]}"#,
        ));
        assert_eq!(wc, 200);
        let (rc, rb) = handle(&make_req("GET", "/game/v1/player/storage?key=slot1", ""));
        assert_eq!(rc, 200);
        assert!(rb.contains("level-3"));
        let (dc, _) = handle(&make_req("DELETE", "/game/v1/player/storage?key=slot1", ""));
        assert_eq!(dc, 200);

        let (fc, fb) = handle(&make_req(
            "POST",
            "/game/player/files",
            r#"{"name":"save.dat","purpose":"save_game","public":false}"#,
        ));
        assert_eq!(fc, 200);
        let fid = Json::parse(&fb)
            .and_then(|v| v.get_u64("id"))
            .expect("file id");
        let (fgc, _) = handle(&make_req("GET", &format!("/game/player/files/{fid}"), ""));
        assert_eq!(fgc, 200);
        let (fdc, _) = handle(&make_req(
            "DELETE",
            &format!("/game/player/files/{fid}"),
            "",
        ));
        assert_eq!(fdc, 204);

        let (sc1, _) = handle(&make_req(
            "POST",
            "/game/leaderboards/weekly/submit",
            r#"{"member_id":"p1","score":150,"metadata":"run1"}"#,
        ));
        assert_eq!(sc1, 200);
        let (sc2, sb2) = handle(&make_req(
            "POST",
            "/game/leaderboards/weekly/submit",
            r#"{"member_id":"p2","score":300,"metadata":"run2"}"#,
        ));
        assert_eq!(sc2, 200);
        assert_eq!(Json::parse(&sb2).and_then(|v| v.get_u64("rank")), Some(1));
        let (lbc, lbb) = handle(&make_req(
            "GET",
            "/game/leaderboards/weekly/list?count=5",
            "",
        ));
        assert_eq!(lbc, 200);
        assert!(lbb.contains("\"p2\""));

        let (prc, prb) = handle(&make_req(
            "POST",
            "/game/player/progressions/xp/points",
            r#"{"amount":125}"#,
        ));
        assert_eq!(prc, 200);
        let pj = Json::parse(&prb).expect("prog json");
        assert_eq!(pj.get_u64("step"), Some(2));
        assert_eq!(pj.get_u64("points"), Some(125));
        let (subc, subb) = handle(&make_req(
            "POST",
            "/game/player/progressions/xp/points/subtract",
            r#"{"amount":999}"#,
        ));
        assert_eq!(subc, 200);
        // Clamped at previous_threshold (100), never drops down a step.
        assert_eq!(
            Json::parse(&subb).and_then(|v| v.get_u64("points")),
            Some(100)
        );
        // Saturates cleanly on u64::MAX without arithmetic overflow.
        let (maxc, maxb) = handle(&make_req(
            "POST",
            "/game/player/progressions/xp_max/points",
            &format!(r#"{{"amount":{}}}"#, u64::MAX),
        ));
        assert_eq!(maxc, 200);
        assert_eq!(
            Json::parse(&maxb).and_then(|v| v.get_u64("next_threshold")),
            Some(u64::MAX)
        );

        let (frc, _) = handle(&make_req("POST", "/game/v1/player/friends/peer-2", "{}"));
        assert_eq!(frc, 200);
        let (flc, flb) = handle(&make_req("GET", "/game/v1/player/friends", ""));
        assert_eq!(flc, 200);
        assert!(flb.contains("peer-2"));
    }

    #[test]
    fn store_catalog_currency_purchase_and_admin_endpoints_are_refused() {
        for path in [
            "/game/v1/catalog",
            "/game/v2/catalog/items",
            "/game/v1/purchase/steam",
            "/game/v2/purchases/redeem",
            "/game/v1/balances/wallet/123",
            "/game/v1/balance",
            "/game/v1/currencies",
            "/game/v1/currency",
            "/game/v1/entitlements",
            "/game/v1/loot-boxes/open",
            "/game/v1/lootbox/open",
            "/game/v1/drop-tables/1",
            "/game/v1/drop_table/1",
            "/game/v1/%63atalog",
            "/game/v1/steam/verify",
            "/game/v1/apple/verify",
            "/game/v1/google-play/verify",
            "/server/v1/session",
            "/admin/v1/game",
        ] {
            let (code, _) = handle(&make_req("POST", path, "{}"));
            assert_eq!(code, 403, "expected 403 for {path}");
        }
    }
}
