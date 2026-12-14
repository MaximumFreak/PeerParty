//! Discovery and configuration endpoints for Gearbox SHiFT (`discovery.services.gearboxsoftware.com`,
//! `cdn.services.gearboxsoftware.com`, `mercury.services.gearboxsoftware.com`).
//!
//! Gearbox titles bootstrap against `/v2/client/{platform}/{store}/{title}/authentication`
//! and `/v2/client/{platform}/{store}/{title}/verification` (or similar `/services` /
//! `/configuration` routes) to discover downstream service URLs and dynamic hotfix data.
//! Pointing every service URL back at `https://<svc>.services.gearboxsoftware.com` keeps
//! all follow-up requests inside PeerParty's DNS redirect and local HTTPS server.

use crate::https::Request;
use crate::log;
use crate::util::json::Json;

use super::Subdomain;

/// Parsed `/v{1,2}/client/{platform}/{store}/{title}/{endpoint}` path segments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientRoute {
    pub version: String,
    pub platform: String,
    pub store: String,
    pub title: String,
    pub endpoint: String,
}

/// Parses Gearbox's client discovery path (`/v2/client/{platform}/{store}/{title}/{endpoint}`).
pub fn parse_client_route(path: &str) -> Option<ClientRoute> {
    let base = path.split('?').next().unwrap_or(path);
    let segs: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).take(8).collect();
    if segs.len() < 5 {
        return None;
    }
    let version = segs[0].to_ascii_lowercase();
    if (version != "v1" && version != "v2") || !segs[1].eq_ignore_ascii_case("client") {
        return None;
    }
    let clamp = |s: &str| s.chars().take(64).collect::<String>().to_ascii_lowercase();
    if segs.len() >= 6 {
        Some(ClientRoute {
            version,
            platform: clamp(segs[2]),
            store: clamp(segs[3]),
            title: clamp(segs[4]),
            endpoint: segs[5..].join("/").to_ascii_lowercase(),
        })
    } else {
        Some(ClientRoute {
            version,
            platform: clamp(segs[2]),
            store: String::new(),
            title: clamp(segs[3]),
            endpoint: clamp(segs[4]),
        })
    }
}

/// Handles discovery, verification, service directory, and hotfix/CDN config requests.
/// Returns `Some((handler_label, status, body))` when matched.
pub fn handle(sub: Subdomain, _req: &Request, path: &str) -> Option<(&'static str, u16, String)> {
    let lower = path.to_ascii_lowercase();

    if let Some(route) = parse_client_route(path) {
        crate::log::throttled_key(
            (
                "shift discovery route",
                &route.platform,
                &route.store,
                &route.title,
                &route.endpoint,
            ),
            1,
            |_| {
                log!(
                    "shift discovery: version={} platform={} store={} title={} endpoint={}",
                    route.version,
                    route.platform,
                    route.store,
                    route.title,
                    route.endpoint
                );
            },
        );
        if route.endpoint.contains("verification") || route.endpoint.contains("hotfix") {
            return Some(("discovery.verification", 200, verification_body(&route)));
        }
        return Some(("discovery.client", 200, discovery_body(Some(&route))));
    }

    match sub {
        Subdomain::Discovery => {
            if lower.contains("verification") {
                return Some(("discovery.verification", 200, verification_body_generic()));
            }
            if lower == "/"
                || lower.contains("authentication")
                || lower.contains("service")
                || lower.contains("config")
                || lower.contains("endpoint")
                || lower.contains("discover")
                || lower.contains("health")
                || lower.contains("status")
            {
                return Some(("discovery.services", 200, discovery_body(None)));
            }
            None
        }
        Subdomain::Cdn | Subdomain::Mercury | Subdomain::Spark => {
            if lower.contains("sparktms")
                || lower.contains("hotfix")
                || lower.contains("patch")
                || lower.contains("news")
                || lower.contains("motd")
                || lower.contains("config")
                || lower.contains("status")
                || lower.ends_with(".json")
                || lower.ends_with(".cfg")
            {
                return Some(("discovery.cdn", 200, empty_content_body()));
            }
            None
        }
        _ => {
            if lower.contains("sparktms")
                || lower.contains("/hotfix")
                || lower.contains("/micropatch")
                || lower.contains("/news")
                || lower.contains("/motd")
            {
                return Some(("discovery.content", 200, empty_content_body()));
            }
            None
        }
    }
}

fn service_entries() -> Json {
    let entries: &[(&str, &str)] = &[
        (
            "authentication",
            "https://account.services.gearboxsoftware.com",
        ),
        ("account", "https://account.services.gearboxsoftware.com"),
        (
            "discovery",
            "https://discovery.services.gearboxsoftware.com",
        ),
        (
            "verification",
            "https://discovery.services.gearboxsoftware.com",
        ),
        ("odyssey", "https://odyssey.services.gearboxsoftware.com"),
        ("lobby", "https://lobby.services.gearboxsoftware.com"),
        (
            "matchmaking",
            "https://matchmaking.services.gearboxsoftware.com",
        ),
        ("presence", "https://presence.services.gearboxsoftware.com"),
        ("whisper", "https://whisper.services.gearboxsoftware.com"),
        ("chat", "https://chat.services.gearboxsoftware.com"),
        ("maw", "https://maw.services.gearboxsoftware.com"),
        ("telemetry", "https://maw.services.gearboxsoftware.com"),
        ("cdn", "https://cdn.services.gearboxsoftware.com"),
        ("mercury", "https://mercury.services.gearboxsoftware.com"),
    ];
    Json::Arr(
        entries
            .iter()
            .map(|(name, url)| {
                Json::obj(vec![
                    ("service_name", Json::str(*name)),
                    ("name", Json::str(*name)),
                    ("endpoint", Json::str(*url)),
                    ("url", Json::str(*url)),
                ])
            })
            .collect(),
    )
}

