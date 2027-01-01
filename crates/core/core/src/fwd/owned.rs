use super::*;

/// Whether `ip` is in the stand-in range (198.18.0.0/15).
pub fn is_stand_in(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 198 && o[1] & 0xfe == 18
}

/// Whether `ip` is in PeerParty's virtual LAN range (`10.240.0.0/12`).
pub fn is_vlan_ip(ip: Ipv4Addr) -> bool {
    crate::redact::is_vlan_ip(ip)
}

/// Whether `ip` is any synthetic peer address carried by the forwarder (either a `198.18/15`
/// stand-in or a `10.240/12` virtual LAN address).
pub fn is_routable(ip: Ipv4Addr) -> bool {
    is_stand_in(ip) || is_vlan_ip(ip)
}

/// Whether any non-loopback, non-unspecified local interface network in `nets`
/// (`(address, mask)` wire bytes) overlaps PeerParty's RFC 1918 range (`10.240.0.0/12`).
/// Ignores PeerParty's own loopback backing addresses (`127.100.0.1..=16`).
pub(super) fn ipv4_networks_overlap_vlan(nets: &[([u8; 4], [u8; 4])]) -> bool {
    let base = u32::from(Ipv4Addr::new(10, 240, 0, 0));
    let vlan_mask = u32::from(Ipv4Addr::new(255, 240, 0, 0));
    nets.iter().any(|(addr, mask)| {
        let ip = Ipv4Addr::from(*addr);
        if ip.is_loopback() || ip.is_unspecified() || is_vlan_backing(ip) {
            return false;
        }
        let mask_bits = u32::from_be_bytes(*mask);
        if mask_bits == 0 {
            return is_vlan_ip(ip);
        }
        let common = vlan_mask & mask_bits;
        (u32::from(ip) & common) == (base & common)
    })
}

/// Whether any local network adapter on this PC overlaps `10.240.0.0/12`.
pub fn local_overlaps_vlan_range() -> bool {
    ipv4_networks_overlap_vlan(&crate::sys::ipv4_networks())
}

/// Whether internet stand-in addresses default to RFC 1918 `10.240.0.0/12` on this PC
/// (`true` when no local network adapter overlaps `10.240.0.0/12`; otherwise falls back
/// to `198.18.0.0/15`).
pub fn default_rfc1918_stand_in() -> bool {
    !local_overlaps_vlan_range()
}

/// Maximum number of game ports reported by `Forwarder::listening_ports`.
pub(super) const MAX_LISTENING_PORTS: usize = 8;

/// First dynamic/ephemeral UDP port (IANA / Windows default); client UDP sockets
/// in this range are skipped by `listening_ports` unless TCP also listens there.
const EPHEMERAL_PORT_START: u16 = 49_152;

/// Normalizes an IPv4-mapped IPv6 address (e.g. `::ffff:127.0.0.1:P`) to its IPv4
/// equivalent so socket-table and alias lookups match across dual-stack sockets.
pub(super) fn normalize_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::V4(SocketAddrV4::new(v4, v6.port())),
            None => SocketAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// Whether `ip` is one of PeerParty's kernel loopback backing addresses for network-exposed
/// virtual LAN sockets (`127.100.0.1`..`127.100.0.16`). Those sockets were originally bound
/// to `0.0.0.0` or a virtual LAN IP (never loopback-only), so public sessions may reach
/// them while genuine `127.0..63.x.y` loopback sockets stay private to this PC.
pub fn is_vlan_backing(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 127 && o[1] == 100 && o[2] == 0 && (1..=16).contains(&o[3])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Port {
    /// Where IPv4 traffic for it goes: the first IPv4 socket's own address, loopback
    /// for "any" (or when only IPv6 sockets have the port).
    pub(super) ip: Ipv4Addr,
    /// An IPv4 socket on it is bound to loopback only (127.x): the game keeps the port
    /// to this PC. Any one is enough: a socket bound to 127.0.0.1 gets loopback traffic
    /// before one bound to every address.
    pub(super) loopback4: bool,
    /// The same for its IPv6 sockets (`::1`, or IPv4-mapped loopback).
    pub(super) loopback6: bool,
    /// An IPv4 socket has it.
    pub(super) v4: bool,
    /// An IPv6 socket has it.
    pub(super) v6: bool,
}

impl Port {
    /// Whether the socket a datagram for it reaches (the IPv4 one if there is one) is
    /// kept to this PC.
    pub(super) fn kept_local(&self) -> bool {
        if self.v4 {
            self.loopback4
        } else {
            self.loopback6
        }
    }

    /// Where UDP traffic for this port goes: the IPv4 socket's address when there is
    /// one, otherwise `[::1]` for an IPv6-only socket.
    pub(super) fn udp_target(&self) -> IpAddr {
        if self.v4 {
            IpAddr::V4(self.ip)
        } else {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        }
    }

    /// Where to connect, in order: the IPv4 socket's address, then `[::1]` if an IPv6
    /// socket of the game's has the port (never another program's). For a public
    /// player, neither one the game keeps to this PC.
    pub(super) fn connect_to(&self, public: bool) -> Vec<IpAddr> {
        let mut to = Vec::new();
        if self.v4 && !(public && self.loopback4) {
            to.push(IpAddr::V4(self.ip));
        }
        if self.v6 && !(public && self.loopback6) {
            to.push(IpAddr::V6(Ipv6Addr::LOCALHOST));
        }
        to
    }
}

/// One row of the socket tables that's ours: its port, its IPv4 address (`None` for an
/// IPv6 socket) and whether it's bound to loopback only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) port: u16,
    pub(super) v4: Option<Ipv4Addr>,
    pub(super) loopback: bool,
}

