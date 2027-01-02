use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use super::chunked::{chunked_complete, dechunk, split_http};
use super::types::{Control, Mapping, Method, PortMapError, is_lan};

pub(super) const UPNP_LEASE: u32 = 3600;
const DESCRIPTION: &str = "peerparty";
const MAX_HTTP: usize = 256 << 10;
const HTTP_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn header<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// "http://a.b.c.d[:port]/path" (routers give IP addresses, not names).
pub(super) fn parse_url(u: &str) -> Option<(SocketAddr, String)> {
    let rest = u
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .map(|_| &u[7..])?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (h, p) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (hostport, 80),
    };
    if p == 0 {
        return None;
    }
    let ip: Ipv4Addr = h.parse().ok()?;
    clean(path).then(|| (SocketAddr::new(ip.into(), p), path.to_string()))
}

/// Safe to put in a request line or header: printable ASCII, no quotes or brackets.
pub(super) fn clean(s: &str) -> bool {
    !s.is_empty()
        && s.len() < 512
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'<' | b'>' | b'\\'))
}

/// Keeps only `gateway`'s SSDP answers when known, or all LAN answers otherwise.
pub(super) fn from_gateway(
    found: Vec<(Ipv4Addr, String)>,
    gateway: Option<Ipv4Addr>,
) -> Vec<(Ipv4Addr, String)> {
    match gateway {
        Some(gw) => found.into_iter().filter(|(ip, _)| *ip == gw).collect(),
        None => found,
    }
}

pub(super) fn take_ssdp_reply(
    out: &mut Vec<(Ipv4Addr, String)>,
    ip: Ipv4Addr,
    text: &str,
    gateway: Option<Ipv4Addr>,
) -> bool {
    if !is_lan(ip) || !gateway.is_none_or(|g| g == ip) || !text.starts_with("HTTP/1.") {
        return false;
    }
    if let Some(loc) = header(text, "location")
        && parse_url(loc).is_some_and(|(h, _)| h.ip() == IpAddr::V4(ip))
        && !out.iter().any(|(_, l)| l == loc)
        && out.len() < 4
    {
        out.push((ip, loc.to_string()));
        return true;
    }
    false
}

pub(super) fn is_chunked(head: &str) -> bool {
    header(head, "transfer-encoding").is_some_and(|v| {
        v.split(',')
            .any(|tok| tok.trim().as_bytes().eq_ignore_ascii_case(b"chunked"))
    })
}

/// Status code and body of a raw HTTP response.
pub(super) fn parse_http(raw: &[u8]) -> Result<(u16, String), PortMapError> {
    let (head, mut body) = split_http(raw).ok_or(PortMapError::NoHttpHeaders)?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or(PortMapError::NotHttp)?;
    let owned;
    if is_chunked(&head) {
        owned = dechunk(body);
        body = &owned;
    } else if let Some(n) = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        body = body.get(..n.min(body.len())).unwrap_or(body);
    }
    Ok((status, String::from_utf8_lossy(body).into_owned()))
}

const MAX_HTTP_HEADERS: usize = 16 << 10;

enum BodyFraming {
    Chunked,
    ContentLength(usize),
    UntilClose,
}

fn parse_framing(head: &str) -> BodyFraming {
    if is_chunked(head) {
        BodyFraming::Chunked
    } else if let Some(n) = header(head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        BodyFraming::ContentLength(n)
    } else {
        BodyFraming::UntilClose
    }
}

fn framing_complete(raw: &[u8], hdr_end: usize, framing: &BodyFraming) -> bool {
    let body = raw.get(hdr_end + 4..).unwrap_or(&[]);
    match framing {
        BodyFraming::Chunked => chunked_complete(body),
        BodyFraming::ContentLength(n) => body.len() >= *n,
        BodyFraming::UntilClose => false,
    }
}

/// Whether a response has all its body (so we needn't wait for the close).
pub(super) fn complete(raw: &[u8]) -> bool {
    let hdr_scan = raw.get(..MAX_HTTP_HEADERS).unwrap_or(raw);
    let Some(hdr_end) = super::chunked::find(hdr_scan, b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(raw.get(..hdr_end).unwrap_or(&[]));
    let framing = parse_framing(&head);
    framing_complete(raw, hdr_end, &framing)
}

pub(super) fn http(
    host: SocketAddr,
    req: &str,
    timeout: Duration,
) -> Result<(u16, String), PortMapError> {
    let deadline = Instant::now() + timeout;
    let mut s = TcpStream::connect_timeout(&host, timeout)?;
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
    }
    s.set_read_timeout(Some(left))?;
    s.set_write_timeout(Some(left))?;
    s.write_all(req.as_bytes())?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let mut cached_hdr: Option<(usize, BodyFraming)> = None;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
        }
        s.set_read_timeout(Some(left))?;
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(chunk) = buf.get(..n) {
                    raw.extend_from_slice(chunk);
                }
                if raw.len() > MAX_HTTP {
                    return Err(PortMapError::ReplyTooBig);
                }
                let (hdr_end, framing) = match &cached_hdr {
                    Some(h) => h,
                    None => {
                        let hdr_scan = raw.get(..MAX_HTTP_HEADERS).unwrap_or(&raw);
                        let Some(hdr_end) = super::chunked::find(hdr_scan, b"\r\n\r\n") else {
                            continue;
                        };
                        let head = String::from_utf8_lossy(raw.get(..hdr_end).unwrap_or(&[]));
                        let framing = parse_framing(&head);
                        cached_hdr.insert((hdr_end, framing))
                    }
                };
                if framing_complete(&raw, *hdr_end, framing) {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    parse_http(&raw)
}

