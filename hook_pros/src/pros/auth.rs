//! PROS / Hydra 5 authentication, Global Endpoint Dispatcher, SDK configuration,
//! identity helpers, and strict entitlement/economy refusal (`LEGAL.md`).

use std::sync::OnceLock;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::hex;
use crate::util::time::unix_now;

use super::pb::{
    PbReader, PbWriter, ServiceIdentity, ServiceVersion, WIRE_LEN, WIRE_VARINT, decode_title_id,
    encode_endpoint_info,
};

/// Local HTTPS/gRPC endpoint host returned in `EndpointInfo`.
pub const LOCAL_API_HOST: &str = "local.prismray.io";
/// Local WSS Push endpoint host returned in `EndpointInfo`.
pub const LOCAL_PUSH_HOST: &str = "push.prismray.io";
/// Standard HTTPS/WSS port for local endpoints.
pub const LOCAL_PORT: i32 = 443;
/// Token and configuration refresh cadence (1 hour).
const REFRESH_AFTER_SECS: i32 = 3600;
/// Maximum title ID length kept in memory.
const MAX_TITLE_ID_LEN: usize = 128;

/// `EndpointStatus` enum values from Hydra SDK configuration proto.
const ENDPOINT_STATUS_DISABLED: i32 = 1;
const ENDPOINT_STATUS_ENABLED: i32 = 2;

/// `EnvironmentStatus` enum value (`ENVIRONMENT_STATUS_READY = 1`).
const ENVIRONMENT_STATUS_READY: i32 = 1;

/// `UserIdentityType` enum value (`USER_IDENTITY_TYPE_PURE_USER_ID = 1`).
const USER_IDENTITY_TYPE_PURE_USER_ID: i32 = 1;

/// `Provider` enum values from Hydra authorization proto.
const PROVIDER_STEAM: i32 = 0;
const PROVIDER_EOS: i32 = 1;
const PROVIDER_HYDRA: i32 = 100;

struct AuthState {
    title_id: String,
    kernel_session_id: String,
    provider: i32,
}

impl Default for AuthState {
    fn default() -> Self {
        Self {
            title_id: "peerparty-pros".to_string(),
            kernel_session_id: "pp-ksiva-local".to_string(),
            provider: PROVIDER_STEAM,
        }
    }
}

fn auth_state() -> &'static Mutex<AuthState> {
    static STATE: OnceLock<Mutex<AuthState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pros.auth", AuthState::default()))
}

/// Deterministic 32-character lowercase hex PROS/Hydra user ID from a `PeerId`.
pub fn peer_user_id(peer: PeerId) -> String {
    hex(&peer.0)
}

