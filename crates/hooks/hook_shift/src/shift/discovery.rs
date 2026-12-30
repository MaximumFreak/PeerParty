//! Discovery and configuration endpoints for Gearbox SHiFT (`discovery.services.gearboxsoftware.com`,
//! `cdn.services.gearboxsoftware.com`, `mercury.services.gearboxsoftware.com`).
//!
//! Gearbox titles bootstrap against `/v2/client/{platform}/{store}/{title}/authentication`
//! and `/v2/client/{platform}/{store}/{title}/verification` (or similar `/services` /
//! `/configuration` routes) to discover downstream service URLs and dynamic hotfix data.
//! Pointing every service URL back at `https://<svc>.services.gearboxsoftware.com` keeps
//! all follow-up requests inside PeerParty's DNS redirect and local HTTPS server.

use crate::host::https::server::{HttpResponse, Request};
use crate::log;
use crate::util::json::Json;

use super::Subdomain;

/// Parsed `/v{1,2}/client/{platform}/{store}/{title}/{endpoint}` path segments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientRoute {
    /// API version segment (`v1` or `v2`).
    pub version: String,
    /// Client platform identifier (lowercased).
    pub platform: String,
    /// Storefront identifier (lowercased; may be empty for 5-segment routes).
    pub store: String,
    /// Game title identifier (lowercased).
    pub title: String,
    /// Trailing endpoint path segments (lowercased, slash-joined).
    pub endpoint: String,
}

/// Parses Gearbox's client discovery path (`/v2/client/{platform}/{store}/{title}/{endpoint}`).
pub fn parse_client_route(path: &str) -> Option<ClientRoute> {
    let base = path.split('?').next().unwrap_or(path);
    let segs: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).take(8).collect();
    let (raw_version, raw_client, platform, store, title, endpoint) = match segs.as_slice() {
        [v, c, p, s, t, rest @ ..] if !rest.is_empty() => {
            let mut ep = rest.join("/");
            ep.make_ascii_lowercase();
            (*v, *c, *p, *s, *t, ep)
        }
        [v, c, p, t, ep] => (*v, *c, *p, "", *t, clamp_lower(ep)),
        _ => return None,
    };
    let version = raw_version.to_ascii_lowercase();
    if (version != "v1" && version != "v2") || !raw_client.eq_ignore_ascii_case("client") {
        return None;
    }
    Some(ClientRoute {
        version,
        platform: clamp_lower(platform),
        store: clamp_lower(store),
        title: clamp_lower(title),
        endpoint,
    })
}

fn clamp_lower(s: &str) -> String {
    s.chars().take(64).collect::<String>().to_ascii_lowercase()
}

/// Handles discovery, verification, service directory, and hotfix/CDN config requests.
/// Returns `Some((handler_label, response))` when matched.
pub fn handle(sub: Subdomain, req: &Request, path: &str) -> Option<(&'static str, HttpResponse)> {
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
            return Some((
                "discovery.verification",
                HttpResponse::json(200, verification_body(&route)),
            ));
        }
        return Some((
            "discovery.client",
            HttpResponse::json(200, discovery_body(Some(&route))),
        ));
    }

    let lower = path.to_ascii_lowercase();
    match sub {
        Subdomain::Discovery => {
            if lower.contains("verification") {
                return Some((
                    "discovery.verification",
                    HttpResponse::json(200, verification_body_generic()),
                ));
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
                return Some((
                    "discovery.services",
                    HttpResponse::json(200, discovery_body(None)),
                ));
            }
            None
        }
        Subdomain::Cdn | Subdomain::Mercury | Subdomain::Spark => {
            // Unreal Engine's SparkTMS bootstrap downloads
            // `/sparktms/{title}/{platform}/{store}/{Title}TMS-{env}.cfg` (binary
            // UE4 zlib-chunk container holding `Spark.ini` with `[DiscoveryTMS]`,
            // `[ArchwayTMS]`, and `[ContentTMS]` endpoint URLs). Synthesize a valid
            // container pointing back at `*.services.gearboxsoftware.com`; return 404
            // for any other binary asset so JSON is never fed to a binary parser.
            if lower.contains("sparktms") && lower.ends_with(".cfg") {
                let bytes = build_spark_tms_cfg(req, path);
                return Some((
                    "discovery.sparktms",
                    HttpResponse::binary(200, "application/octet-stream", bytes),
                ));
            }
            let wants_binary = req
                .header("Accept")
                .is_some_and(|a| a.to_ascii_lowercase().contains("octet-stream"))
                || lower.ends_with(".cfg")
                || lower.ends_with(".bin")
                || lower.ends_with(".dat")
                || lower.ends_with(".pak");
            if wants_binary {
                return Some(("discovery.cdn.binary", HttpResponse::empty(404)));
            }
            if lower.contains("sparktms")
                || lower.contains("hotfix")
                || lower.contains("patch")
                || lower.contains("news")
                || lower.contains("motd")
                || lower.contains("config")
                || lower.contains("status")
                || lower.ends_with(".json")
            {
                return Some((
                    "discovery.cdn",
                    HttpResponse::json(200, empty_content_body()),
                ));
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
                return Some((
                    "discovery.content",
                    HttpResponse::json(200, empty_content_body()),
                ));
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
    let stun_port = super::xmpp::stun_port()
        .map(|p| p.to_string())
        .unwrap_or_else(|| "3478".to_string());
    let mut services = post_auth_core_services(&xmpp_port, &stun_port);
    services.extend(post_auth_aux_services());
    Json::Arr(services)
}

fn post_auth_core_services(xmpp_port: &str, stun_port: &str) -> Vec<Json> {
    vec![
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
                ("EndpointPort", xmpp_port),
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
                ("GlobalXirsysPort", stun_port),
            ],
        ),
    ]
}