pub(super) fn next_element<'a>(s: &'a str, name: &str) -> Option<(&'a str, usize)> {
    let mut i = 0;
    while let Some(off) = s.get(i..)?.find('<') {
        let start = i + off + 1;
        let len = s.get(start..)?.find('>')?;
        let tag = s.get(start..start + len)?;
        let after = start + len + 1;
        let tname = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if !tag.starts_with(['/', '?', '!'])
            && !tag.ends_with('/')
            && tname.rsplit(':').next() == Some(name)
        {
            let mut from = after;
            while let Some(coff) = s.get(from..)?.find("</") {
                let pos = from + coff;
                if let Some(after_name) = s.get(pos + 2..).and_then(|rest| rest.strip_prefix(tname))
                {
                    let trimmed = after_name.trim_start_matches(|c: char| c.is_ascii_whitespace());
                    if trimmed.starts_with('>') {
                        let ws = after_name.len() - trimmed.len();
                        return Some((s.get(after..pos)?, pos + 2 + tname.len() + ws + 1));
                    }
                }
                from = pos + 2;
            }
            return None;
        }
        i = after;
    }
    None
}

/// The text inside each element whose local name (any namespace prefix) is `name`.
pub(super) fn elements<'a>(s: &'a str, name: &str) -> Vec<&'a str> {
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some((text, next)) = s.get(i..).and_then(|rest| next_element(rest, name)) {
        out.push(text);
        i += next;
    }
    out
}

pub(super) fn element<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    next_element(s, name).map(|(text, _)| text.trim())
}

pub(super) fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub(super) fn push_escaped(out: &mut String, s: &str) {
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        let esc = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            _ => continue,
        };
        if let Some(chunk) = s.get(start..i) {
            out.push_str(chunk);
        }
        out.push_str(esc);
        start = i + 1;
    }
    if let Some(tail) = s.get(start..) {
        out.push_str(tail);
    }
}

/// The router's port mapping services, from its description at `location`: WAN IP
/// connection services first, then PPP ones.
pub(super) fn describe(location: &str) -> Result<Vec<Control>, PortMapError> {
    let (host, path) = parse_url(location).ok_or(PortMapError::BadDescriptionUrl)?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    let (code, body) = http(host, &req, HTTP_TIMEOUT)?;
    if code != 200 {
        return Err(PortMapError::DescriptionHttp(code));
    }
    let base = element(&body, "URLBase")
        .and_then(parse_url)
        .filter(|(h, _)| h.ip() == host.ip())
        .unwrap_or((host, path));
    let mut out = Vec::new();
    for svc in elements(&body, "service") {
        let (Some(ty), Some(url)) = (element(svc, "serviceType"), element(svc, "controlURL"))
        else {
            continue;
        };
        if !(ty.contains(":service:WANIPConnection:") || ty.contains(":service:WANPPPConnection:"))
            || !clean(ty)
        {
            continue;
        }
        let url = unescape(url);
        let control = if url
            .get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        {
            parse_url(&url)
        } else if url.starts_with('/') {
            clean(&url).then_some((base.0, url))
        } else {
            let dir = base
                .1
                .get(..base.1.rfind('/').map_or(0, |i| i + 1))
                .unwrap_or("");
            let p = format!("{}{url}", if dir.is_empty() { "/" } else { dir });
            clean(&p).then_some((base.0, p))
        };
        // Stay on the router that answered.
        if let Some((h, p)) = control.filter(|(h, _)| h.ip() == host.ip()) {
            out.push(Control {
                host: h,
                path: p,
                service: ty.to_string(),
            });
        }
    }
    sort_controls(&mut out);
    if out.is_empty() {
        return Err(PortMapError::NoPortMappingService);
    }
    Ok(out)
}

pub(super) fn sort_controls(controls: &mut [Control]) {
    controls.sort_by(|a, b| {
        (!a.service.contains("WANIPConnection"))
            .cmp(&!b.service.contains("WANIPConnection"))
            .then_with(|| b.service.cmp(&a.service))
    });
}

#[derive(Debug, thiserror::Error)]
pub(super) enum SoapErr {
    #[error("{}", Self::format_code(*.0))]
    Code(u32),
    #[error("{0}")]
    Other(String),
}

impl SoapErr {
    fn format_code(code: u32) -> String {
        if code == 718 {
            "the port is mapped to another PC".to_string()
        } else {
            format!("the router refused (error {code})")
        }
    }
}