/// Reverses `peer_user_id` (also accepts hyphenated UUIDs).
pub fn peer_from_user_id(raw: &str) -> Option<PeerId> {
    let hex_only: String = raw.chars().filter(|c| *c != '-').collect();
    if hex_only.len() != 32 || !hex_only.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex_only[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(PeerId(bytes))
}

/// Returns `(user_id, display_name)` for the local PeerParty player.
pub fn local_identity() -> (String, String) {
    let (peer, default_name) = if let Some(lan) = crate::net::lan() {
        (lan.me(), lan.name().to_string())
    } else {
        (PeerId([0x50; 16]), "Player".to_string())
    };
    let name = if default_name.trim().is_empty() {
        "Player".to_string()
    } else {
        default_name
    };
    (peer_user_id(peer), name)
}

/// Records the active `title_id` from bootstrap/auth requests.
pub fn note_title_id(raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TITLE_ID_LEN {
        return;
    }
    let mut st = lock_ordered(auth_state(), LockLevel::SdkState, "pros.auth");
    st.title_id = trimmed.to_string();
}

/// Active title ID captured from the game's bootstrap/sign-in calls.
pub fn active_title_id() -> String {
    lock_ordered(auth_state(), LockLevel::SdkState, "pros.auth")
        .title_id
        .clone()
}

/// Local kernel session ID (KSIVA) returned in `UserContextData`.
pub fn kernel_session_id() -> String {
    let (uid, _) = local_identity();
    let short = &uid[..uid.len().min(8)];
    format!("pp-{short}")
}

/// Percent-decodes ASCII `%XX` sequences in a URL path segment.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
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
        out.push(bytes[i]);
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

/// Shared commerce/entitlement keyword denylist (`LEGAL.md`).
fn is_blocked_commerce_name(lower: &str) -> bool {
    lower.contains("entitlement")
        || lower.contains("economy")
        || lower.contains("offer")
        || lower.contains("store")
        || lower.contains("purchase")
        || lower.contains("payment")
        || lower.contains("billing")
        || lower.contains("iap")
        || lower.contains("wallet")
        || lower.contains("commerce")
        || lower.contains("shop")
        || lower.contains("dlc")
        || lower.contains("license")
        || lower.contains("licence")
        || lower.contains("redeem")
        || lower.contains("voucher")
        || lower.contains("checkout")
}

/// Returns true for entitlement, economy, offer, store, or IAP gRPC service or method
/// paths that must be strictly refused in local play (`LEGAL.md`).
///
/// Normalizes percent-encoding (including `%2f`), case, and duplicate slashes so variants
/// like `//Pros.Api.Entitlement.EntitlementApi/...`, `/%50ros.Api.Entitlement...`,
/// `/./Pros.Api.Entitlement...`, or method-level entitlement/offer RPCs cannot bypass
/// refusal.
pub fn is_store_or_entitlement_path(path: &str) -> bool {
    let path_no_query = path.split('?').next().unwrap_or(path);
    let decoded = percent_decode(path_no_query).to_ascii_lowercase();
    decoded
        .split('/')
        .filter(|s| !s.is_empty())
        .any(is_blocked_commerce_name)
}

/// Whether a requested Hydra/PROS `ServiceIdentity` name refers to an entitlement,
/// economy, or offer service that must be reported as `ENDPOINT_STATUS_DISABLED`.
fn is_disabled_service_name(name: &str) -> bool {
    is_blocked_commerce_name(&name.to_ascii_lowercase())
}

/// Hostname to advertise for a given Hydra/PROS service name.
fn host_for_service(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("push") {
        LOCAL_PUSH_HOST
    } else {
        LOCAL_API_HOST
    }
}

/// Encodes `UserContext` (`1: UserContextData; 2: bytes signature`).
pub fn encode_user_context(user_id: &str, title_id: &str) -> Vec<u8> {
    let mut data = PbWriter::new();
    data.write_string(1, user_id);
    data.write_string(2, title_id);
    data.write_string(3, "pc");
    data.write_string(4, &kernel_session_id());
    data.write_string(5, "peerparty");
    data.write_i32(6, USER_IDENTITY_TYPE_PURE_USER_ID);
    data.write_string(7, user_id);
    let data_bytes = data.into_bytes();

    let mut ctx = PbWriter::new();
    ctx.write_message_always(1, &data_bytes);
    ctx.write_bytes(2, b"peerparty-local-sig");
    ctx.into_bytes()
}

/// Encodes `HydraRequestContext` (`1: string token`).
fn encode_request_context(user_id: &str) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_string(1, &format!("pp-token-{user_id}"));
    w.into_bytes()
}

/// Handles `Hydra.Api.GlobalEndpointDispatcher.GlobalEndpointDispatcherApi/GetEnvironmentInfo`.
pub fn handle_get_environment_info(body: &[u8]) -> Vec<u8> {
    let mut auth_svc = ServiceIdentity {
        name: "Authorization".to_string(),
        version: ServiceVersion {
            major: 1,
            minor: 0,
            hash: String::new(),
        },
    };
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        match (f, wire) {
            (1, WIRE_LEN) => {
                if let Some(b) = r.read_bytes() {
                    let parsed = ServiceIdentity::decode(b);
                    if !parsed.name.is_empty() {
                        auth_svc = parsed;
                    }
                }
            }
            (2, WIRE_LEN) => {
                if let Some(b) = r.read_bytes()
                    && let Some(tid) = decode_title_id(b)
                {
                    note_title_id(&tid);
                }
            }
            _ => {
                if r.skip(wire).is_none() {
                    break;
                }
            }
        }
    }

    let ep = encode_endpoint_info(&auth_svc, LOCAL_API_HOST, LOCAL_PORT, 0);
    let mut env = PbWriter::new();
    env.write_string(1, "peerparty-local");
    env.write_i32(2, ENVIRONMENT_STATUS_READY);
    env.write_message_always(3, &ep);
    let env_bytes = env.into_bytes();

    let mut resp = PbWriter::new();
    resp.write_i64(1, unix_now());
    resp.write_message_always(2, &env_bytes);
    resp.into_bytes()
}

