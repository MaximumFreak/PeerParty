//! Port mapping: asking the router to forward our UDP port, so peers reach us without
//! hole punching (it helps most behind a symmetric NAT, which punching rarely gets
//! through). Three ways, tried in order: PCP (RFC 6887) and NAT-PMP (RFC 6886) at the
//! default gateway's UDP 5351, then UPnP IGD (SSDP discovery, then SOAP to the router's
//! WANIPConnection or WANPPPConnection service).
//!
//! A mapping has a lease: the internet layer renews it at half and deletes it when it
//! stops or the game exits. One a crash leaves behind runs out with its lease (a router
//! that only takes permanent UPnP leases keeps it until the next run replaces it).
//!
//! Only the router on our own network is asked: SSDP answers from anything but a LAN
//! address, and description or control URLs on any host but the one that answered, are
//! ignored, and replies are size-capped. Nothing here logs an address.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

/// PCP and NAT-PMP servers listen here on the gateway.
pub const PMP_PORT: u16 = 5351;
/// The lease asked for with PCP and NAT-PMP (routers may give less).
const LEASE: u32 = 7200;
const UPNP_LEASE: u32 = 3600;
const DESCRIPTION: &str = "peerparty";
const MAX_HTTP: usize = 256 << 10;
const SSDP: (Ipv4Addr, u16) = (Ipv4Addr::new(239, 255, 255, 250), 1900);
const HTTP_TIMEOUT: Duration = Duration::from_secs(3);

/// Protocol used to create a router port mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Port Control Protocol (RFC 6887).
    Pcp,
    /// NAT Port Mapping Protocol (RFC 6886).
    NatPmp,
    /// UPnP Internet Gateway Device.
    Upnp,
}

impl Method {
    /// Display name of the mapping protocol.
    pub fn name(self) -> &'static str {
        match self {
            Method::Pcp => "PCP",
            Method::NatPmp => "NAT-PMP",
            Method::Upnp => "UPnP",
        }
    }
}

/// A port the router forwards to us.
#[derive(Clone, Debug)]
pub struct Mapping {
    /// Protocol that established this mapping.
    pub method: Method,
    /// Local UDP port on this host.
    pub internal_port: u16,
    /// External UDP port forwarded on the router.
    pub external_port: u16,
    /// The router's address on the internet, when it said.
    pub external_ip: Option<Ipv4Addr>,
    /// The lease the router gave (zero: until deleted).
    pub lease: Duration,
    /// When it was made or last renewed.
    pub at: Instant,
    client: Ipv4Addr,
    gateway: SocketAddr,
    nonce: [u8; 12],
    control: Option<Control>,
}

#[derive(Clone, Debug, PartialEq)]
struct Control {
    host: SocketAddr,
    path: String,
    service: String,
}

/// An address on the internet: not private, carrier-grade NAT, loopback and the like.
pub fn is_public(ip: Ipv4Addr) -> bool {
    !super::redact::is_local(IpAddr::V4(ip))
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && ip.octets()[0] != 0
}

