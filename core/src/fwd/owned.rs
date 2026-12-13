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
    /// The tables can't be read here: every port counts as open, on loopback, and none
    /// as kept to this PC.
    pub(super) all: bool,
}

impl Owned {
    pub(super) fn get(&self, proto: Proto, port: u16) -> Option<Port> {
        if self.all {
            return Some(Port {
                ip: Ipv4Addr::LOCALHOST,
                loopback4: false,
                loopback6: false,
                v4: true,
                v6: true,
            });
        }
        self.ports.get(&(proto, port)).copied()
    }

    pub(super) fn add(&mut self, proto: Proto, rows: &[Row]) {
        for r in rows {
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
        owned.add(
            Proto::Tcp,
            &tcp.into_iter().map(Row::of).collect::<Vec<_>>(),
        );
        owned.add(
            Proto::Udp,
            &udp.into_iter().map(Row::of).collect::<Vec<_>>(),
        );
        owned
    }
}