fn discovery_body(route: Option<&ClientRoute>) -> String {
    let mut fields = vec![
        ("status", Json::str("ok")),
        (
            "authentication",
            Json::str("https://account.services.gearboxsoftware.com"),
        ),
        (
            "account",
            Json::str("https://account.services.gearboxsoftware.com"),
        ),
        (
            "discovery",
            Json::str("https://discovery.services.gearboxsoftware.com"),
        ),
        (
            "odyssey",
            Json::str("https://odyssey.services.gearboxsoftware.com"),
        ),
        (
            "lobby",
            Json::str("https://lobby.services.gearboxsoftware.com"),
        ),
        (
            "matchmaking",
            Json::str("https://matchmaking.services.gearboxsoftware.com"),
        ),
        (
            "presence",
            Json::str("https://presence.services.gearboxsoftware.com"),
        ),
        (
            "whisper",
            Json::str("https://whisper.services.gearboxsoftware.com"),
        ),
        (
            "whisper_ws",
            Json::str("wss://whisper.services.gearboxsoftware.com"),
        ),
        ("maw", Json::str("https://maw.services.gearboxsoftware.com")),
        ("cdn", Json::str("https://cdn.services.gearboxsoftware.com")),
        (
            "mercury",
            Json::str("https://mercury.services.gearboxsoftware.com"),
        ),
        ("services", service_entries()),
        ("hotfixes", Json::Arr(Vec::new())),
        ("patches", Json::Arr(Vec::new())),
        ("news", Json::Arr(Vec::new())),
    ];
    if let Some(r) = route {
        fields.push(("platform", Json::str(r.platform.as_str())));
        fields.push(("store", Json::str(r.store.as_str())));
        fields.push(("title", Json::str(r.title.as_str())));
    }
    Json::obj(fields).to_string()
}

fn verification_body(route: &ClientRoute) -> String {
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("verified", Json::Bool(true)),
        ("platform", Json::str(route.platform.as_str())),
        ("store", Json::str(route.store.as_str())),
        ("title", Json::str(route.title.as_str())),
        ("services", service_entries()),
        ("hotfixes", Json::Arr(Vec::new())),
        ("patches", Json::Arr(Vec::new())),
        ("news", Json::Arr(Vec::new())),
        ("data", Json::Arr(Vec::new())),
    ])
    .to_string()
}

fn verification_body_generic() -> String {
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("verified", Json::Bool(true)),
        ("services", service_entries()),
        ("hotfixes", Json::Arr(Vec::new())),
        ("patches", Json::Arr(Vec::new())),
        ("news", Json::Arr(Vec::new())),
        ("data", Json::Arr(Vec::new())),
    ])
    .to_string()
}

fn empty_content_body() -> String {
    Json::obj(vec![
        ("status", Json::str("ok")),
        ("hotfixes", Json::Arr(Vec::new())),
        ("patches", Json::Arr(Vec::new())),
        ("news", Json::Arr(Vec::new())),
        ("items", Json::Arr(Vec::new())),
        ("data", Json::Arr(Vec::new())),
    ])
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v2_client_discovery_paths() {
        let r = parse_client_route("/v2/client/pc/steam/testtitle/authentication?lang=en")
            .expect("parsed");
        assert_eq!(r.version, "v2");
        assert_eq!(r.platform, "pc");
        assert_eq!(r.store, "steam");
        assert_eq!(r.title, "testtitle");
        assert_eq!(r.endpoint, "authentication");

        let v = parse_client_route("/v2/client/pc/epic/testtitle/verification").expect("parsed");
        assert_eq!(v.endpoint, "verification");
        assert_eq!(parse_client_route("/v3/other"), None);
    }

    #[test]
    fn discovery_returns_gearbox_service_urls_for_dns_loopback() {
        let req = Request {
            method: "GET".into(),
            path: "/v2/client/pc/steam/testtitle/authentication".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let (label, status, body) = handle(
            Subdomain::Discovery,
            &req,
            "/v2/client/pc/steam/testtitle/authentication",
        )
        .expect("handled");
        assert_eq!(label, "discovery.client");
        assert_eq!(status, 200);
        let parsed = Json::parse(&body).expect("valid json");
        assert_eq!(
            parsed.get("account").as_str(),
            Some("https://account.services.gearboxsoftware.com")
        );
        assert_eq!(
            parsed.get("whisper").as_str(),
            Some("https://whisper.services.gearboxsoftware.com")
        );
        assert_eq!(parsed.get("title").as_str(), Some("testtitle"));
    }
}