fn is_lan(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

/// Errors returned while discovering, creating, or renewing a router port mapping.
#[derive(Debug, thiserror::Error)]
pub enum PortMapError {
    /// A PCP or NAT-PMP request failed.
    #[error("{what}: {err}")]
    Protocol {
        /// Protocol name (`"PCP"`, `"NAT-PMP"`, or `"PCP/NAT-PMP"`).
        what: &'static str,
        /// Human-readable failure detail.
        err: String,
    },
    /// UPnP renewal had no stored control URL.
    #[error("UPnP: no control URL")]
    NoControlUrl,
    /// A UPnP operation returned an error.
    #[error("UPnP: {0}")]
    Upnp(String),
    /// Could not determine a local LAN IPv4 address.
    #[error("no LAN address")]
    NoLanAddress,
    /// All attempted mapping methods failed.
    #[error("{0}")]
    Multiple(String),
    /// Router HTTP response lacked the header terminator.
    #[error("no HTTP headers")]
    NoHttpHeaders,
    /// Router response did not start with a valid HTTP status line.
    #[error("not HTTP")]
    NotHttp,
    /// Router HTTP response exceeded the size cap.
    #[error("reply too big")]
    ReplyTooBig,
    /// SSDP description URL was invalid or non-HTTP.
    #[error("bad description URL")]
    BadDescriptionUrl,
    /// Router returned a non-200 status for its description XML.
    #[error("description: HTTP {0}")]
    DescriptionHttp(u16),
    /// Router description XML listed no WAN port-mapping service.
    #[error("the router has no port mapping service")]
    NoPortMappingService,
    /// Underlying socket or I/O error.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// Any other mapping failure.
    #[error("{0}")]
    Other(String),
}

impl Mapping {
    /// Where peers on the internet reach us through it. None when the router didn't
    /// say its address, or it isn't a public one: another NAT beyond this router, where
    /// the mapping doesn't help.
    pub fn external(&self) -> Option<SocketAddr> {
        self.external_ip
            .filter(|ip| is_public(*ip))
            .map(|ip| SocketAddr::new(ip.into(), self.external_port))
    }

    /// When it should be renewed: at half the lease (every half hour for a permanent one).
    pub fn renew_at(&self) -> Instant {
        let half = if self.lease.is_zero() {
            Duration::from_secs(1800)
        } else {
            (self.lease / 2).max(Duration::from_secs(30))
        };
        self.at + half
    }

    /// Asks for the same mapping again.
    pub fn renew(&mut self) -> Result<(), PortMapError> {
        let m = match self.method {
            Method::Pcp => pcp_map(
                self.gateway,
                self.client,
                self.internal_port,
                self.external_port,
                self.nonce,
            )
            .map_err(|f| f.into_error("PCP"))?,
            Method::NatPmp => natpmp_map(
                self.gateway,
                self.client,
                self.internal_port,
                self.external_port,
                3,
            )
            .map_err(|f| f.into_error("NAT-PMP"))?,
            Method::Upnp => {
                let c = self.control.clone().ok_or(PortMapError::NoControlUrl)?;
                upnp_one(&c, self.client, self.internal_port, self.external_port)
                    .map_err(|e| PortMapError::Upnp(e.to_string()))?
            }
        };
        let ip = m.external_ip.or(self.external_ip);
        *self = Mapping {
            external_ip: ip,
            ..m
        };
        Ok(())
    }

    /// Deletes it: best effort, and quick (one packet, or one request to the router).
    pub fn remove(&self) {
        match self.method {
            Method::Pcp => {
                let req = pcp_request(
                    self.client,
                    &self.nonce,
                    self.internal_port,
                    self.external_port,
                    0,
                );
                send_twice(self.client, self.gateway, &req);
            }
            Method::NatPmp => send_twice(
                self.client,
                self.gateway,
                &natpmp_request(self.internal_port, 0, 0),
            ),
            Method::Upnp => {
                if let Some(c) = &self.control {
                    let _ = soap(
                        c,
                        "DeletePortMapping",
                        &delete_args(self.external_port),
                        Duration::from_secs(1),
                    );
                }
            }
        }
    }
}

fn send_twice(local: Ipv4Addr, to: SocketAddr, d: &[u8]) {
    if let Ok(s) = UdpSocket::bind((local, 0)) {
        let _ = s.send_to(d, to);
        let _ = s.send_to(d, to);
    }
}

/// The default gateway's address (the next hop toward the internet), when it's on the
/// LAN. Sends nothing.
pub fn default_gateway() -> Option<Ipv4Addr> {
    let gw = crate::sys::default_gateway()?;
    (is_lan(gw) && !gw.is_loopback()).then_some(gw)
}

/// Asks the router to forward UDP `port` to `client` (this PC's LAN address): PCP, then
/// NAT-PMP at `gateway`, then UPnP. Takes a few seconds when nothing answers.
pub fn map(
    client: Ipv4Addr,
    gateway: Option<Ipv4Addr>,
    port: u16,
) -> Result<Mapping, PortMapError> {
    let mut why = Vec::new();
    if let Some(gw) = gateway {
        match map_pmp(SocketAddr::new(gw.into(), PMP_PORT), client, port) {
            Ok(m) => return Ok(m),
            Err(e) => why.push(e.to_string()),
        }
    } else {
        why.push("PCP/NAT-PMP: no gateway on the LAN".to_string());
    }
    let found = from_gateway(
        ssdp_search(client, gateway, Duration::from_secs(2)),
        gateway,
    );
    if found.is_empty() {
        why.push("UPnP: no router answered".into());
    }
    for (_, loc) in found {
        match describe(&loc).and_then(|cs| upnp_map(&cs, client, port)) {
            Ok(m) => return Ok(m),
            Err(e) => why.push(format!("UPnP: {e}")),
        }
    }
    Err(PortMapError::Multiple(why.join("; ")))
}

#[derive(Debug, thiserror::Error)]
enum Fail {
    /// Nothing listens there (port unreachable).
    #[error("the router doesn't listen for it")]
    Absent,
    /// No answer.
    #[error("no answer from the router")]
    Silent,
    /// A NAT-PMP server answered a PCP request.
    #[error("the router speaks an older version")]
    OldVersion,
    #[error("{0}")]
    No(String),
}

impl Fail {
    fn into_error(self, what: &'static str) -> PortMapError {
        PortMapError::Protocol {
            what,
            err: self.to_string(),
        }
    }
}

/// PCP, then NAT-PMP, at `gw`.
fn map_pmp(gw: SocketAddr, client: Ipv4Addr, port: u16) -> Result<Mapping, PortMapError> {
    let nonce = super::crypto::random_array::<12>();
    let tries = match pcp_map(gw, client, port, port, nonce) {
        Ok(m) => return Ok(m),
        Err(Fail::Absent) => return Err(Fail::Absent.into_error("PCP/NAT-PMP")),
        // A NAT-PMP server should answer PCP with its version; an old one may not.
        Err(Fail::Silent) => 1,
        Err(_) => 3,
    };
    natpmp_map(gw, client, port, port, tries)
        .map_err(|f| f.into_error(if tries == 1 { "PCP/NAT-PMP" } else { "NAT-PMP" }))
}

/// Sends `req` and waits for an answer from `to` that `parse` takes, `tries` times
/// (250, 500, 1000 ms).
fn ask<T>(
    local: Ipv4Addr,
    to: SocketAddr,
    req: &[u8],
    tries: u32,
    parse: impl Fn(&[u8]) -> Option<T>,
) -> Result<T, Fail> {
    let sock = UdpSocket::bind((local, 0)).map_err(|e| Fail::No(e.to_string()))?;
    let mut buf = [0u8; 1100];
    for i in 0..tries {
        let _ = sock.send_to(req, to);
        let until = Instant::now() + Duration::from_millis(250 << i.min(4));
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let _ = sock.set_read_timeout(Some(left));
            match sock.recv_from(&mut buf) {
                Ok((n, from)) if from == to => {
                    if let Some(t) = parse(&buf[..n]) {
                        return Ok(t);
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return Err(Fail::Absent),
                Err(_) => break,
            }
        }
    }
    Err(Fail::Silent)
}

fn be16(d: &[u8]) -> u16 {
    u16::from_be_bytes([d[0], d[1]])
}

fn be32(d: &[u8]) -> u32 {
    u32::from_be_bytes([d[0], d[1], d[2], d[3]])
}

fn pcp_request(
    client: Ipv4Addr,
    nonce: &[u8; 12],
    internal: u16,
    external: u16,
    lifetime: u32,
) -> Vec<u8> {
    let mut p = Vec::with_capacity(60);
    p.extend_from_slice(&[2, 1, 0, 0]);
    p.extend_from_slice(&lifetime.to_be_bytes());
    p.extend_from_slice(&client.to_ipv6_mapped().octets());
    p.extend_from_slice(nonce);
    p.extend_from_slice(&[17, 0, 0, 0]);
    p.extend_from_slice(&internal.to_be_bytes());
    p.extend_from_slice(&external.to_be_bytes());
    p.extend_from_slice(&Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
    p
}

type PcpOk = (u16, Option<Ipv4Addr>, u32);

fn parse_pcp(d: &[u8], nonce: &[u8; 12], internal: u16) -> Option<Result<PcpOk, Fail>> {
    if d.len() >= 2 && d[0] == 0 {
        return Some(Err(Fail::OldVersion));
    }
    if d.len() < 60
        || d[0] != 2
        || d[1] != 0x81
        || d[24..36] != nonce[..]
        || d[36] != 17
        || be16(&d[40..]) != internal
    {
        return None;
    }
    if d[3] != 0 {
        return Some(Err(Fail::No(format!("refused (result {})", d[3]))));
    }
    let ip = Ipv6Addr::from(std::array::from_fn::<u8, 16, _>(|i| d[44 + i]))
        .to_ipv4_mapped()
        .filter(|ip| !ip.is_unspecified());
    Some(Ok((be16(&d[42..]), ip, be32(&d[4..]))))
}

fn pcp_map(
    gw: SocketAddr,
    client: Ipv4Addr,
    internal: u16,
    external: u16,
    nonce: [u8; 12],
) -> Result<Mapping, Fail> {
    let req = pcp_request(client, &nonce, internal, external, LEASE);
    let (port, ip, life) = ask(client, gw, &req, 2, |d| parse_pcp(d, &nonce, internal))??;
    if port == 0 {
        return Err(Fail::No("no port given".into()));
    }
    Ok(Mapping {
        method: Method::Pcp,
        internal_port: internal,
        external_port: port,
        external_ip: ip,
        lease: Duration::from_secs(life.into()),
        at: Instant::now(),
        client,
        gateway: gw,
        nonce,
        control: None,
    })
}

fn natpmp_request(internal: u16, external: u16, lifetime: u32) -> [u8; 12] {
    let mut p = [0u8; 12];
    p[1] = 1;
    p[4..6].copy_from_slice(&internal.to_be_bytes());
    p[6..8].copy_from_slice(&external.to_be_bytes());
    p[8..12].copy_from_slice(&lifetime.to_be_bytes());
    p
}

fn parse_natpmp(d: &[u8], internal: u16) -> Option<Result<(u16, u32), Fail>> {
    if d.len() < 8 || d[0] != 0 || d[1] != 129 {
        return None;
    }
    match be16(&d[2..]) {
        // Some refusals (unsupported version or opcode) are only the 8-byte header
        // (RFC 6886 3.5), with no ports to match.
        r if r != 0 && (d.len() < 16 || be16(&d[8..]) == internal) => {
            Some(Err(Fail::No(format!("refused (result {r})"))))
        }
        0 if d.len() >= 16 && be16(&d[8..]) == internal => {
            Some(Ok((be16(&d[10..]), be32(&d[12..]))))
        }
        _ => None,
    }
}

fn parse_natpmp_addr(d: &[u8]) -> Option<Ipv4Addr> {
    (d.len() >= 12 && d[0] == 0 && d[1] == 128 && be16(&d[2..]) == 0)
        .then(|| Ipv4Addr::new(d[8], d[9], d[10], d[11]))
}

fn natpmp_map(
    gw: SocketAddr,
    client: Ipv4Addr,
    internal: u16,
    external: u16,
    tries: u32,
) -> Result<Mapping, Fail> {
    let (port, life) = ask(
        client,
        gw,
        &natpmp_request(internal, external, LEASE),
        tries,
        |d| parse_natpmp(d, internal),
    )??;
    if port == 0 {
        return Err(Fail::No("no port given".into()));
    }
    let ip = ask(client, gw, &[0, 0], 2, parse_natpmp_addr)
        .ok()
        .filter(|ip| !ip.is_unspecified());
    Ok(Mapping {
        method: Method::NatPmp,
        internal_port: internal,
        external_port: port,
        external_ip: ip,
        lease: Duration::from_secs(life.into()),
        at: Instant::now(),
        client,
        gateway: gw,
        nonce: [0; 12],
        control: None,
    })
}

// UPnP IGD.

fn header<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// "http://a.b.c.d[:port]/path" (routers give IP addresses, not names).
fn parse_url(u: &str) -> Option<(SocketAddr, String)> {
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
    let ip: Ipv4Addr = h.parse().ok()?;
    clean(path).then(|| (SocketAddr::new(ip.into(), p), path.to_string()))
}

/// Safe to put in a request line or header: printable ASCII, no quotes or brackets.
fn clean(s: &str) -> bool {
    !s.is_empty()
        && s.len() < 512
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'<' | b'>' | b'\\'))
}

/// The SSDP answers to use: with a default gateway known, only the gateway's (any other
/// device on the LAN that answers isn't the way out to the internet, and could be
/// anyone's); without one, any LAN answer.
fn from_gateway(
    found: Vec<(Ipv4Addr, String)>,
    gateway: Option<Ipv4Addr>,
) -> Vec<(Ipv4Addr, String)> {
    match gateway {
        Some(gw) => found.into_iter().filter(|(ip, _)| *ip == gw).collect(),
        None => found,
    }
}

fn take_ssdp_reply(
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

/// Gateways answering an SSDP search on the LAN: (address, description URL). With the
/// default `gateway` known, only its answers are kept: other LAN devices answering
/// first mustn't fill the cap or end the search before the router (MX lets it wait up to 2 s).
pub fn ssdp_search(
    lan: Ipv4Addr,
    gateway: Option<Ipv4Addr>,
    wait: Duration,
) -> Vec<(Ipv4Addr, String)> {
    let Ok(sock) = UdpSocket::bind((lan, 0)) else {
        return Vec::new();
    };
    let _ = sock.set_multicast_ttl_v4(2);
    for st in [
        "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
        "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
        "urn:schemas-upnp-org:service:WANIPConnection:1",
        "urn:schemas-upnp-org:service:WANPPPConnection:1",
    ] {
        let q = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {st}\r\n\r\n"
        );
        let _ = sock.send_to(q.as_bytes(), SSDP);
    }
    let mut out: Vec<(Ipv4Addr, String)> = Vec::new();
    let mut until = Instant::now() + wait;
    let mut buf = [0u8; 2048];
    let mut resets = 0u32;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let _ = sock.set_read_timeout(Some(left));
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset && resets < 16 => {
                resets += 1;
                continue;
            }
            Err(_) => break,
        };
        let IpAddr::V4(ip) = from.ip() else { continue };
        let text = String::from_utf8_lossy(&buf[..n]);
        if take_ssdp_reply(&mut out, ip, &text, gateway) {
            // The first answer is usually all there is: don't wait out the rest.
            until = until.min(Instant::now() + Duration::from_millis(300));
        }
    }
    out
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = find(b, b"\r\n") {
        let line = String::from_utf8_lossy(&b[..i]);
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            break;
        };
        b = &b[i + 2..];
        if size == 0 || size > b.len() {
            out.extend_from_slice(&b[..size.min(b.len())]);
            break;
        }
        out.extend_from_slice(&b[..size]);
        b = b.get(size + 2..).unwrap_or(&[]);
    }
    out
}

