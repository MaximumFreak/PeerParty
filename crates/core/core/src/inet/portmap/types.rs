use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Control {
    pub(super) host: SocketAddr,
    pub(super) path: String,
    pub(super) service: String,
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
    pub(super) client: Ipv4Addr,
    pub(super) gateway: SocketAddr,
    pub(super) nonce: [u8; 12],
    pub(super) control: Option<Control>,
}

pub(super) fn is_lan(ip: Ipv4Addr) -> bool {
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