struct ParsedSignInData {
    title_id: Option<String>,
    versions: Vec<ServiceIdentity>,
    build_platform: i32,
}

fn parse_sign_in_data(raw: &[u8]) -> ParsedSignInData {
    let mut out = ParsedSignInData {
        title_id: None,
        versions: Vec::new(),
        build_platform: 1, // WIN64
    };
    let mut r = PbReader::new(raw);
    while let Some((f, wire)) = r.next_tag() {
        match (f, wire) {
            (1, WIRE_LEN) => {
                if let Some(b) = r.read_bytes() {
                    out.title_id = decode_title_id(b);
                }
            }
            (2, WIRE_LEN) => {
                if let Some(b) = r.read_bytes() {
                    let svc = ServiceIdentity::decode(b);
                    if !svc.name.is_empty() {
                        out.versions.push(svc);
                    }
                }
            }
            (4, WIRE_VARINT) => {
                if let Some(p) = r.read_i32()
                    && p > 0
                {
                    out.build_platform = p;
                }
            }
            _ => {
                if r.skip(wire).is_none() {
                    break;
                }
            }
        }
    }
    out
}

fn provider_for_method(method: &str) -> i32 {
    if method.contains("Epic") {
        PROVIDER_EOS
    } else if method.contains("Hydra") {
        PROVIDER_HYDRA
    } else {
        PROVIDER_STEAM
    }
}

