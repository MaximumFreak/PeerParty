//! Port mapping: asks the router to forward our UDP port (PCP, NAT-PMP, then UPnP IGD).
//! Leases renew at half-life and are deleted on stop/exit; crashes expire with the lease
//! (permanent UPnP leases are replaced on next run). Only the LAN router is queried,
//! off-host description/control URLs are ignored, replies are size-capped, and nothing
//! here logs an address.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

mod chunked;
mod upnp;

#[cfg(any(test, feature = "test-util"))]
use chunked::dechunk;
#[cfg(test)]
use upnp::sort_controls;
use upnp::{
    Control, delete_args, describe, from_gateway, soap, take_ssdp_reply, upnp_map, upnp_one,
};
#[cfg(feature = "test-util")]
use upnp::{clean, header, unescape};
#[cfg(any(test, feature = "test-util"))]
use upnp::{complete, element, elements, parse_http, parse_url};

/// PCP and NAT-PMP servers listen here on the gateway.
pub const PMP_PORT: u16 = 5351;
/// The lease asked for with PCP and NAT-PMP (routers may give less).
const LEASE: u32 = 7200;
const SSDP: (Ipv4Addr, u16) = (Ipv4Addr::new(239, 255, 255, 250), 1900);
#[cfg(test)]
const UPNP_LEASE: u32 = 3600;

/// SSDP-discovered LAN gateways (`(addr, description_url)`), filtered to `gateway` if known.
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
        let Some(slice) = buf.get(..n) else { continue };
        let text = String::from_utf8_lossy(slice);
        if take_ssdp_reply(&mut out, ip, &text, gateway) {
            // The first answer is usually all there is: don't wait out the rest.
            until = until.min(Instant::now() + Duration::from_millis(300));
        }
    }
    out
}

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
    /// Peers' external address for this mapping, or `None` if unknown or non-public (double NAT).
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

/// Default gateway LAN address (next hop to the internet), if any. Sends nothing.
pub fn default_gateway() -> Option<Ipv4Addr> {
    let gw = crate::sys::default_gateway()?;
    (is_lan(gw) && !gw.is_loopback()).then_some(gw)
}

/// Asks the router to forward UDP `port` to `client`: PCP, NAT-PMP, then UPnP.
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
                    if let Some(pkt) = buf.get(..n)
                        && let Some(t) = parse(pkt)
                    {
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

fn be16(d: &[u8]) -> Option<u16> {
    let [b0, b1, ..] = d else { return None };
    Some(u16::from_be_bytes([*b0, *b1]))
}

fn be32(d: &[u8]) -> Option<u32> {
    let [b0, b1, b2, b3, ..] = d else { return None };
    Some(u32::from_be_bytes([*b0, *b1, *b2, *b3]))
}

fn pcp_request(
    client: Ipv4Addr,
    nonce: &[u8; 12],
    internal: u16,
    external: u16,
    lifetime: u32,
) -> [u8; 60] {
    let mut p = [0u8; 60];
    p[..2].copy_from_slice(&[2, 1]);
    p[4..8].copy_from_slice(&lifetime.to_be_bytes());
    p[8..24].copy_from_slice(&client.to_ipv6_mapped().octets());
    p[24..36].copy_from_slice(nonce);
    p[36] = 17;
    p[40..42].copy_from_slice(&internal.to_be_bytes());
    p[42..44].copy_from_slice(&external.to_be_bytes());
    p[44..60].copy_from_slice(&Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
    p
}

type PcpOk = (u16, Option<Ipv4Addr>, u32);

fn parse_pcp(d: &[u8], nonce: &[u8; 12], internal: u16) -> Option<Result<PcpOk, Fail>> {
    if d.len() >= 2 && d.first() == Some(&0) {
        return Some(Err(Fail::OldVersion));
    }
    if d.len() < 60
        || d.first() != Some(&2)
        || d.get(1) != Some(&0x81)
        || d.get(24..36) != Some(nonce.as_slice())
        || d.get(36) != Some(&17)
        || be16(d.get(40..)?) != Some(internal)
    {
        return None;
    }
    let result_code = *d.get(3)?;
    if result_code != 0 {
        return Some(Err(Fail::No(format!("refused (result {result_code})"))));
    }
    let ip_bytes: [u8; 16] = d.get(44..60)?.try_into().ok()?;
    let ip = Ipv6Addr::from(ip_bytes)
        .to_ipv4_mapped()
        .filter(|ip| !ip.is_unspecified());
    Some(Ok((be16(d.get(42..)?)?, ip, be32(d.get(4..)?)?)))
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
    let [0, 129, r0, r1, ..] = d else { return None };
    if d.len() < 8 {
        return None;
    }
    let r = u16::from_be_bytes([*r0, *r1]);
    let int_ok = d.get(8..).and_then(be16) == Some(internal);
    match r {
        // Some refusals (unsupported version or opcode) are only the 8-byte header
        // (RFC 6886 3.5), with no ports to match.
        r if r != 0 && (d.len() < 16 || int_ok) => {
            Some(Err(Fail::No(format!("refused (result {r})"))))
        }
        0 if d.len() >= 16 && int_ok => Some(Ok((be16(d.get(10..)?)?, be32(d.get(12..)?)?))),
        _ => None,
    }
}

fn parse_natpmp_addr(d: &[u8]) -> Option<Ipv4Addr> {
    let [0, 128, 0, 0, _, _, _, _, a, b, c, e, ..] = d else {
        return None;
    };
    Some(Ipv4Addr::new(*a, *b, *c, *e))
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

/// Exercises PCP, NAT-PMP, SSDP, HTTP, chunked-encoding, URL, and UPnP XML parsers (for fuzz testing).
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub fn fuzz_portmap(data: &[u8]) {
    let nonce = [0u8; 12];
    let _ = (parse_pcp(data, &nonce, 1234), parse_natpmp(data, 1234));
    let _ = (parse_natpmp_addr(data), dechunk(data));
    let _ = (parse_http(data), complete(data));
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = (parse_url(s), clean(s), header(s, "location"));
        let _ = (
            elements(s, "service"),
            element(s, "controlURL"),
            unescape(s),
        );
        let mut out = Vec::new();
        let _ = take_ssdp_reply(&mut out, Ipv4Addr::new(192, 168, 1, 1), s, None);
    }
}

#[cfg(test)]
mod tests;
