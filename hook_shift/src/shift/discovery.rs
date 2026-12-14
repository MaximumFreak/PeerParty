//! Discovery and configuration endpoints for Gearbox SHiFT (`discovery.services.gearboxsoftware.com`,
//! `cdn.services.gearboxsoftware.com`, `mercury.services.gearboxsoftware.com`).
//!
//! Gearbox titles bootstrap against `/v2/client/{platform}/{store}/{title}/authentication`
//! and `/v2/client/{platform}/{store}/{title}/verification` (or similar `/services` /
//! `/configuration` routes) to discover downstream service URLs and dynamic hotfix data.
//! Pointing every service URL back at `https://<svc>.services.gearboxsoftware.com` keeps
//! all follow-up requests inside PeerParty's DNS redirect and local HTTPS server.

use crate::host::Request;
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

    if matches!(sub, Subdomain::Discovery | Subdomain::Other)
        && let Some(route) = parse_client_route(path)
        && (matches!(sub, Subdomain::Discovery)
            || route.endpoint.contains("authentication")
            || route.endpoint.contains("verification")
            || route.endpoint.contains("hotfix"))
    {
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

fn param(key: &str, value: &str) -> Json {
    Json::obj(vec![("key", Json::str(key)), ("value", Json::str(value))])
}

fn service_config(name: &str, params: Vec<(&str, &str)>) -> Json {
    let url = params
        .iter()
        .find(|(k, _)| *k == "EndpointUrl")
        .map(|(_, v)| *v)
        .unwrap_or("");
    let param_list: Vec<Json> = params.into_iter().map(|(k, v)| param(k, v)).collect();
    Json::obj(vec![
        ("service_name", Json::str(name)),
        ("name", Json::str(name)),
        ("configuration_group", Json::str("peerparty")),
        ("configuration_version", Json::str("1.0.0")),
        ("endpoint", Json::str(url)),
        ("url", Json::str(url)),
        ("parameters", Json::Arr(param_list)),
    ])
}

/// Pre-auth service list returned for `/v2/.../authentication`.
fn pre_auth_services() -> Json {
    Json::Arr(vec![
        service_config(
            "Verify",
            vec![
                (
                    "EndpointUrl",
                    "https://archway.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "0.3"),
                ("MaxRetryAttempts", "3"),
                ("RetryMultiplier", "2"),
                ("Verify.FirstAttemptDelay", "0"),
                ("Verify.BaseRetrySeconds", "1"),
                ("Verify.MaxRetryAttempts", "3"),
                ("Verify.RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
            ],
        ),
        service_config(
            "Monarchy",
            vec![
                (
                    "EndpointUrl",
                    "https://monarchy.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "2"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
            ],
        ),
        service_config(
            "Archway",
            vec![
                (
                    "EndpointUrl",
                    "https://archway.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "2"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
                ("Environment", "production"),
            ],
        ),
    ])
}

/// Full post-auth service list returned for `/v2/.../verification` and generic discovery.
fn post_auth_services() -> Json {
    let xmpp_port = super::xmpp::port()
        .map(|p| p.to_string())
        .unwrap_or_else(|| "5222".to_string());
    Json::Arr(vec![
        service_config(
            "Verify",
            vec![
                (
                    "EndpointUrl",
                    "https://archway.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "0.3"),
                ("MaxRetryAttempts", "3"),
                ("RetryMultiplier", "2"),
                ("HttpTimeout", "25"),
            ],
        ),
        service_config(
            "Monarchy",
            vec![
                (
                    "EndpointUrl",
                    "https://monarchy.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "2"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
            ],
        ),
        service_config(
            "Archway",
            vec![
                (
                    "EndpointUrl",
                    "https://archway.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "1"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
                ("Environment", "production"),
                ("ShiftUrl", "https://shift.gearboxsoftware.com"),
                ("UserSearchByFirstPartyMaxServiceIdsPerRequest", "100"),
                ("UserSearchByPlatformLinksMaxServiceIdsPerRequest", "100"),
                ("LinkCodePollSeconds", "10"),
            ],
        ),
        service_config(
            "Account",
            vec![
                (
                    "EndpointUrl",
                    "https://archway.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "2"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
                ("ShiftUrl", "https://shift.gearboxsoftware.com"),
            ],
        ),
        service_config(
            "Fellowship",
            vec![
                (
                    "EndpointUrl",
                    "https://fellowship.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "1"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "20"),
                ("Environment", "production"),
                ("friend_sync_limit", "100"),
                ("EnableFetchMetAccountsOnStart", "false"),
                ("ShiftUrl", "https://shift.gearboxsoftware.com"),
            ],
        ),
        service_config(
            "Hermes",
            vec![
                ("EndpointUrl", "https://hermes.services.gearboxsoftware.com"),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "2"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
                ("MinTimeBetweenPresenceUpdates", "5"),
                ("DisableFriendsMeshTurnServers", "true"),
                ("MinTimeBetweenGetCrossplayStatus", "300"),
            ],
        ),
        service_config(
            "Chat",
            vec![
                ("EndpointUrl", "chat.services.gearboxsoftware.com"),
                ("EndpointPort", &xmpp_port),
                ("BaseRetrySeconds", "2"),
                ("MaxRetryAttempts", "2"),
                ("RetryMultiplier", "1"),
                ("XmppUserDomain", "chat.services.gearboxsoftware.com"),
                (
                    "XmppHangoutsDomain",
                    "hangouts.chat.services.gearboxsoftware.com",
                ),
                (
                    "XmppPubsubDomain",
                    "pubsub.chat.services.gearboxsoftware.com",
                ),
                ("UserIdentStalenessMax", "7200"),
                ("UserIdentRequestsBatchMax", "10"),
                ("ClientPingIntervalSeconds", "30"),
                ("ClientPingTimeoutSeconds", "90"),
                ("XmppAdmin", "admin"),
                ("PresenceProbeTimeoutSeconds", "90"),
                ("PresencePayloadLimit", "1024"),
            ],
        ),
        service_config(
            "Crossroad",
            vec![
                ("DefaultRegionCode", "global"),
                ("GlobalXirsysEndpoint", "stun.services.gearboxsoftware.com"),
                ("GlobalXirsysPort", "3478"),
            ],
        ),
        service_config(
            "Portunus",
            vec![
                (
                    "EndpointUrl",
                    "https://portunus.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "0"),
                ("MaxRetryAttempts", "0"),
                ("RetryMultiplier", "0"),
                ("RetryJitter", "0"),
                ("HttpTimeout", "15"),
            ],
        ),
        service_config(
            "Mercury",
            vec![
                (
                    "EndpointUrl",
                    "https://mercury.services.gearboxsoftware.com",
                ),
                ("HttpTimeout", "15"),
                ("VoiceHeartbeatInterval", "600"),
            ],
        ),
        service_config(
            "Odyssey",
            vec![
                (
                    "EndpointUrl",
                    "https://odyssey.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "1"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
                ("SupportsCompression", "false"),
                ("JobIdAsParam", "true"),
                ("ExperienceRefreshIntervalSeconds", "300.0"),
            ],
        ),
        service_config(
            "Zeppelin",
            vec![
                (
                    "EndpointUrl",
                    "https://zeppelin.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "1"),
                ("MaxRetryAttempts", "1"),
                ("RetryMultiplier", "1"),
                ("HttpTimeout", "25"),
                ("ServerHeartbeatIntervalSeconds", "30"),
            ],
        ),
        service_config(
            "Tribe",
            vec![
                ("EndpointUrl", "https://tribe.services.gearboxsoftware.com"),
                ("HeartbeatCooldown", "30"),
                ("HttpTimeout", "10"),
                ("BaseRetrySeconds", "0"),
                ("MaxRetryAttempts", "0"),
                ("RetryJitter", "0"),
                ("RetryMultiplier", "0"),
                ("SupportsHawk", "false"),
            ],
        ),
        service_config(
            "Leviathan",
            vec![
                ("EndpointUrl", "https://maw.services.gearboxsoftware.com"),
                ("MaxBufferSize", "75000"),
                ("SecondsBetweenStatFlushes", "300"),
                ("HttpTimeout", "15"),
                ("BaseRetrySeconds", "5"),
                ("MaxRetryAttempts", "1"),
                ("RetryMultiplier", "1"),
                ("JsonBufferMax", "128100"),
                ("CompressRequest", "false"),
            ],
        ),
        service_config(
            "News",
            vec![
                ("EndpointUrl", "https://news.services.gearboxsoftware.com"),
                ("BaseRetrySeconds", "5"),
                ("MaxRetryAttempts", "1"),
                ("RetryMultiplier", "1"),
                ("RetryJitter", "0"),
                ("HttpTimeout", "15"),
                ("RefreshSeconds", "300"),
            ],
        ),
        service_config(
            "Caliber",
            vec![
                (
                    "EndpointUrl",
                    "https://caliber.services.gearboxsoftware.com",
                ),
                ("BaseRetrySeconds", "5"),
                ("HttpTimeout", "10"),
            ],
        ),
        service_config(
            "BifrostConfig",
            vec![("RTCConnectionTelemetryEnabled", "false")],
        ),
        service_config(
            "ShiftMenuText",
            vec![
                ("SignedInStatus", "Signed in to PeerParty LAN"),
                ("NotSignedInStatus", "Not signed in"),
            ],
        ),
        service_config("Micropatch", Vec::new()),
    ])
}

fn discovery_body(route: Option<&ClientRoute>) -> String {
    let services = if route.is_some_and(|r| r.endpoint.contains("authentication")) {
        pre_auth_services()
    } else {
        post_auth_services()
    };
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
        ("services", services),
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
        ("services", post_auth_services()),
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
        ("services", post_auth_services()),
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