fn post_auth_aux_services() -> Vec<Json> {
    vec![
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
        service_config(
            "Micropatch",
            vec![
                ("EndpointUrl", "https://cdn.services.gearboxsoftware.com"),
                ("SupportsCompression", "false"),
            ],
        ),
    ]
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

/// Builds a minimal Unreal Engine SparkTMS binary `.cfg` container containing a single
/// `Spark.ini` entry pointing `[DiscoveryTMS]`, `[ArchwayTMS]`, and `[ContentTMS]` at
/// `*.services.gearboxsoftware.com` (intercepted by PeerParty's DNS + local HTTPS server).
pub fn build_spark_tms_cfg(req: &Request, path: &str) -> Vec<u8> {
    // UE4 clients send `User-Agent: <ProjectName>/<Build> ...`; extract the project name
    // generically without hardcoding any title.
    let project: String = req
        .header("User-Agent")
        .and_then(|ua| ua.split('/').next())
        .map(|p| {
            p.trim()
                .chars()
                .take(48)
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Game".to_string());

    // Extract the environment suffix from `...TMS-<env>.cfg` (default `prod`).
    let env_name: String = path
        .split('?')
        .next()
        .unwrap_or(path)
        .rsplit('/')
        .next()
        .and_then(|name| {
            name.strip_suffix(".cfg")
                .or_else(|| name.strip_suffix(".CFG"))
        })
        .and_then(|stem| stem.rsplit_once('-').map(|(_, e)| e))
        .map(|e| {
            e.chars()
                .take(24)
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "prod".to_string());

    let ini_path = format!("../../../{project}/TMS/Windows/{env_name}/Spark.ini");
    let ini_body = concat!(
        "[DiscoveryTMS]\r\n",
        "EndpointUrl=\"https://discovery-%ENV%.services.gearboxsoftware.com\"\r\n",
        "ProductionEndpointUrl=\"https://discovery.services.gearboxsoftware.com\"\r\n",
        "MaxRetryAttempts=1\r\n",
        "HttpTimeout=25\r\n",
        "BaseRetrySeconds=5\r\n",
        "RetryMultiplier=2\r\n",
        "RetryJitter=2\r\n",
        "Environment=production\r\n",
        "SupportsCompression=false\r\n",
        "\r\n",
        "[ArchwayTMS]\r\n",
        "EndpointUrl=\"https://account-%ENV%.services.gearboxsoftware.com\"\r\n",
        "ProductionEndpointUrl=\"https://account.services.gearboxsoftware.com\"\r\n",
        "MaxRetryAttempts=1\r\n",
        "HttpTimeout=25\r\n",
        "BaseRetrySeconds=5\r\n",
        "RetryMultiplier=2\r\n",
        "RetryJitter=2\r\n",
        "Environment=production\r\n",
        "\r\n",
        "[ContentTMS]\r\n",
        "EndpointUrl=\"https://cdn-qa.services.gearboxsoftware.com/%ENV%\"\r\n",
        "ProductionEndpointUrl=\"https://cdn.services.gearboxsoftware.com\"\r\n",
    )
    .replace("%ENV%", &env_name);

    let mut raw = Vec::new();
    push_ue_fstring(&mut raw, &ini_path);
    push_ue_fstring(&mut raw, &ini_body);

    let compressed = zlib_stored(&raw);
    let uncomp_u32 = raw.len() as u32;
    let uncomp_u64 = raw.len() as u64;
    let comp_u64 = compressed.len() as u64;

    const UE_PACKAGE_FILE_TAG: u64 = 0x9E2A_83C1;
    const UE_CHUNK_SIZE: u64 = 131_072;

    let mut out = Vec::with_capacity(56 + compressed.len() + 64);
    out.extend_from_slice(&uncomp_u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // entry count = 1 (Spark.ini)
    out.extend_from_slice(&UE_PACKAGE_FILE_TAG.to_le_bytes());
    out.extend_from_slice(&UE_CHUNK_SIZE.to_le_bytes());
    out.extend_from_slice(&comp_u64.to_le_bytes());
    out.extend_from_slice(&uncomp_u64.to_le_bytes());
    out.extend_from_slice(&comp_u64.to_le_bytes());
    out.extend_from_slice(&uncomp_u64.to_le_bytes());
    out.extend_from_slice(&compressed);

    // Trailing metadata block (version=3, date, user, host, revision, flags).
    out.extend_from_slice(&3u32.to_le_bytes());
    push_ue_fstring(&mut out, "01/01/25 00:00:00");
    push_ue_fstring(&mut out, "peerparty");
    push_ue_fstring(&mut out, "peerparty");
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&9u32.to_le_bytes());
    out
}

fn push_ue_fstring(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len = (bytes.len() + 1) as i32;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    out.push(0);
}

/// Encodes `data` as a valid RFC 1950 zlib stream using uncompressed DEFLATE stored
/// blocks (RFC 1951 section 3.2.4) so no compression dependency is needed.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    out.push(0x78); // CMF: deflate, 32K window
    out.push(0x01); // FLG: no dict, check bits (0x7801 % 31 == 0)
    let mut pos = 0;
    loop {
        let remain = data.len() - pos;
        let chunk_len = remain.min(65_535);
        let is_final = pos + chunk_len >= data.len();
        out.push(if is_final { 0x01 } else { 0x00 });
        let len16 = chunk_len as u16;
        out.extend_from_slice(&len16.to_le_bytes());
        out.extend_from_slice(&(!len16).to_le_bytes());
        let Some(chunk) = data.get(pos..pos + chunk_len) else {
            break;
        };
        out.extend_from_slice(chunk);
        pos += chunk_len;
        if is_final {
            break;
        }
    }
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in data {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    let adler = (s2 << 16) | s1;
    out.extend_from_slice(&adler.to_be_bytes());
    out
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
        let (label, resp) = handle(
            Subdomain::Discovery,
            &req,
            "/v2/client/pc/steam/testtitle/authentication",
        )
        .expect("handled");
        assert_eq!(label, "discovery.client");
        assert_eq!(resp.status, 200);
        let parsed = Json::parse(resp.body_str()).expect("valid json");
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

    #[test]
    fn sparktms_cfg_synthesizes_valid_ue_zlib_container() {
        let req = Request {
            method: "GET".into(),
            path: "/sparktms/testtitle/pc/steam/TestTMS-prod.cfg".into(),
            headers: vec![
                ("Accept".into(), "application/octet-stream".into()),
                ("User-Agent".into(), "TestGame/BUILD-1 Windows/10.0".into()),
            ],
            body: Vec::new(),
        };
        let (label, resp) = handle(Subdomain::Cdn, &req, &req.path).expect("handled");
        assert_eq!(label, "discovery.sparktms");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.content_type, "application/octet-stream");
        assert!(!resp.body.is_empty());

        let bytes = build_spark_tms_cfg(&req, &req.path);
        assert!(bytes.len() > 64);
        let uncomp = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let count = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let tag = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        assert_eq!(count, 1);
        assert_eq!(tag, 0x9E2A_83C1);
        assert!(uncomp > 100);
        assert_eq!(&bytes[56..58], &[0x78, 0x01]);
        // Stored zlib block begins at byte 56 + 2 (zlib header) + 5 (stored block header).
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("%ENV%"), "unsubstituted %ENV% in Spark.ini");
        assert!(text.contains("discovery-prod.services.gearboxsoftware.com"));
        assert!(text.contains("account-prod.services.gearboxsoftware.com"));
        assert!(text.contains("cdn-qa.services.gearboxsoftware.com/prod"));
    }

    #[test]
    fn other_binary_cdn_assets_return_empty_404_not_json() {
        let req = Request {
            method: "GET".into(),
            path: "/assets/testtitle/banner.bin".into(),
            headers: vec![("Accept".into(), "application/octet-stream".into())],
            body: Vec::new(),
        };
        let (label, resp) = handle(Subdomain::Cdn, &req, &req.path).expect("handled");
        assert_eq!(label, "discovery.cdn.binary");
        assert_eq!(resp.status, 404);
        assert!(resp.body.is_empty());
    }
}
