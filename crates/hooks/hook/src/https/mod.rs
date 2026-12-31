//! PeerParty's local HTTPS server, which the stand-ins for web services answer on: the
//! game's lookups of a service's host resolve to this process's loopback address
//! (127.80.x.y, from the process id), where TLS (tls.rs) with a certificate made for
//! the services' names, trusted inside this game only, carries HTTP/1.1 (server.rs).
//! Each request goes to the service its `Host` header names (`HttpsService`, listed in
//! hub/mod.rs `HTTPS`).
//!
//! - tls.rs: the certificate, the server side of SChannel, and the crypt32 hooks that
//!   make the game trust that one certificate.
//! - server.rs: requests and answers, routed by Host.
//! - client.rs: the client side, for the few requests passed on to a real service.

pub(crate) mod client;
pub(crate) mod learn;
pub(crate) mod server;
mod state;
pub(crate) mod tls;

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};

pub(crate) use server::Request;
use state::{MAX_CONNECTIONS, STATE};

use crate::log;
pub use crate::service_types::{HttpsService, SchannelService};
use crate::sys::pe::Export;

static SERVICES: std::sync::OnceLock<&'static [&'static HttpsService]> = std::sync::OnceLock::new();
static SCHANNEL_SERVICES: std::sync::OnceLock<&'static [&'static SchannelService]> =
    std::sync::OnceLock::new();

/// Registers the static HTTPS service table once from `hub::init_tables`.
pub(crate) fn register_services(services: &'static [&'static HttpsService]) {
    if SERVICES.set(services).is_err() {
        crate::log!("warning: https::register_services called more than once; ignoring duplicate");
    }
}

/// Registers the static SChannel service table once from `hub::init_tables`.
pub(crate) fn register_schannel_services(services: &'static [&'static SchannelService]) {
    if SCHANNEL_SERVICES.set(services).is_err() {
        crate::log!(
            "warning: https::register_schannel_services called more than once; ignoring duplicate"
        );
    }
}

/// The registered SChannel services.
pub(crate) fn schannel_services() -> &'static [&'static SchannelService] {
    SCHANNEL_SERVICES.get().copied().unwrap_or(&[])
}

/// The services, in the order requests are matched; the last answers any request whose
/// Host none of the others claims.
pub fn services() -> &'static [&'static HttpsService] {
    SERVICES.get().copied().unwrap_or(&[])
}

/// The service a request's `Host` header names, or `None` if no services are registered.
pub fn service_for(host: Option<&str>) -> Option<&'static HttpsService> {
    let all = services();
    host.and_then(|h| all.iter().find(|s| (s.is_host)(h)))
        .or_else(|| all.last())
        .copied()
}

/// Every name the certificate carries, each once.
pub fn cert_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for s in services() {
        for n in (s.cert_names)() {
            if !names.contains(&n) {
                names.push(n);
            }
        }
    }
    names
}

/// Every name the certificate carries, including dynamically learned BaaS hosts.
pub fn cert_names_owned() -> Vec<String> {
    let mut names: Vec<String> = cert_names().into_iter().map(str::to_string).collect();
    for host in learn::all_learned_hosts() {
        if !names.contains(&host) {
            names.push(host);
        }
    }
    names
}

/// The loopback addresses this process may listen on, its own first: 127.80-95.x.y from
/// its process id (unique for ids below 2^20, Windows' are far below that), then the
/// ones after it, in case another process has it (an id wrapped round, or .0 taken as
/// .1).
fn addresses() -> impl Iterator<Item = Ipv4Addr> {
    let pid = std::process::id();
    let first = (pid & 0xF_FFFF).max(1);
    (0..64u32).map(move |i| {
        let n = (first + i) & 0xF_FFFF;
        let n = if n & 0xFF == 0 { n | 1 } else { n };
        Ipv4Addr::new(127, 80 + (n >> 16) as u8, (n >> 8) as u8, n as u8)
    })
}

/// Whether the server is up: then the game's web services are PeerParty's (PlayFab's
/// entity for every player is the one their PeerParty id gives, `playfab::entity_of`).
pub fn serving() -> bool {
    STATE.server.get().is_some_and(|s| s.is_some())
}

