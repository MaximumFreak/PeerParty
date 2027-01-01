//! "GameConnect", which some games ask where their servers are before each LAN or online
//! menu: `GET http://gconnect.ubi.com:3074/MatchMakingConfig.aspx`. With no answer it
//! says its server is not available, for LAN play too.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::{ConnGuard, agora};

const PORT: u16 = 3074;
const MAX_REQUEST: usize = 8192;
const MAX_CONNS: usize = 32;

/// Starts the server once, on this copy's own address `ip`.
pub(super) fn ensure(ip: Ipv4Addr, auth_port: u16) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let listener = match TcpListener::bind(SocketAddrV4::new(ip, PORT)) {
            Ok(l) => l,
            Err(e) => {
                crate::log!("ubisoft gameconnect could not listen on {ip}:{PORT}: {e}");
                return;
            }
        };
        let active = Arc::new(AtomicUsize::new(0));
        let started = std::thread::Builder::new()
            .name("peerparty-ubisoft-gameconnect".into())
            .spawn(move || {
                for conn in listener.incoming().flatten() {
                    let Some(guard) = ConnGuard::try_acquire(&active, MAX_CONNS) else {
                        crate::log!("ubisoft gameconnect: connection cap ({MAX_CONNS}) reached");
                        continue;
                    };
                    let one = std::thread::Builder::new()
                        .name("peerparty-ubisoft-gameconnect-conn".into());
                    if let Err(e) = one.spawn(move || {
                        let _guard = guard;
                        serve(conn, ip, auth_port);
                    }) {
                        crate::log!("ubisoft gameconnect conn thread spawn failed: {e}");
                    }
                }
            });
        if let Err(e) = started {
            crate::log!("ubisoft gameconnect thread spawn failed: {e}");
            return;
        }
        peerparty_core::own::tcp(PORT).forever();
        crate::log!("ubisoft gameconnect on {ip}:{PORT}");
    });
}

fn serve(mut conn: TcpStream, ip: Ipv4Addr, auth_port: u16) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
    let mut request = Vec::new();
    let mut buf = [0u8; 1024];
    while request.len() < MAX_REQUEST {
        match conn.read(&mut buf) {
            Ok(n) if n > 0 => {
                let prev = request.len();
                if let Some(chunk) = buf.get(..n) {
                    request.extend_from_slice(chunk);
                }
                if request
                    .get(prev.saturating_sub(3)..)
                    .is_some_and(|t| t.windows(4).any(|w| w == b"\r\n\r\n"))
                {
                    break;
                }
            }
            _ => break,
        }
    }
    let line = String::from_utf8_lossy(&request);
    let (status, body) = answer(line.lines().next().unwrap_or_default(), ip, auth_port);
    if crate::config::HookConfig::global().log.ubisoft_trace {
        crate::log!("ubisoft gameconnect asked, answered {status}");
    }
    let _ = write!(
        conn,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// A host of Ubisoft's that PeerParty sends to this copy. Where the game starts from a host
/// that is an address, it asks for its name, which this one has not, and gives up.
const HOST: &str = "gconnect.ubi.com";

/// Every address given is this copy's own, so that nothing goes to Ubisoft's servers.
pub(super) fn answer(line: &str, ip: Ipv4Addr, auth_port: u16) -> (&'static str, String) {
    if !line.starts_with("GET /MatchMakingConfig.aspx") {
        return ("404 Not Found", String::new());
    }
    let auth_server = format!("{HOST}:{}", agora::AUTH_PORT);
    let lobby_server = format!("{HOST}:{}", agora::LOBBY_PORT);
    let mmp_title_id = format!("{:#X}", agora::TITLE).replace("0X", "0x");
    let sandbox_url = format!("prudp:/address={ip};port={auth_port}");
    let sandbox_url_ws = format!("{ip}:80");
    let web = format!("http://{ip}/");
    let fields = [
        ("AuthenticationServer", auth_server.as_str()),
        ("CreateAccount", web.as_str()),
        ("LobbyServer", lobby_server.as_str()),
        ("MmpTitleId", mmp_title_id.as_str()),
        ("SandboxUrl", sandbox_url.as_str()),
        ("SandboxUrlWS", sandbox_url_ws.as_str()),
        // The game only repeats it in its request for a ticket (agora/auth.rs), unread there.
        ("SerialName", "PEERPARTY"),
        ("uplay_DownloadServiceUrl", web.as_str()),
        ("uplay_DynContentBaseUrl", web.as_str()),
        ("uplay_DynContentSecureBaseUrl", web.as_str()),
        ("uplay_PackageBaseUrl", web.as_str()),
        ("uplay_WebServiceBaseUrl", web.as_str()),
    ];
    let body = format_response_xml(&fields);
    ("200 OK", body)
}

fn format_response_xml(fields: &[(&str, &str)]) -> String {
    let cap = "<RESPONSE xmlns=\"\"></RESPONSE>".len()
        + fields
            .iter()
            .map(|(name, value)| name.len() * 2 + value.len() + 20)
            .sum::<usize>();
    let mut body = String::with_capacity(cap);
    body.push_str("<RESPONSE xmlns=\"\">");
    for (name, value) in fields {
        body.push('<');
        body.push_str(name);
        body.push_str("><VALUE>");
        body.push_str(value);
        body.push_str("</VALUE></");
        body.push_str(name);
        body.push('>');
    }
    body.push_str("</RESPONSE>");
    body
}

#[cfg(test)]
mod tests {
    use super::format_response_xml;

    #[test]
    fn format_response_xml_matches_exact_tag_layout() {
        let fields = [
            ("SerialName", "PEERPARTY"),
            ("SandboxUrlWS", "127.0.0.1:80"),
        ];
        assert_eq!(
            format_response_xml(&fields),
            "<RESPONSE xmlns=\"\"><SerialName><VALUE>PEERPARTY</VALUE></SerialName><SandboxUrlWS><VALUE>127.0.0.1:80</VALUE></SandboxUrlWS></RESPONSE>"
        );
        assert_eq!(format_response_xml(&[]), "<RESPONSE xmlns=\"\"></RESPONSE>");
    }
}
