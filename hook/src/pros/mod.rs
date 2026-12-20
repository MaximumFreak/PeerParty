//! Prism Ray Online Services (PROS / Hydra 5) local LAN stand-in.
//!
//! Answers PROS / Hydra 5 gRPC-over-HTTP/TLS services (`GlobalEndpointDispatcherApi`,
//! `AuthorizationApi`, `ProsSdkConfigurationApi`, `HydraSdkConfigurationApi`,
//! `PresenceApi`, `FriendServiceApi`, `AsyncMessagingApi`, `AbstractDataApi`,
//! `ProsLeaderboardsApi`, `RatingApi`, and auxiliary telemetry/account/turn stubs)
//! plus the binary Protobuf Push WebSocket (`wss://push.prismray.io/...`) over
//! PeerParty's local HTTPS/WSS server. Parties, game sessions, join codes, chat, and
//! P2P/Redstone signaling run over PeerParty's LAN engine; `AbstractDataApi` persists
//! per-player on disk; entitlement and economy endpoints are strictly refused (`LEGAL.md`).

pub(crate) mod auth;
pub(crate) mod config;
pub(crate) mod pb;
pub(crate) mod presence;
pub(crate) mod push_ws;
pub(crate) mod storage;

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::HookConfig;
use crate::https::{HttpResponse, HttpsService, Request, SchannelService};
use crate::net::dns::DnsService;

/// Default PROS / Hydra Global Endpoint Dispatcher (EDS) TLS port.
const EDS_PORT: u16 = 11702;

/// PeerParty LAN lobby namespaces for PROS game sessions and parties.
pub const SESSION_NS: &str = "pros.session";
pub const PARTY_NS: &str = "pros.party";

/// PeerParty LAN P2P channel socket names for PROS realtime traffic.
pub const SIG_SOCK: &str = "pros:sig";
pub const CHAT_SOCK: &str = "pros:chat";
pub const INVITE_SOCK: &str = "pros:invite";

/// Wildcard SANs covering PROS (`*.prismray.io`) and Hydra (`*.hydrapi.net`) plus any
/// custom hosts configured via `PEERPARTY_PROS_HOSTS` or `config.json`.
fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "*.prismray.io",
        "*.hydrapi.net",
        "global-eds.prismray.io",
        "local.prismray.io",
        "push.prismray.io",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// PROS / Hydra gRPC and Push WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: HttpsService = HttpsService {
    name: "pros",
    cert_names,
    is_host: config::is_host,
    handle,
    upgrade: Some(push_ws::serve_tls),
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// PROS / Hydra clients may validate TLS through Windows SChannel.
pub static SCHANNEL: SchannelService = SchannelService {
    name: "pros",
    active_or_wanted: || active() || wanted(),
    is_active_host: |h| active() && config::is_host(h),
};

/// DNS redirection for PROS / Hydra cloud and configured custom hosts.
pub static DNS: DnsService = DnsService {
    layer: "pros",
    is_host: config::is_host,
    redirect,
};