/// Status code and body of a raw HTTP response.
fn parse_http(raw: &[u8]) -> Result<(u16, String), PortMapError> {
    let end = find(raw, b"\r\n\r\n").ok_or(PortMapError::NoHttpHeaders)?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or(PortMapError::NotHttp)?;
    let mut body = &raw[end + 4..];
    let owned;
    if header(&head, "transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        owned = dechunk(body);
        body = &owned;
    } else if let Some(n) = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        body = &body[..n.min(body.len())];
    }
    Ok((status, String::from_utf8_lossy(body).into_owned()))
}

/// Whether a response has all its body (so we needn't wait for the close).
fn complete(raw: &[u8]) -> bool {
    let Some(end) = find(raw, b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..end]);
    if let Some(n) = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        // The router's number: one near usize::MAX must mean "not yet", not wrap to done.
        return raw.len().saturating_sub(end + 4) >= n;
    }
    raw.ends_with(b"\r\n0\r\n\r\n")
}

fn http(host: SocketAddr, req: &str, timeout: Duration) -> Result<(u16, String), PortMapError> {
    let mut s = TcpStream::connect_timeout(&host, timeout)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    s.write_all(req.as_bytes())?;
    let deadline = Instant::now() + timeout;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let _ = s.set_read_timeout(Some(left));
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > MAX_HTTP {
                    return Err(PortMapError::ReplyTooBig);
                }
                if complete(&raw) {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if raw.is_empty() => return Err(e.into()),
            Err(_) => break,
        }
    }
    parse_http(&raw)
}