/// Starts the server (once) and returns its address: the first service a lookup is
/// redirected for starts it, and with it the certificate check hooks.
pub fn server() -> Option<Ipv4Addr> {
    *STATE.server.get_or_init(|| {
        if !tls::ready() {
            return None;
        }
        if tls::arm_crypt32() == 1 {
            log!("https certificate check hooked (the game's web services come here now)");
        }
        // Unity's own TLS (UnityTls) checks against the ROOT store it reads, not crypt32's verdict.
        if tls::arm_root_store() == 1 {
            log!("https ROOT store reads hooked (PeerParty's certificate is listed in this game only)");
        }
        let mut last = None;
        let Some((ip, listener)) = addresses().find_map(|ip| match TcpListener::bind(SocketAddrV4::new(ip, 443)) {
            Ok(l) => Some((ip, l)),
            Err(e) => {
                last = Some((ip, e));
                None
            }
        }) else {
            if let Some((ip, e)) = last {
                log!("https service could not listen on {ip}:443 (or the addresses before it): {e}");
            }
            return None;
        };
        if !spawn_accept_loop(
            listener,
            "peerparty-https-accept",
            "peerparty-https-conn",
            server::serve,
        ) {
            return None;
        }
        // This game's alone: it answers as the player's own web services (their saved
        // data too), so the typed-IP forwarder never brings another player's connection
        // to it.
        peerparty_core::own::tcp(443).forever();
        log!("https service on https://{ip}:443 (the stand-ins' hosts resolve here)");
        // Also answer plain HTTP on port 80 on this process's loopback address for
        // cleartext service/CDN checks that hit a redirected hostname over HTTP.
        match TcpListener::bind(SocketAddrV4::new(ip, 80)) {
            Ok(http_listener) => {
                if spawn_accept_loop(
                    http_listener,
                    "peerparty-http-accept",
                    "peerparty-http-conn",
                    server::serve_plain,
                ) {
                    peerparty_core::own::tcp(80).forever();
                    log!("http service on http://{ip}:80 (cleartext stand-in calls)");
                }
            }
            Err(e) => {
                log!("http service could not listen on {ip}:80: {e}");
            }
        }
        Some(ip)
    })
}

pub(crate) fn spawn_accept_loop(
    listener: TcpListener,
    accept_name: &'static str,
    conn_name: &'static str,
    handler: fn(std::net::TcpStream),
) -> bool {
    let res = std::thread::Builder::new()
        .name(accept_name.into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                STATE.acquire_connection_slot(MAX_CONNECTIONS);
                let started = std::thread::Builder::new()
                    .name(conn_name.into())
                    .spawn(move || {
                        struct Done;
                        impl Drop for Done {
                            fn drop(&mut self) {
                                STATE.release_connection_slot();
                            }
                        }
                        let _done = Done;
                        handler(conn);
                    });
                if started.is_err() {
                    STATE.release_connection_slot();
                }
            }
        });
    if let Err(e) = res {
        log!("{accept_name}: could not start accept thread: {e}");
        return false;
    }
    true
}

