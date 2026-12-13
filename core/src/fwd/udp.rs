use super::*;

/// Encodes a forwarded UDP frame (`[dst_be16, src_be16, payload...]`) into `out` without
/// heap allocation, returning the populated slice.
pub(super) fn frame_udp_into<'a>(
    dst: u16,
    src: u16,
    payload: &[u8],
    out: &'a mut [u8],
) -> Option<&'a [u8]> {
    let total = 4 + payload.len();
    if total > out.len() {
        return None;
    }
    out[0..2].copy_from_slice(&dst.to_be_bytes());
    out[2..4].copy_from_slice(&src.to_be_bytes());
    out[4..total].copy_from_slice(payload);
    Some(&out[..total])
}

/// Reusable receive buffers for one UDP alias thread (`frame` carries the pre-populated
/// 4-byte `[remote, local]` header so single-datagram receives need zero copies).
pub(super) struct UdpAliasBuf {
    pub(super) frame: Vec<u8>,
    pub(super) extra: Vec<Vec<u8>>,
    pub(super) batch: Vec<(usize, usize, SocketAddr)>,
}

impl UdpAliasBuf {
    pub(super) fn new(remote: u16, local: u16) -> Self {
        let mut frame = vec![0u8; 65536 + 4];
        frame[0..2].copy_from_slice(&remote.to_be_bytes());
        frame[2..4].copy_from_slice(&local.to_be_bytes());
        Self {
            frame,
            extra: (1..UDP_RECV_BATCH).map(|_| vec![0u8; 65536]).collect(),
            batch: Vec::with_capacity(UDP_RECV_BATCH - 1),
        }
    }
}

/// Receives one blocking datagram into `bufs.frame[4..]` and drains any immediately
/// queued burst via `recv_batch_nonblocking`, invoking `on_frame` for each datagram from
/// our game's socket. Returns `true` if at least one datagram was forwarded.
pub(super) fn pump_udp_alias_once(
    sock: &UdpSocket,
    target_ip: IpAddr,
    local_port: u16,
    bufs: &mut UdpAliasBuf,
    mut on_frame: impl FnMut(&[u8]),
) -> bool {
    let Ok((n, from)) = sock.recv_from(&mut bufs.frame[4..]) else {
        return false;
    };
    let mut forwarded = false;
    if from.port() == local_port && (from.ip() == target_ip || from.ip().is_loopback()) {
        forwarded = true;
        on_frame(&bufs.frame[..n + 4]);
    }
    bufs.batch.clear();
    crate::sys::recv_batch_nonblocking(sock, &mut bufs.extra, 0, &mut bufs.batch);
    for &(idx, len, from) in &bufs.batch {
        if from.port() != local_port || (from.ip() != target_ip && !from.ip().is_loopback()) {
            continue;
        }
        forwarded = true;
        bufs.frame[4..4 + len].copy_from_slice(&bufs.extra[idx][..len]);
        on_frame(&bufs.frame[..len + 4]);
    }
    forwarded
}

/// Parses a forwarded UDP frame (`[dst_be16, src_be16, payload...]`), rejecting empty
/// headers, zero ports and oversized payloads.
pub fn parse_udp_frame(data: &[u8]) -> Option<(u16, u16, &[u8])> {
    if data.len() < 4 || data.len() > 4 + MAX_UDP_PAYLOAD {
        return None;
    }
    let dst = u16::from_be_bytes([data[0], data[1]]);
    let src = u16::from_be_bytes([data[2], data[3]]);
    if dst == 0 {
        return None;
    }
    Some((dst, src, &data[4..]))
}

/// Infrastructure broadcast/multicast traffic that never belongs to a game's LAN browser.
pub fn is_excluded_broadcast(dest: SocketAddrV4) -> bool {
    let port = dest.port();
    if port == 0 || port == crate::mesh::DISCOVERY_PORT || crate::own::is_held(false, port) {
        return true;
    }
    // SSDP (1900), mDNS (5353), LLMNR (5355), NetBIOS (137/138), DHCP (67/68), WS-Discovery (3702).
    matches!(port, 67 | 68 | 137 | 138 | 1900 | 3702 | 5353 | 5355)
}