impl Row {
    /// The row of a socket at `addr`. Virtual LAN backing sockets (`127.100.0.1..16`) were
    /// originally bound to `0.0.0.0` or a virtual LAN IP rather than loopback, so they are
    /// not marked loopback-only; genuine `127.0..63.x.y` binds stay loopback-only.
    pub(super) fn of(addr: SocketAddr) -> Row {
        match addr {
            SocketAddr::V4(a) => Row {
                port: a.port(),
                v4: Some(*a.ip()),
                loopback: a.ip().is_loopback() && !is_vlan_backing(*a.ip()),
            },
            SocketAddr::V6(a) => {
                let ip = a.ip();
                let loopback = ip.is_loopback()
                    || ip
                        .to_ipv4_mapped()
                        .is_some_and(|v| v.is_loopback() && !is_vlan_backing(v));
                Row {
                    port: a.port(),
                    v4: None,
                    loopback,
                }
            }
        }
    }
}

/// The ports this process has open, from the system's socket tables: TCP listeners and
/// UDP sockets.
#[derive(Default)]
pub(super) struct Owned {
    pub(super) ports: HashMap<(Proto, u16), Port>,
    /// The tables can't be read here: every port counts as open on loopback for
    /// Room/LAN peers, and as kept to this PC so public peers fail closed.
    pub(super) all: bool,
}

impl Owned {
    pub(super) fn get(&self, proto: Proto, port: u16) -> Option<Port> {
        if self.all {
            return Some(Port {
                ip: Ipv4Addr::LOCALHOST,
                loopback4: true,
                loopback6: true,
                v4: true,
                v6: true,
            });
        }
        self.ports.get(&(proto, port)).copied()
    }

    #[cfg(test)]
    pub(super) fn add(&mut self, proto: Proto, rows: &[Row]) {
        for r in rows {
            self.add_row(proto, r);
        }
    }

    fn add_row(&mut self, proto: Proto, r: &Row) {
        let p = self.ports.entry((proto, r.port)).or_insert(Port {
            ip: Ipv4Addr::LOCALHOST,
            loopback4: false,
            loopback6: false,
            v4: false,
            v6: false,
        });
        match r.v4 {
            Some(ip) => {
                // The first IPv4 row gives the address, as it did when one port was
                // looked up at a time.
                if !p.v4 {
                    p.ip = if ip.is_unspecified() {
                        Ipv4Addr::LOCALHOST
                    } else {
                        ip
                    };
                }
                p.v4 = true;
                p.loopback4 |= r.loopback;
            }
            None => {
                p.v6 = true;
                p.loopback6 |= r.loopback;
            }
        }
    }

    /// This process's TCP listeners and UDP sockets (IPv4 rows first).
    pub(super) fn read() -> Owned {
        let pid = std::process::id();
        let (Some(tcp), Some(udp)) = (
            crate::sys::sockets_of(pid, true),
            crate::sys::sockets_of(pid, false),
        ) else {
            return Owned {
                ports: HashMap::new(),
                all: true,
            };
        };
        let mut owned = Owned::default();
        for s in tcp {
            owned.add_row(Proto::Tcp, &Row::of(s));
        }
        for s in udp {
            owned.add_row(Proto::Udp, &Row::of(s));
        }
        owned
    }

    /// Returns this process's open non-infrastructure game ports as `(tcp, port)` pairs,
    /// excluding PeerParty's own sockets (`own::is_held`), optionally excluding
    /// loopback-only ports, and excluding high ephemeral UDP ports unless TCP also
    /// listens on the same port. Sorted with TCP listeners first, ascending by port,
    /// and capped to `MAX_LISTENING_PORTS`.
    pub(super) fn listening_ports_from(&self, exclude_loopback_only: bool) -> Vec<(bool, u16)> {
        if self.all {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (&(proto, port), info) in &self.ports {
            let tcp = proto == Proto::Tcp;
            if port == 0 || is_infra_port(port) || crate::own::is_held(tcp, port) {
                continue;
            }
            if exclude_loopback_only {
                let kept = match proto {
                    Proto::Udp => info.kept_local(),
                    Proto::Tcp => info.connect_to(true).is_empty(),
                };
                if kept {
                    continue;
                }
            }
            if !tcp && port >= EPHEMERAL_PORT_START && !self.ports.contains_key(&(Proto::Tcp, port))
            {
                continue;
            }
            out.push((tcp, port));
        }
        out.sort_unstable_by_key(|&(tcp, port)| (!tcp, port));
        out.truncate(MAX_LISTENING_PORTS);
        out
    }
}