/// Whether the PROS stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled() || crate::net::skip("pros") || crate::config::modes::official("pros")
    {
        return false;
    }
    match HookConfig::global().sdk.pros {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Ensures a listener on `<ip>:11702` (PROS Global Endpoint Dispatcher port) is bound once,
/// auto-detecting TLS vs plain HTTP and registered with `peerparty_core::own::tcp`.
fn ensure_eds_port(ip: Ipv4Addr) {
    static BOUND: OnceLock<()> = OnceLock::new();
    BOUND.get_or_init(
        || match TcpListener::bind(SocketAddrV4::new(ip, EDS_PORT)) {
            Ok(listener) => {
                if crate::https::spawn_accept_loop(
                    listener,
                    "peerparty-pros-eds-accept",
                    "peerparty-pros-eds-conn",
                    crate::https::server::serve_auto,
                ) {
                    peerparty_core::own::tcp(EDS_PORT).forever();
                    crate::log!("pros eds service on {ip}:{EDS_PORT} (HTTPS/HTTP)");
                }
            }
            Err(e) => {
                crate::log!("pros eds service could not listen on {ip}:{EDS_PORT}: {e}");
            }
        },
    );
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the PROS stand-in has redirected a host in this process.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Redirects PROS / Hydra hosts to PeerParty's local loopback HTTPS/WSS/11702 server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("pros")
        || crate::config::modes::official("pros")
        || HookConfig::global().sdk.pros == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    ACTIVE.store(true, Ordering::Release);
    ensure_eds_port(ip);
    push_ws::ensure_pump();
    Some(ip.to_string())
}

/// Parses `/<Service>/<Method>` from a gRPC HTTP path (ignoring query strings and
/// duplicate slashes).
fn split_grpc_path(path: &str) -> Option<(&str, &str)> {
    let clean = path.split('?').next().unwrap_or(path);
    let mut segs = clean.split('/').filter(|s| !s.is_empty());
    let service = segs.next()?;
    let method = segs.next()?;
    Some((service, method))
}

/// Dispatches an unframed Protobuf payload for `(service, method)` and returns the
/// serialized Protobuf response. Matches on the trailing gRPC service interface name so
/// both `Pros.Global.Api.*`, `Pros.Api.*`, and `Hydra.Api.*` namespace prefixes route cleanly.
fn dispatch_rpc(service: &str, method: &str, body: &[u8]) -> Vec<u8> {
    let iface = service.rsplit('.').next().unwrap_or(service);
    match iface {
        "GlobalEndpointDispatcherApi" => auth::handle_get_environment_info(body),
        "AuthorizationApi" => auth::handle_authorization(method, body),
        "ProsSdkConfigurationApi" | "HydraSdkConfigurationApi" => match method {
            "GetMaintenanceInfo" | "GetServerMaintenanceInfo" => {
                auth::handle_get_maintenance_info()
            }
            _ => auth::handle_get_configuration(body),
        },
        "AbstractDataApi" => storage::handle_abstract_data(method, body),
        "ProsLeaderboardsApi" | "RatingApi" => storage::handle_leaderboards_or_rating(method, body),
        "PresenceApi" => presence::handle_presence(method, body),
        "FriendServiceApi" => presence::handle_friends(method, body),
        "AsyncMessagingApi" => presence::handle_messaging(method, body),
        _ => auth::handle_auxiliary(service, method, body),
    }
}

fn grpc_resp(
    http_status: u16,
    grpc_status: &str,
    msg: Option<&str>,
    body: Vec<u8>,
) -> HttpResponse {
    let resp = HttpResponse::binary(http_status, "application/grpc", body)
        .with_header("grpc-status", grpc_status);
    match msg {
        Some(m) => resp.with_header("grpc-message", m),
        None => resp,
    }
}

/// Answers PROS / Hydra gRPC-over-HTTPS requests on PeerParty's local HTTPS server.
pub fn handle(req: &Request) -> HttpResponse {
    if auth::is_store_or_entitlement_path(&req.path) {
        return grpc_resp(
            403,
            "7",
            Some("entitlement and economy endpoints are disabled in local play"),
            Vec::new(),
        );
    }

    let Some((service, method)) = split_grpc_path(&req.path) else {
        return grpc_resp(404, "12", Some("unimplemented"), Vec::new());
    };

    if req.body.len() > pb::MAX_GRPC_PAYLOAD + 5 {
        return grpc_resp(
            413,
            "8",
            Some("payload exceeds maximum gRPC frame size"),
            Vec::new(),
        );
    }

    let is_grpc_ct = req
        .header("content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/grpc"));
    let payload = match pb::grpc_unframe(&req.body) {
        Some(p) => p,
        None if is_grpc_ct || req.body.len() > pb::MAX_GRPC_PAYLOAD => {
            return if req.body.first() == Some(&1) {
                grpc_resp(
                    400,
                    "12",
                    Some("compressed gRPC frames are unsupported"),
                    Vec::new(),
                )
            } else {
                grpc_resp(
                    400,
                    "3",
                    Some("malformed or truncated gRPC frame"),
                    Vec::new(),
                )
            };
        }
        None => &req.body,
    };
    let resp_pb = dispatch_rpc(service, method, payload);
    let framed = pb::grpc_frame(&resp_pb);
    crate::log::throttled_key(("pros rpc", service, method), 2, |n| {
        crate::log!(
            "pros rpc {service}/{method} n={n} host={} in={} out={}",
            req.header("Host").unwrap_or("-"),
            payload.len(),
            resp_pb.len()
        );
    });
    grpc_resp(200, "0", None, framed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_req(path: &str, body: Vec<u8>) -> Request {
        Request {
            method: "POST".to_string(),
            path: path.to_string(),
            headers: Vec::new(),
            body,
        }
    }

    #[test]
    fn refuses_entitlement_and_economy_rpcs_with_403() {
        let r1 = handle(&make_req(
            "/Pros.Api.Entitlement.EntitlementApi/GetEntitlements",
            pb::grpc_frame(&[]),
        ));
        assert_eq!(r1.status, 403);
        assert_eq!(r1.content_type, "application/grpc");
        assert_eq!(r1.header("grpc-status"), Some("7"));

        let r2 = handle(&make_req(
            "/Hydra.Api.User.EconomyApi/GetUserBalances",
            pb::grpc_frame(&[]),
        ));
        assert_eq!(r2.status, 403);
        assert_eq!(r2.content_type, "application/grpc");
        assert_eq!(r2.header("grpc-status"), Some("7"));
    }

    #[test]
    fn handles_bootstrap_and_sign_in_rpcs() {
        let r1 = handle(&make_req(
            "/Hydra.Api.GlobalEndpointDispatcher.GlobalEndpointDispatcherApi/GetEnvironmentInfo",
            pb::grpc_frame(&[]),
        ));
        assert_eq!(r1.status, 200);
        assert_eq!(r1.content_type, "application/grpc");
        assert_eq!(r1.header("grpc-status"), Some("0"));

        let r2 = handle(&make_req(
            "/Hydra.Api.Authorization.AuthorizationApi/SignInSteam",
            pb::grpc_frame(&[]),
        ));
        assert_eq!(r2.status, 200);
        assert_eq!(r2.header("grpc-status"), Some("0"));

        // Pros.Global.Api.* and Pros.Api.SdkConfiguration.* namespace variants route cleanly.
        let env_resp = dispatch_rpc(
            "Pros.Global.Api.GlobalEndpointDispatcher.GlobalEndpointDispatcherApi",
            "GetEnvironmentInfo",
            &[],
        );
        assert!(!env_resp.is_empty());

        let auth_resp = dispatch_rpc("Pros.Global.Api.Auth.AuthorizationApi", "SignInSteam", &[]);
        assert!(!auth_resp.is_empty());

        let maint_resp = dispatch_rpc(
            "Pros.Api.SdkConfiguration.ProsSdkConfigurationApi",
            "GetMaintenanceInfo",
            &[],
        );
        let mut r = pb::PbReader::new(&maint_resp);
        let mut refresh = 0i32;
        while let Some((f, wire)) = r.next_tag() {
            if f == 1 && wire == pb::WIRE_VARINT {
                refresh = r.read_i32().unwrap();
            } else {
                r.skip(wire);
            }
        }
        assert_eq!(refresh, 3600);
    }

    #[test]
    fn rejects_malformed_compressed_and_oversized_grpc_frames() {
        let mut compressed = make_req(
            "/Hydra.Api.Authorization.AuthorizationApi/SignInSteam",
            vec![1, 0, 0, 0, 1, 0xAA],
        );
        compressed
            .headers
            .push(("Content-Type".to_string(), "application/grpc".to_string()));
        let rc = handle(&compressed);
        assert_eq!(rc.status, 400);
        assert_eq!(rc.header("grpc-status"), Some("12"));

        let mut truncated = make_req(
            "/Hydra.Api.Authorization.AuthorizationApi/SignInSteam",
            vec![0, 0, 0, 0, 10, 1, 2],
        );
        truncated.headers.push((
            "Content-Type".to_string(),
            "application/grpc+proto".to_string(),
        ));
        let rt = handle(&truncated);
        assert_eq!(rt.status, 400);
        assert_eq!(rt.header("grpc-status"), Some("3"));

        let oversized = make_req(
            "/Hydra.Api.Authorization.AuthorizationApi/SignInSteam",
            vec![0u8; pb::MAX_GRPC_PAYLOAD + 6],
        );
        let ro = handle(&oversized);
        assert_eq!(ro.status, 413);
        assert_eq!(ro.header("grpc-status"), Some("8"));
    }
}