pub(super) fn soap(
    c: &Control,
    action: &str,
    args: &[(&str, String)],
    timeout: Duration,
) -> Result<String, SoapErr> {
    let mut a = String::new();
    for (k, v) in args {
        a.push('<');
        a.push_str(k);
        a.push('>');
        push_escaped(&mut a, v);
        a.push_str("</");
        a.push_str(k);
        a.push('>');
    }
    let mut service_xml = String::with_capacity(c.service.len());
    push_escaped(&mut service_xml, &c.service);
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{service_xml}\">{a}</u:{action}></s:Body></s:Envelope>\r\n",
    );
    let req = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\nSOAPAction: \"{}#{action}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        c.path,
        c.host,
        c.service,
        body.len()
    );
    let (code, resp) = http(c.host, &req, timeout).map_err(|e| SoapErr::Other(e.to_string()))?;
    if code == 200 {
        return Ok(resp);
    }
    match element(&resp, "errorCode").and_then(|e| e.parse().ok()) {
        Some(n) => Err(SoapErr::Code(n)),
        None => Err(SoapErr::Other(format!("HTTP {code}"))),
    }
}

pub(super) fn delete_args(external: u16) -> Vec<(&'static str, String)> {
    vec![
        ("NewRemoteHost", String::new()),
        ("NewExternalPort", external.to_string()),
        ("NewProtocol", "UDP".into()),
    ]
}

fn add(
    c: &Control,
    client: Ipv4Addr,
    internal: u16,
    external: u16,
    lease: u32,
) -> Result<u32, SoapErr> {
    let args = |lease: u32| {
        vec![
            ("NewRemoteHost", String::new()),
            ("NewExternalPort", external.to_string()),
            ("NewProtocol", "UDP".to_string()),
            ("NewInternalPort", internal.to_string()),
            ("NewInternalClient", client.to_string()),
            ("NewEnabled", "1".to_string()),
            ("NewPortMappingDescription", DESCRIPTION.to_string()),
            ("NewLeaseDuration", lease.to_string()),
        ]
    };
    match soap(c, "AddPortMapping", &args(lease), HTTP_TIMEOUT) {
        Ok(_) => Ok(lease),
        // OnlyPermanentLeasesSupported: we delete it ourselves.
        Err(SoapErr::Code(725)) if lease != 0 => {
            soap(c, "AddPortMapping", &args(0), HTTP_TIMEOUT).map(|_| 0)
        }
        Err(e) => Err(e),
    }
}

/// Maps `external` to us, reclaiming it if the router shows it belongs to us.
fn add_or_reclaim(
    c: &Control,
    client: Ipv4Addr,
    internal: u16,
    external: u16,
) -> Result<u32, SoapErr> {
    match add(c, client, internal, external, UPNP_LEASE) {
        Err(SoapErr::Code(718)) => {
            let r = soap(
                c,
                "GetSpecificPortMappingEntry",
                &delete_args(external),
                HTTP_TIMEOUT,
            )?;
            let ours = element(&r, "NewInternalClient").and_then(|s| s.parse::<Ipv4Addr>().ok())
                == Some(client)
                && element(&r, "NewInternalPort").and_then(|p| p.parse().ok()) == Some(internal);
            if !ours {
                return Err(SoapErr::Code(718));
            }
            let _ = soap(c, "DeletePortMapping", &delete_args(external), HTTP_TIMEOUT);
            add(c, client, internal, external, UPNP_LEASE)
        }
        r => r,
    }
}

pub(super) fn upnp_one(
    c: &Control,
    client: Ipv4Addr,
    internal: u16,
    external: u16,
) -> Result<Mapping, SoapErr> {
    let lease = add_or_reclaim(c, client, internal, external)?;
    let ip = soap(c, "GetExternalIPAddress", &[], HTTP_TIMEOUT)
        .ok()
        .and_then(|r| element(&r, "NewExternalIPAddress").and_then(|s| s.parse::<Ipv4Addr>().ok()))
        .filter(|ip| !ip.is_unspecified());
    Ok(Mapping {
        method: Method::Upnp,
        internal_port: internal,
        external_port: external,
        external_ip: ip,
        lease: Duration::from_secs(lease.into()),
        at: Instant::now(),
        client,
        gateway: c.host,
        nonce: [0; 12],
        control: Some(c.clone()),
    })
}

/// Our port as the external one, else up to three random high ones.
pub(super) fn upnp_map(
    controls: &[Control],
    client: Ipv4Addr,
    port: u16,
) -> Result<Mapping, PortMapError> {
    let mut last = String::from("no service");
    for c in controls {
        let rand_port = || 49152 + u16::from_le_bytes(super::super::crypto::random_array()) % 16384;
        let ports = [port, rand_port(), rand_port(), rand_port()];
        for ext in ports {
            match upnp_one(c, client, port, ext) {
                Ok(m) => return Ok(m),
                Err(SoapErr::Code(718)) => last = SoapErr::Code(718).to_string(),
                Err(e) => {
                    last = e.to_string();
                    break;
                }
            }
        }
    }
    Err(PortMapError::Other(last))
}