/// crypt32 loaded: its certificate check is noted, to hook when the server starts; and
/// when a service's game reads the ROOT store itself (`reads_root_early`), PeerParty's
/// certificate is listed in it from now on (in this process only; tls.rs).
pub fn attach_crypt32(exports: &[Export]) -> bool {
    if !crate::net::enabled() {
        return false;
    }
    let noted = tls::note_crypt32(exports);
    tls::note_open_store(exports);
    if services().iter().any(|s| (s.reads_root_early)()) {
        tls::preseed_ca_bundle_env();
        if tls::arm_root_store() == 1 {
            log!(
                "tls: ROOT store reads hooked (PeerParty's certificate is listed in this game only)"
            );
        }
    }
    noted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_go_to_the_service_their_host_names() {
        crate::register_host_services();
        assert_eq!(
            service_for(Some("Lobby.Services.Api.Unity.Com:443"))
                .expect("service")
                .name,
            "ugs"
        );
        assert_eq!(
            service_for(Some("title-pc-auth3.prod.demonware.net"))
                .expect("service")
                .name,
            "demonware"
        );
        assert_eq!(
            service_for(Some("discovery.services.gearboxsoftware.com"))
                .expect("service")
                .name,
            "shift"
        );
        assert_eq!(
            service_for(Some("social.xboxlive.com"))
                .expect("service")
                .name,
            "xboxlive"
        );
        assert_eq!(
            service_for(Some("a3cac.playfabapi.com"))
                .expect("service")
                .name,
            "playfab"
        );
        assert_eq!(
            service_for(Some("api.steampowered.com"))
                .expect("service")
                .name,
            "steam"
        );
        assert_eq!(
            service_for(Some("game.heroiclabs.com:7350"))
                .expect("service")
                .name,
            "nakama"
        );
        assert_eq!(
            service_for(Some("studio-game.prod.gamingservices.accelbyte.io"))
                .expect("service")
                .name,
            "accelbyte"
        );
        assert_eq!(
            service_for(Some("global-eds.prismray.io"))
                .expect("service")
                .name,
            "pros"
        );
        assert_eq!(
            service_for(Some("local.prismray.io:443"))
                .expect("service")
                .name,
            "pros"
        );
        assert_eq!(
            service_for(Some("api.prod.coherence.io"))
                .expect("service")
                .name,
            "coherence"
        );
        assert_eq!(
            service_for(Some("coherence.io:443")).expect("service").name,
            "coherence"
        );
        assert_eq!(
            service_for(Some("api.lootlocker.io"))
                .expect("service")
                .name,
            "lootlocker"
        );
        assert_eq!(
            service_for(Some("11aaa11.api.lootlocker.io:443"))
                .expect("service")
                .name,
            "lootlocker"
        );
        assert_eq!(
            service_for(Some("api.lootlocker.com"))
                .expect("service")
                .name,
            "lootlocker"
        );
        assert_eq!(
            service_for(Some("11aaa11.api.lootlocker.com:443"))
                .expect("service")
                .name,
            "lootlocker"
        );
        assert_eq!(
            service_for(Some("api.beamable.com")).expect("service").name,
            "beamable"
        );
        assert_eq!(
            service_for(Some("beamable.com:443")).expect("service").name,
            "beamable"
        );
        assert_eq!(
            service_for(Some("normcore-matcher.normcore.io:3000"))
                .expect("service")
                .name,
            "normcore"
        );
        assert_eq!(
            service_for(Some("normcore.io:443")).expect("service").name,
            "normcore"
        );
        assert_eq!(
            service_for(Some("us-nyc-12345.colyseus.cloud"))
                .expect("service")
                .name,
            "colyseus"
        );
        assert_eq!(
            service_for(Some("demo.colyseus.dev:443"))
                .expect("service")
                .name,
            "colyseus"
        );
        assert_eq!(
            service_for(Some("api.pragma.gg")).expect("service").name,
            "pragma"
        );
        assert_eq!(
            service_for(Some("pragma.gg:443")).expect("service").name,
            "pragma"
        );
        assert_eq!(
            service_for(Some("game.pragmaplatform.com:10000"))
                .expect("service")
                .name,
            "pragma"
        );
        assert_eq!(
            service_for(Some("wb-hydra.wbgames.com:443"))
                .expect("service")
                .name,
            "hydra"
        );
        assert_eq!(
            service_for(Some("dokken-api.wbgames.com"))
                .expect("service")
                .name,
            "hydra"
        );
        assert_eq!(
            service_for(Some("api.bethesda.net")).expect("service").name,
            "bethesda"
        );
        assert_eq!(
            service_for(Some("prod-notification-websocket.bethesda.net:443"))
                .expect("service")
                .name,
            "bethesda"
        );
        assert_eq!(
            service_for(Some("api.braincloudservers.com"))
                .expect("service")
                .name,
            "braincloud"
        );
        assert_eq!(
            service_for(Some("sharedprod.braincloudservers.com:443"))
                .expect("service")
                .name,
            "braincloud"
        );
        // RallyHere's hosts come from the game's config: none known here, so none are its.
        assert!(services().iter().any(|s| s.name == "rallyhere"));
        assert_ne!(
            service_for(Some("api.rallyhere.example"))
                .expect("service")
                .name,
            "rallyhere"
        );
        // Anything else, or no Host at all: the last one (PlayFab's API).
        assert_eq!(
            service_for(Some("www.example.com")).expect("service").name,
            "playfab"
        );
        assert_eq!(service_for(None).expect("service").name, "playfab");
        assert_eq!(services().last().unwrap().name, "playfab");
        let names = cert_names();
        for n in [
            "*.playfabapi.com",
            "playfabapi.com",
            "*.services.api.unity.com",
            "wire.unity3d.com",
            "*.heroiclabs.com",
            "*.demonware.net",
            "*.services.gearboxsoftware.com",
            "privacy.xboxlive.com",
            "api.steampowered.com",
            "*.bethesda.net",
        ] {
            assert!(names.contains(&n), "{n}");
        }
        assert_eq!(
            names.len(),
            names.iter().collect::<std::collections::HashSet<_>>().len(),
            "each once"
        );
    }

    #[test]
    fn loopback_addresses_are_this_processs_own() {
        let a: Vec<Ipv4Addr> = addresses().collect();
        assert_eq!(a.len(), 64);
        assert!(a.iter().all(|ip| ip.octets()[0] == 127
            && (80..96).contains(&ip.octets()[1])
            && ip.octets()[3] != 0));
    }

    /// Verifies in-process that the HTTPS listener responds to a TLS 1.2 ClientHello with a
    /// TLS handshake record and that the HTTP companion listener answers PlayFab's API
    /// deterministically without shelling out to PowerShell.
    #[test]
    fn answers_playfab_over_local_tls_and_http_in_process() {
        crate::register_host_services();
        use std::io::{Read, Write};
        use std::net::TcpStream;
        use std::time::Duration;

        let ip = server().expect("service started");

        // 1. Verify the TLS 1.2+ listener on port 443 accepts TCP and answers ClientHello.
        let mut tls_sock = TcpStream::connect((ip, 443)).expect("connect https");
        tls_sock
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        tls_sock
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("set write timeout");
        let sni = b"a3cac.playfabapi.com";
        let sni_list_len = (3 + sni.len()) as u16;
        let sni_ext_len = 2 + sni_list_len;
        let exts_len = 4 + sni_ext_len;
        let mut hello = Vec::with_capacity(128);
        // ClientHello body (placeholder length patched below)
        hello.extend_from_slice(&[0x03, 0x03]); // TLS 1.2
        hello.extend_from_slice(&[0x42; 32]); // random
        hello.push(0x00); // session id len
        hello.extend_from_slice(&[0x00, 0x04, 0xc0, 0x2f, 0xc0, 0x30]); // ECDHE-RSA-AES128/256-GCM-SHA256/384
        hello.extend_from_slice(&[0x01, 0x00]); // compression: null
        hello.extend_from_slice(&exts_len.to_be_bytes());
        hello.extend_from_slice(&[0x00, 0x00]); // server_name extension
        hello.extend_from_slice(&sni_ext_len.to_be_bytes());
        hello.extend_from_slice(&sni_list_len.to_be_bytes());
        hello.push(0x00); // host_name
        hello.extend_from_slice(&(sni.len() as u16).to_be_bytes());
        hello.extend_from_slice(sni);

        let hs_len = hello.len();
        let rec_len = 4 + hs_len;
        let mut record = Vec::with_capacity(5 + rec_len);
        record.push(0x16); // Handshake
        record.extend_from_slice(&[0x03, 0x01]); // TLS 1.0 record legacy version
        record.extend_from_slice(&(rec_len as u16).to_be_bytes());
        record.push(0x01); // ClientHello
        record.push(((hs_len >> 16) & 0xff) as u8);
        record.push(((hs_len >> 8) & 0xff) as u8);
        record.push((hs_len & 0xff) as u8);
        record.extend_from_slice(&hello);
        tls_sock.write_all(&record).expect("write ClientHello");

        let mut resp_hdr = [0u8; 5];
        tls_sock
            .read_exact(&mut resp_hdr)
            .expect("read TLS record header");
        assert_eq!(resp_hdr[0], 0x16, "expected TLS Handshake record");
        assert_eq!(
            &resp_hdr[1..3],
            &[0x03, 0x03],
            "expected TLS 1.2 legacy record version"
        );

        // 2. Verify full HTTP/1.1 routing and PlayFab JSON response in-process on an
        //    ephemeral loopback port (port 80 may be occupied by IIS on Windows CI runners).
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral http");
        let addr = listener.local_addr().expect("local addr");
        let srv = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept http");
            server::serve_plain(conn);
        });
        let body = r#"{"CustomId":"test"}"#;
        let req = format!(
            "POST /Client/LoginWithCustomID?sdk=test HTTP/1.1\r\n\
             Host: a3cac.playfabapi.com\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {body}",
            body.len()
        );
        let mut http_sock = TcpStream::connect(addr).expect("connect http");
        http_sock
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        http_sock.write_all(req.as_bytes()).expect("write request");
        let mut resp = String::new();
        http_sock.read_to_string(&mut resp).expect("read response");
        srv.join().expect("http server thread");
        let status_line = resp.lines().next().unwrap_or("");
        assert!(
            status_line.starts_with("HTTP/1.1 200 ") || status_line.starts_with("HTTP/1.1 503 "),
            "unexpected status line: {status_line:?}\n{resp}"
        );
        let expected_marker = if status_line.starts_with("HTTP/1.1 200 ") {
            "\"Type\":\"title_player_account\""
        } else {
            "PeerParty's LAN isn't running"
        };
        assert!(resp.contains(expected_marker), "{resp}");
    }

    /// The server answers .NET Framework's HttpClient (what PlayFab's C# SDK uses)
    /// over TLS 1.2, Expect: 100-continue and all, with PlayFab's API. The certificate
    /// check is waved through here; tls.rs tests the real trust path.
    #[test]
    #[ignore = "shells out to PowerShell/.NET HttpClient; run manually when verifying Schannel interop"]
    fn answers_dotnet_httpclient_over_https() {
        let ip = server().expect("service started");
        let script = format!(
            r#"Add-Type -TypeDefinition 'public static class PpTrust {{ public static void On() {{ System.Net.ServicePointManager.ServerCertificateValidationCallback = (a, b, c, d) => true; }} }}'
[PpTrust]::On()
[Net.ServicePointManager]::SecurityProtocol = 'Tls12'
Add-Type -AssemblyName System.Net.Http
$c = New-Object System.Net.Http.HttpClient
foreach ($i in 1..2) {{
  $body = New-Object System.Net.Http.StringContent('{{"CustomId":"test"}}', [Text.Encoding]::UTF8, 'application/json')
  try {{
    $r = $c.PostAsync([Uri]'https://{ip}/Client/LoginWithCustomID?sdk=test', $body).GetAwaiter().GetResult()
    Write-Output ([int]$r.StatusCode)
    Write-Output $r.Content.ReadAsStringAsync().GetAwaiter().GetResult()
  }} catch {{ Write-Output $_.Exception.ToString() }}
}}
"#
        );
        let file =
            std::env::temp_dir().join(format!("peerparty-playfab-test-{}.ps1", std::process::id()));
        std::fs::write(&file, script).unwrap();
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("powershell")
            // No console window of its own (tests mustn't flash one on screen).
            .creation_flags(0x0800_0000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&file)
            .output()
            .expect("powershell");
        let _ = std::fs::remove_file(&file);
        let text = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        // Without a LAN the answer is PlayFab's "unavailable" error; with one, a sign-in.
        // Another test can start the process's LAN between the two requests, so each is
        // checked on its own: twice, over one kept-alive connection.
        let statuses: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| *l == "200" || *l == "503")
            .collect();
        assert_eq!(
            statuses.len(),
            2,
            "stdout: {text}
stderr: {err}"
        );
        let signed_in = statuses.iter().filter(|s| **s == "200").count();
        assert_eq!(
            text.matches("\"Type\":\"title_player_account\"").count(),
            signed_in,
            "{text}"
        );
        assert_eq!(
            text.matches("PeerParty's LAN isn't running").count(),
            2 - signed_in,
            "{text}"
        );
    }

    #[test]
    fn connection_slots_wake_waiter_via_condvar() {
        let state = state::HttpsState::new();
        state.acquire_connection_slot(1);
        std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                state.acquire_connection_slot(1);
                state.release_connection_slot();
            });
            std::thread::sleep(std::time::Duration::from_millis(15));
            state.release_connection_slot();
            handle.join().unwrap();
        });
        assert_eq!(*state.open_connections.lock(), 0);
    }
}