/// The text inside each element whose local name (any namespace prefix) is `name`.
fn elements<'a>(s: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = s[i..].find('<') {
        let start = i + off + 1;
        let Some(len) = s[start..].find('>') else {
            break;
        };
        let tag = &s[start..start + len];
        let after = start + len + 1;
        let tname = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if !tag.starts_with(['/', '?', '!'])
            && !tag.ends_with('/')
            && tname.rsplit(':').next() == Some(name)
        {
            let close = format!("</{tname}>");
            if let Some(c) = s[after..].find(&close) {
                out.push(&s[after..after + c]);
                i = after + c + close.len();
                continue;
            }
        }
        i = after;
    }
    out
}

fn element<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    elements(s, name).into_iter().next().map(str::trim)
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The router's port mapping services, from its description at `location`: WAN IP
/// connection services first, then PPP ones.
fn describe(location: &str) -> Result<Vec<Control>, PortMapError> {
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
            clean(&url).then(|| (base.0, url.clone()))
        } else {
            let dir = &base.1[..base.1.rfind('/').map_or(0, |i| i + 1)];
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

fn sort_controls(controls: &mut [Control]) {
    controls.sort_by(|a, b| {
        (!a.service.contains("WANIPConnection"))
            .cmp(&!b.service.contains("WANIPConnection"))
            .then_with(|| b.service.cmp(&a.service))
    });
}

#[derive(Debug, thiserror::Error)]
enum SoapErr {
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

fn soap(
    c: &Control,
    action: &str,
    args: &[(&str, String)],
    timeout: Duration,
) -> Result<String, SoapErr> {
    let mut a = String::new();
    for (k, v) in args {
        a += &format!("<{k}>{}</{k}>", escape(v));
    }
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{}\">{a}</u:{action}></s:Body></s:Envelope>\r\n",
        c.service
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

fn delete_args(external: u16) -> Vec<(&'static str, String)> {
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

/// Maps `external` to us, taking it over when the router says it's taken but it's ours
/// (left from an earlier run, or a renewal the router won't take as one).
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
            let ours = element(&r, "NewInternalClient") == Some(client.to_string().as_str())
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

fn upnp_one(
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
fn upnp_map(controls: &[Control], client: Ipv4Addr, port: u16) -> Result<Mapping, PortMapError> {
    let mut last = String::from("no service");
    for c in controls {
        let mut ports = vec![port];
        for _ in 0..3 {
            ports.push(49152 + u16::from_le_bytes(super::crypto::random_array()) % 16384);
        }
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

/// Exercises PCP, NAT-PMP, SSDP, HTTP, chunked-encoding, URL, and UPnP XML parsers (for fuzz testing).
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub fn fuzz_portmap(data: &[u8]) {
    let nonce = [0u8; 12];
    let _ = parse_pcp(data, &nonce, 1234);
    let _ = parse_natpmp(data, 1234);
    let _ = parse_natpmp_addr(data);
    let _ = dechunk(data);
    let _ = parse_http(data);
    let _ = complete(data);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = parse_url(s);
        let _ = clean(s);
        let _ = header(s, "location");
        let _ = elements(s, "service");
        let _ = element(s, "controlURL");
        let _ = unescape(s);
        let mut out = Vec::new();
        let _ = take_ssdp_reply(&mut out, Ipv4Addr::new(192, 168, 1, 1), s, None);
    }
}

#[cfg(test)]
mod tests;