/// Handles `Hydra.Api.Authorization.AuthorizationApi/*`.
pub fn handle_authorization(method: &str, body: &[u8]) -> Vec<u8> {
    let (user_id, _) = local_identity();

    if method == "SignOutUser" {
        return Vec::new();
    }

    if method == "RefreshUser" {
        let req_ctx = encode_request_context(&user_id);
        let mut resp = PbWriter::new();
        resp.write_message_always(1, &req_ctx);
        resp.write_i32(2, REFRESH_AFTER_SECS);
        return resp.into_bytes();
    }

    // Parse SignInData: field 2 for SignInSecondaryRequest, field 1 for all other SignIn*Request.
    let data_field = if method == "SignInSecondary" { 2 } else { 1 };
    let mut sign_in_data = ParsedSignInData {
        title_id: None,
        versions: Vec::new(),
        build_platform: 1,
    };
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == data_field && wire == WIRE_LEN {
            if let Some(b) = r.read_bytes() {
                sign_in_data = parse_sign_in_data(b);
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    if let Some(tid) = sign_in_data.title_id.as_deref() {
        note_title_id(tid);
    }
    let provider = provider_for_method(method);
    let ksiva = format!("pp-{}", &user_id[..user_id.len().min(8)]);
    {
        let mut st = lock_ordered(auth_state(), LockLevel::SdkState, "pros.auth");
        st.provider = provider;
        st.kernel_session_id = ksiva;
    }

    let title_id = active_title_id();
    let req_ctx = encode_request_context(&user_id);
    let user_ctx = encode_user_context(&user_id, &title_id);
    let now = unix_now();

    // Direct ticket/code sign-in responses put request_context & endpoints at the top level.
    if matches!(
        method,
        "SignInHydraAuthTicket" | "SignInStandaloneCode" | "SignInTool"
    ) {
        let mut resp = PbWriter::new();
        resp.write_message_always(1, &req_ctx);
        for svc in &sign_in_data.versions {
            if !is_disabled_service_name(&svc.name) {
                let ep = encode_endpoint_info(svc, host_for_service(&svc.name), LOCAL_PORT, 0);
                resp.write_message(2, &ep);
            }
        }
        resp.write_i64(3, now);
        resp.write_i64(4, now + i64::from(REFRESH_AFTER_SECS));
        return resp.into_bytes();
    }

    // Build inner SignInResponse.
    let mut inner = PbWriter::new();
    inner.write_message_always(1, &req_ctx);
    inner.write_message_always(2, &user_ctx);
    for svc in &sign_in_data.versions {
        if !is_disabled_service_name(&svc.name) {
            let ep = encode_endpoint_info(svc, host_for_service(&svc.name), LOCAL_PORT, 0);
            inner.write_message(3, &ep);
        }
    }
    inner.write_i64(4, now);
    inner.write_i32(5, REFRESH_AFTER_SECS);
    inner.write_string(6, &format!("pp-ext-{user_id}"));
    inner.write_i32(9, provider);
    inner.write_i32(10, sign_in_data.build_platform);
    let inner_bytes = inner.into_bytes();

    // Wrap in SignIn*Response { 1: SignInResponse data }.
    let mut outer = PbWriter::new();
    outer.write_message_always(1, &inner_bytes);
    outer.into_bytes()
}

/// Handles `Pros.Api.SdkConfiguration.ProsSdkConfigurationApi/GetMaintenanceInfo` and
/// `GetServerMaintenanceInfo` (`1: int32 refresh_after_seconds; 2: repeated MaintenanceInfo`).
pub fn handle_get_maintenance_info() -> Vec<u8> {
    let mut resp = PbWriter::new();
    resp.write_i32(1, REFRESH_AFTER_SECS);
    resp.into_bytes()
}

/// Handles `Pros.Api.SdkConfiguration.ProsSdkConfigurationApi/GetConfiguration` and
/// `Hydra.Api.SdkConfiguration.HydraSdkConfigurationApi/GetConfiguration`.
pub fn handle_get_configuration(body: &[u8]) -> Vec<u8> {
    let mut versions: Vec<ServiceIdentity> = Vec::new();
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == 2 && wire == WIRE_LEN {
            if let Some(b) = r.read_bytes() {
                let svc = ServiceIdentity::decode(b);
                if !svc.name.is_empty() {
                    versions.push(svc);
                }
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    let mut api_eps = PbWriter::new();
    for svc in &versions {
        let disabled = is_disabled_service_name(&svc.name);
        let status = if disabled {
            ENDPOINT_STATUS_DISABLED
        } else {
            ENDPOINT_STATUS_ENABLED
        };
        let ep = encode_endpoint_info(svc, host_for_service(&svc.name), LOCAL_PORT, 0);
        let mut info = PbWriter::new();
        info.write_message_always(1, &ep);
        info.write_i32(2, status);
        api_eps.write_message_always(1, &info.into_bytes());
    }
    let api_eps_bytes = api_eps.into_bytes();

    let mut resp = PbWriter::new();
    resp.write_message_always(1, &api_eps_bytes);
    resp.write_i32(3, REFRESH_AFTER_SECS);
    resp.into_bytes()
}

/// Handles auxiliary non-multiplayer PROS / Hydra services (`AccountApi`, `UserApi`,
/// `UserBansApi`, `PrivacyServiceApi`, `ProfanityFilterApi`, `TelemetryApi`, `FactsApi`,
/// `GameConfigurationApi`, `BannerApi`, `TimeLimitedEventsApi`, `CrossSaveApi`,
/// `SessionControlClientApi`, `TurnApi`).
pub fn handle_auxiliary(service: &str, method: &str, _body: &[u8]) -> Vec<u8> {
    if service == "Pros.Api.Account.AccountApi" && method == "GetAccountStatus" {
        let mut w = PbWriter::new();
        // Field 1: is_linked = false (local play without cloud account linking)
        w.write_bool(1, false);
        return w.into_bytes();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_user_id_round_trips() {
        let p = PeerId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba,
            0xdc, 0xfe,
        ]);
        let id = peer_user_id(p);
        assert_eq!(id, "0123456789abcdef1032547698badcfe");
        assert_eq!(peer_from_user_id(&id), Some(p));
        assert_eq!(
            peer_from_user_id("01234567-89ab-cdef-1032-547698badcfe"),
            Some(p)
        );
        assert_eq!(peer_from_user_id("not-a-peer"), None);
    }

    #[test]
    fn refuses_entitlement_and_economy_paths_even_when_obfuscated() {
        assert!(is_store_or_entitlement_path(
            "/Pros.Api.Entitlement.EntitlementApi/GetEntitlements"
        ));
        assert!(is_store_or_entitlement_path(
            "//pros.api.entitlement.entitlementapi/Consume"
        ));
        assert!(is_store_or_entitlement_path(
            "/%50ros.Api.Entitlement.EntitlementApi/GetEntitlements"
        ));
        assert!(is_store_or_entitlement_path(
            "/Hydra.Api.User.EconomyApi/GetUserBalances"
        ));
        assert!(is_store_or_entitlement_path(
            "/Hydra.Api.User.%45conomyApi/ProcessTransaction"
        ));
        assert!(is_store_or_entitlement_path(
            "/./Pros.Api.Entitlement.EntitlementApi/GetEntitlements"
        ));
        assert!(is_store_or_entitlement_path(
            "/%2fPros.Api.Offer.OfferApi/GetOffers"
        ));
        assert!(is_store_or_entitlement_path(
            "/Hydra.Api.User.UserApi/GetEntitlements"
        ));
        assert!(is_store_or_entitlement_path(
            "/Pros.Api.Account.AccountApi/RedeemOffer"
        ));
        assert!(!is_store_or_entitlement_path(
            "/Hydra.Api.Presence.PresenceApi/Connect"
        ));
        assert!(!is_store_or_entitlement_path(
            "/Hydra.Api.AbstractData.AbstractDataApi/GetData"
        ));
    }

    #[test]
    fn get_environment_info_returns_ready_local_endpoint() {
        let mut req = PbWriter::new();
        let svc = ServiceIdentity {
            name: "Authorization".to_string(),
            version: ServiceVersion {
                major: 5,
                minor: 2,
                hash: "h".to_string(),
            },
        };
        req.write_message_always(1, &svc.encode());
        let mut tid = PbWriter::new();
        tid.write_string(1, "title-test-1");
        req.write_message_always(2, &tid.into_bytes());

        let resp = handle_get_environment_info(&req.into_bytes());
        assert!(!resp.is_empty());
        assert_eq!(active_title_id(), "title-test-1");
    }

    #[test]
    fn get_configuration_marks_entitlement_and_economy_disabled() {
        let mut req = PbWriter::new();
        for name in ["Presence", "Push", "Entitlement", "Economy"] {
            let svc = ServiceIdentity {
                name: name.to_string(),
                version: ServiceVersion::default(),
            };
            req.write_message_always(2, &svc.encode());
        }
        let resp = handle_get_configuration(&req.into_bytes());
        let mut r = PbReader::new(&resp);
        let mut statuses = Vec::new();
        while let Some((f, wire)) = r.next_tag() {
            if f == 1 && wire == WIRE_LEN {
                let eps_bytes = r.read_bytes().unwrap();
                let mut er = PbReader::new(eps_bytes);
                while let Some((ef, ewire)) = er.next_tag() {
                    if ef == 1 && ewire == WIRE_LEN {
                        let info_bytes = er.read_bytes().unwrap();
                        let mut ir = PbReader::new(info_bytes);
                        let mut svc_name = String::new();
                        let mut status = 0;
                        while let Some((ifield, iwire)) = ir.next_tag() {
                            match (ifield, iwire) {
                                (1, WIRE_LEN) => {
                                    let ep_b = ir.read_bytes().unwrap();
                                    let mut epr = PbReader::new(ep_b);
                                    while let Some((epf, epw)) = epr.next_tag() {
                                        if epf == 1 && epw == WIRE_LEN {
                                            svc_name =
                                                ServiceIdentity::decode(epr.read_bytes().unwrap())
                                                    .name;
                                        } else {
                                            epr.skip(epw);
                                        }
                                    }
                                }
                                (2, WIRE_VARINT) => status = ir.read_i32().unwrap(),
                                _ => {
                                    ir.skip(iwire);
                                }
                            }
                        }
                        statuses.push((svc_name, status));
                    } else {
                        er.skip(ewire);
                    }
                }
            } else {
                r.skip(wire);
            }
        }
        assert_eq!(
            statuses,
            vec![
                ("Presence".to_string(), ENDPOINT_STATUS_ENABLED),
                ("Push".to_string(), ENDPOINT_STATUS_ENABLED),
                ("Entitlement".to_string(), ENDPOINT_STATUS_DISABLED),
                ("Economy".to_string(), ENDPOINT_STATUS_DISABLED),
            ]
        );
    }
}