pub(super) struct Alias {
    pub(super) sock: UdpSocket,
    pub(super) addr: SocketAddr,
    pub(super) peer: PeerId,
    /// The peer's port: the header's `src` going out, its `dst` coming in.
    pub(super) remote: u16,
    /// Our game's port.
    pub(super) local: u16,
    /// Where our game listens (loopback, `[::1]`, or the address it bound to).
    pub(super) target: SocketAddr,
    /// The peer's stand-in, worked out once: `udp_from` is asked for every datagram the
    /// game reads, and the stand-in is an HMAC.
    pub(super) shown: Ipv4Addr,
    pub(super) born: Instant,
    /// When a datagram last went through, in ms after `born` (`touch`), as both
    /// directions note it per datagram.
    pub(super) last_ms: AtomicU64,
    pub(super) dead: AtomicBool,
    /// The alias's own port is ours, not the game's.
    pub(super) _own: crate::own::Held,
}

#[derive(Default)]
pub(super) struct UdpRoutes {
    pub(super) udp: HashMap<(PeerId, u16, u16), Arc<Alias>>,
    pub(super) by_addr: HashMap<SocketAddr, Arc<Alias>>,
}

impl Alias {
    pub(super) fn touch(&self) {
        self.last_ms
            .store(self.born.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// How long since a datagram last went through.
    pub(super) fn idle(&self) -> Duration {
        self.born
            .elapsed()
            .saturating_sub(Duration::from_millis(self.last_ms.load(Ordering::Relaxed)))
    }
}

impl Forwarder {
    /// Whether `ip` is a broadcast or multicast destination (255.255.255.255, 224.0.0.0/4,
    /// the virtual LAN broadcast `10.255.255.255`, or a local adapter's directed subnet
    /// broadcast).
    pub fn is_broadcast_dest(&self, ip: Ipv4Addr) -> bool {
        if ip.is_broadcast() || ip.is_multicast() || ip == Ipv4Addr::new(10, 255, 255, 255) {
            return true;
        }
        if ip.is_loopback() || ip.is_unspecified() {
            return false;
        }
        let mut st = self.st.lock();
        if st.subnets_at.is_none_or(|t| t.elapsed() >= SUBNETS_FRESH) {
            st.subnets = crate::mesh::subnet_broadcasts();
            st.subnets_at = Some(Instant::now());
        }
        st.subnets.contains(&ip)
    }

    /// Relays a copy of an outbound game UDP broadcast/multicast datagram to internet
    /// peers, and in virtual LAN mode to remote-PC LAN peers too (same-PC virtual LAN
    /// slots already receive the direct loopback fan-out).
    pub fn relay_broadcast(&self, local: u16, dest: SocketAddrV4, payload: &[u8]) {
        if local == 0
            || payload.is_empty()
            || payload.len() > MAX_BROADCAST_PAYLOAD
            || crate::own::is_held(false, local)
            || is_excluded_broadcast(dest)
            || !self.is_broadcast_dest(*dest.ip())
        {
            return;
        }
        let vlan = self.vlan_mode.load(Ordering::Relaxed);
        let standing = self.lan.peers_by_standing();
        let mut peers = [PeerId([0; 16]); MAX_BROADCAST_PEERS];
        let mut n_peers = 0usize;
        {
            let mut st = self.st.lock();
            for p in standing {
                if self.should_relay_to(p, &st.local_peers, vlan) {
                    peers[n_peers] = p;
                    n_peers += 1;
                    if n_peers == MAX_BROADCAST_PEERS {
                        break;
                    }
                }
            }
            self.has_relay.store(n_peers > 0, Ordering::Relaxed);
            if n_peers == 0 {
                return;
            }
            let now = Instant::now();
            let prev = st.bcast_at.unwrap_or(now);
            let tokens = if st.bcast_at.is_none() {
                BROADCAST_BURST
            } else {
                (st.bcast_tokens
                    + now.saturating_duration_since(prev).as_secs_f32()
                        / BROADCAST_EVERY.as_secs_f32())
                .min(BROADCAST_BURST)
            };
            st.bcast_at = Some(now);
            if tokens < 1.0 {
                st.bcast_tokens = tokens;
                return;
            }
            st.bcast_tokens = tokens - 1.0;
            // Ensure a brand-new ephemeral broadcaster socket is visible to replies without
            // waiting out OWNER_REFRESH.
            if st
                .owned
                .as_ref()
                .is_some_and(|(_, o)| o.get(Proto::Udp, local).is_none())
            {
                st.owned = None;
            }
        }
        self.ensure_pump();
        let mut stack_buf = [0u8; 4 + MAX_BROADCAST_PAYLOAD];
        let Some(framed) = frame_udp_into(dest.port(), local, payload, &mut stack_buf) else {
            return;
        };
        for &peer in &peers[..n_peers] {
            self.lan
                .send(peer, UDP_SOCKET, DATA, framed, false, true, true);
        }
    }

    /// Where a UDP datagram from our game's port `local` to `dest` should really go,
    /// when `dest` is a peer's stand-in or virtual LAN address.
    pub fn udp_dest(&self, dest: SocketAddrV4, local: u16) -> Option<SocketAddr> {
        let ip = *dest.ip();
        let vlan_lookup = if is_stand_in(ip) {
            false
        } else if is_vlan_ip(ip) {
            true
        } else {
            return None;
        };
        let peer = {
            let mut st = self.st.lock();
            self.peer_at_locked(&mut st, ip, vlan_lookup)?
        };
        let key = (peer, dest.port(), local);
        let existing = self
            .udp_routes
            .read()
            .udp
            .get(&key)
            .filter(|a| !a.dead.load(Ordering::Relaxed))
            .map(|a| {
                a.touch();
                a.addr
            });
        self.ensure_pump();
        if let Some(addr) = existing {
            return Some(addr);
        }
        let a = self.alias(peer, dest.port(), local, ip)?;
        a.touch();
        Some(a.addr)
    }

    /// What our game should see as the sender of a datagram from `from`: the peer's
    /// stand-in and port, when `from` is one of our aliases.
    pub fn udp_from(&self, from: SocketAddr) -> Option<SocketAddrV4> {
        let routes = self.udp_routes.read();
        let a = routes.by_addr.get(&from)?;
        Some(SocketAddrV4::new(a.shown, a.remote))
    }

    pub(super) fn alias(
        &self,
        peer: PeerId,
        remote: u16,
        local: u16,
        shown: Ipv4Addr,
    ) -> Option<Arc<Alias>> {
        let key = (peer, remote, local);
        if let Some(a) = self.udp_routes.read().udp.get(&key)
            && !a.dead.load(Ordering::Relaxed)
        {
            return Some(a.clone());
        }
        let ip = self
            .owner(Proto::Udp, local)
            .map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |p| p.udp_target());
        let me = self.arc()?;
        let is_public = self.lan.peer_trust(peer).is_none_or(|t| t == Trust::Public);
        let mut routes = self.udp_routes.write();
        if let Some(a) = routes.udp.get(&key)
            && !a.dead.load(Ordering::Relaxed)
        {
            return Some(a.clone());
        }
        if routes.udp.keys().filter(|(p, _, _)| *p == peer).count() >= MAX_UDP_PER_PEER {
            return None;
        }
        if is_public {
            let total_pub = routes
                .udp
                .keys()
                .filter(|(p, _, _)| self.lan.peer_trust(*p).is_none_or(|t| t == Trust::Public))
                .count();
            if total_pub >= MAX_PUBLIC_UDP_TOTAL {
                return None;
            }
        }
        let sock = UdpSocket::bind((ip, 0)).ok()?;
        let addr = sock.local_addr().ok()?;
        if !ip.is_loopback() {
            self.lan_aliases.store(true, Ordering::Relaxed);
        }
        sock.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
        let a = Arc::new(Alias {
            sock,
            addr,
            peer,
            remote,
            local,
            target: SocketAddr::new(ip, local),
            shown,
            born: Instant::now(),
            last_ms: AtomicU64::new(0),
            dead: AtomicBool::new(false),
            _own: crate::own::udp(addr.port()),
        });
        routes.udp.insert(key, a.clone());
        routes.by_addr.insert(addr, a.clone());
        drop(routes);
        let a2 = a.clone();
        let spawned = thread::Builder::new()
            .name("peerparty-ipfwd-udp".into())
            .spawn(move || {
                let mut bufs = UdpAliasBuf::new(a2.remote, a2.local);
                loop {
                    if a2.dead.load(Ordering::Relaxed) || a2.idle() > UDP_IDLE {
                        break;
                    }
                    if pump_udp_alias_once(&a2.sock, a2.target.ip(), a2.local, &mut bufs, |pkt| {
                        me.lan
                            .send(a2.peer, UDP_SOCKET, DATA, pkt, false, true, true);
                    }) {
                        a2.touch();
                    }
                }
                a2.dead.store(true, Ordering::Relaxed);
                let mut routes = me.udp_routes.write();
                if routes.udp.get(&key).is_some_and(|x| Arc::ptr_eq(x, &a2)) {
                    routes.udp.remove(&key);
                }
                if routes
                    .by_addr
                    .get(&a2.addr)
                    .is_some_and(|x| Arc::ptr_eq(x, &a2))
                {
                    routes.by_addr.remove(&a2.addr);
                }
            });
        if spawned.is_err() {
            a.dead.store(true, Ordering::Relaxed);
            let mut routes = self.udp_routes.write();
            if routes.udp.get(&key).is_some_and(|x| Arc::ptr_eq(x, &a)) {
                routes.udp.remove(&key);
            }
            if routes
                .by_addr
                .get(&a.addr)
                .is_some_and(|x| Arc::ptr_eq(x, &a))
            {
                routes.by_addr.remove(&a.addr);
            }
            return None;
        }
        Some(a)
    }

    /// Token bucket for unsolicited inbound UDP frames from a `Trust::Public` peer
    /// (discovery probes/adverts to ports we haven't replied to yet). Once our game
    /// answers that peer, `answering == true` and gameplay traffic isn't throttled here.
    pub(super) fn take_public_udp_budget(&self, peer: PeerId) -> bool {
        let mut st = self.st.lock();
        let now = Instant::now();
        if !st.pub_udp_budget.contains_key(&peer)
            && st.pub_udp_budget.len() >= MAX_PUBLIC_BUDGET_PEERS
        {
            // Evict the oldest idle entry to keep memory bounded.
            if let Some((&oldest, _)) = st.pub_udp_budget.iter().min_by_key(|(_, (_, at))| *at) {
                st.pub_udp_budget.remove(&oldest);
            }
        }
        let entry = st
            .pub_udp_budget
            .entry(peer)
            .or_insert((PUBLIC_UNSOLICITED_UDP_BURST, now));
        let elapsed = now.saturating_duration_since(entry.1).as_secs_f32();
        let tokens = (entry.0 + elapsed / PUBLIC_UNSOLICITED_UDP_EVERY.as_secs_f32())
            .min(PUBLIC_UNSOLICITED_UDP_BURST);
        entry.1 = now;
        if tokens < 1.0 {
            entry.0 = tokens;
            return false;
        }
        entry.0 = tokens - 1.0;
        true
    }
}
