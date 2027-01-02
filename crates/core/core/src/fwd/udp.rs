use super::*;

/// Encodes a forwarded UDP frame (`[dst_be16, src_be16, payload...]`) into `out` without
/// heap allocation, returning the populated slice.
pub(super) fn frame_udp_into<'a>(
    dst: u16,
    src: u16,
    payload: &[u8],
    out: &'a mut [u8],
) -> Option<&'a [u8]> {
    let total = 4usize.checked_add(payload.len())?;
    let (hdr, rest) = out.split_at_mut_checked(4)?;
    let dst_b = dst.to_be_bytes();
    let src_b = src.to_be_bytes();
    hdr.copy_from_slice(&[dst_b[0], dst_b[1], src_b[0], src_b[1]]);
    rest.get_mut(..payload.len())?.copy_from_slice(payload);
    out.get(..total)
}

/// Reusable receive buffers shared by the UDP alias reactor thread: `extra` holds up to
/// `UDP_RECV_BATCH` raw datagrams drained non-blockingly per readable alias, and `frame`
/// carries the 4-byte `[remote, local]` header followed by the payload.
pub(super) struct UdpAliasBuf {
    pub(super) frame: Vec<u8>,
    pub(super) extra: Vec<Vec<u8>>,
    pub(super) batch: Vec<(usize, usize, SocketAddr)>,
}

impl UdpAliasBuf {
    pub(super) fn new() -> Self {
        Self {
            frame: vec![0u8; 65536 + 4],
            extra: (0..UDP_RECV_BATCH).map(|_| vec![0u8; 65536 + 4]).collect(),
            batch: Vec::with_capacity(UDP_RECV_BATCH),
        }
    }
}

/// Drains up to `UDP_RECV_BATCH` immediately-available datagrams from a non-blocking
/// alias socket, prepends `[remote_port, local_port]` in place using 4-byte buffer
/// headroom, and invokes `on_frame` for each datagram from our game's socket. Returns
/// `true` if at least one datagram was forwarded.
pub(super) fn drain_udp_alias(
    sock: &UdpSocket,
    target_ip: IpAddr,
    remote_port: u16,
    local_port: u16,
    bufs: &mut UdpAliasBuf,
    mut on_frame: impl FnMut(&[u8]),
) -> bool {
    bufs.batch.clear();
    crate::sys::recv_batch_nonblocking_with_headroom(sock, &mut bufs.extra, 0, 4, &mut bufs.batch);
    let [r0, r1] = remote_port.to_be_bytes();
    let [l0, l1] = local_port.to_be_bytes();
    let hdr_bytes = [r0, r1, l0, l1];
    if bufs.batch.is_empty() {
        // Fallback single non-blocking read: receives 0-byte datagrams and clears pending
        // socket errors (e.g. ICMP port unreachable) that FIONREAD reports as 0 bytes.
        if let Some(hdr) = bufs.frame.get_mut(..4) {
            hdr.copy_from_slice(&hdr_bytes);
        } else {
            return false;
        }
        let Some(body) = bufs.frame.get_mut(4..) else {
            return false;
        };
        if let Ok((n, from)) = sock.recv_from(body)
            && from.port() == local_port
            && {
                let ip = normalize_addr(from).ip();
                ip == target_ip || ip.is_loopback()
            }
            && let Some(pkt) = bufs.frame.get(..n + 4)
        {
            on_frame(pkt);
            return true;
        }
        return false;
    }
    let mut forwarded = false;
    for &(idx, len, from) in &bufs.batch {
        let ip = normalize_addr(from).ip();
        if from.port() != local_port || (ip != target_ip && !ip.is_loopback()) {
            continue;
        }
        let Some(buf) = bufs.extra.get_mut(idx) else {
            continue;
        };
        let Some(hdr) = buf.get_mut(..4) else {
            continue;
        };
        hdr.copy_from_slice(&hdr_bytes);
        let Some(pkt) = buf.get(..len + 4) else {
            continue;
        };
        forwarded = true;
        on_frame(pkt);
    }
    forwarded
}

/// Parses a forwarded UDP frame (`[dst_be16, src_be16, payload...]`), rejecting empty
/// headers, zero ports and oversized payloads.
pub fn parse_udp_frame(data: &[u8]) -> Option<(u16, u16, &[u8])> {
    if data.len() > 4 + MAX_UDP_PAYLOAD {
        return None;
    }
    let [d0, d1, s0, s1, rest @ ..] = data else {
        return None;
    };
    let dst = u16::from_be_bytes([*d0, *d1]);
    let src = u16::from_be_bytes([*s0, *s1]);
    if dst == 0 {
        return None;
    }
    Some((dst, src, rest))
}

/// Infrastructure broadcast/multicast ports that never belong to a game's LAN browser
/// or Direct Connect port list.
pub(super) fn is_infra_port(port: u16) -> bool {
    if port == 0 || port == crate::mesh::DISCOVERY_PORT {
        return true;
    }
    // SSDP (1900), mDNS (5353), LLMNR (5355), NetBIOS (137/138), DHCP (67/68), WS-Discovery (3702).
    matches!(port, 67 | 68 | 137 | 138 | 1900 | 3702 | 5353 | 5355)
}

/// Infrastructure broadcast/multicast traffic that never belongs to a game's LAN browser.
pub fn is_excluded_broadcast(dest: SocketAddrV4) -> bool {
    let port = dest.port();
    is_infra_port(port) || crate::own::is_held(false, port)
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
    pub(super) route_gen: u64,
}

pub(super) fn is_fatal_socket_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(err.raw_os_error(), Some(libc::EBADF | libc::ENOTSOCK))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::WSAENOTSOCK;
        matches!(err.raw_os_error(), Some(code) if code == WSAENOTSOCK)
    }
}

struct WakeSocket {
    sock: UdpSocket,
    addr: SocketAddr,
    // Declared after `sock` so the OS socket closes before its port is unregistered.
    _own: crate::own::Held,
}

impl WakeSocket {
    fn new() -> Option<Self> {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let addr = sock.local_addr().ok()?;
        sock.set_nonblocking(true).ok()?;
        let own = crate::own::udp(addr.port());
        Some(Self {
            sock,
            addr,
            _own: own,
        })
    }

    fn wake(&self) {
        let _ = self.sock.send_to(&[1], self.addr);
    }

    /// Drains pending wake datagrams. Returns `false` if the wake socket itself has a
    /// fatal descriptor error (`EBADF`/`ENOTSOCK`/`WSAENOTSOCK`) so the reactor can exit
    /// instead of busy-spinning.
    fn drain(&self) -> bool {
        let mut buf = [0u8; 64];
        for _ in 0..256 {
            match self.sock.recv_from(&mut buf) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                Err(e) if is_fatal_socket_error(&e) => return false,
                Err(_) => return true,
            }
        }
        true
    }
}

struct PollOutcome {
    wake_ready: bool,
    wake_broken: bool,
}

pub(super) struct UdpReactorHandle {
    wake: Arc<WakeSocket>,
    gen_id: u64,
}

pub(super) struct UdpReactor {
    pub(super) stop: Arc<AtomicBool>,
    pub(super) state: Mutex<Option<UdpReactorHandle>>,
    next_gen: AtomicU64,
    pub(super) route_gen: AtomicU64,
    #[cfg(test)]
    pub(super) starts: AtomicUsize,
}

impl UdpReactor {
    pub(super) fn new() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            state: Mutex::new(None),
            next_gen: AtomicU64::new(1),
            route_gen: AtomicU64::new(0),
            #[cfg(test)]
            starts: AtomicUsize::new(0),
        }
    }

    pub(super) fn wake(&self) {
        if let Some(h) = self.state.lock().as_ref() {
            h.wake.wake();
        }
    }

    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.state.lock().take() {
            h.wake.wake();
        }
    }
}

fn poll_timeout_ms(deadline: Option<Instant>) -> i32 {
    match deadline {
        Some(dl) => {
            let rem = dl.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                0
            } else {
                rem.as_millis().clamp(1, i32::MAX as u128) as i32
            }
        }
        None => i32::MAX,
    }
}

#[cfg(unix)]
type PollFd = libc::pollfd;

#[cfg(unix)]
fn poll_udp_sockets(
    wake: &UdpSocket,
    aliases: &[Arc<Alias>],
    timeout: Duration,
    pfds: &mut Vec<PollFd>,
    ready: &mut Vec<usize>,
    invalid: &mut Vec<usize>,
    rebuild_pfds: bool,
) -> PollOutcome {
    use std::os::unix::io::AsRawFd;

    ready.clear();
    invalid.clear();
    if rebuild_pfds || pfds.len() != aliases.len() + 1 {
        pfds.clear();
        pfds.push(libc::pollfd {
            fd: wake.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        for a in aliases {
            pfds.push(libc::pollfd {
                fd: a.sock.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
    }
    let deadline = Instant::now().checked_add(timeout);
    loop {
        let ms = poll_timeout_ms(deadline);
        for pfd in pfds.iter_mut() {
            pfd.revents = 0;
        }
        // SAFETY: `pfds` is a valid contiguous slice of `libc::pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, ms) };
        if rc > 0 {
            let Some((wake_pfd, rest)) = pfds.split_first() else {
                return PollOutcome {
                    wake_ready: false,
                    wake_broken: false,
                };
            };
            let wake_revents = wake_pfd.revents;
            let wake_broken = (wake_revents & libc::POLLNVAL) != 0;
            let wake_ready = !wake_broken
                && (wake_revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0;
            for (i, pfd) in rest.iter().enumerate() {
                if (pfd.revents & libc::POLLNVAL) != 0 {
                    invalid.push(i);
                } else if (pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0 {
                    ready.push(i);
                }
            }
            return PollOutcome {
                wake_ready,
                wake_broken,
            };
        }
        if rc == 0 {
            return PollOutcome {
                wake_ready: false,
                wake_broken: false,
            };
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            if deadline.is_some_and(|dl| Instant::now() >= dl) {
                return PollOutcome {
                    wake_ready: false,
                    wake_broken: false,
                };
            }
            continue;
        }
        thread::sleep(Duration::from_millis(5));
        return PollOutcome {
            wake_ready: false,
            wake_broken: false,
        };
    }
}

#[cfg(windows)]
type PollFd = windows_sys::Win32::Networking::WinSock::WSAPOLLFD;

#[cfg(windows)]
fn poll_udp_sockets(
    wake: &UdpSocket,
    aliases: &[Arc<Alias>],
    timeout: Duration,
    pfds: &mut Vec<PollFd>,
    ready: &mut Vec<usize>,
    invalid: &mut Vec<usize>,
    rebuild_pfds: bool,
) -> PollOutcome {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, SOCKET, WSAGetLastError, WSAPOLLFD, WSAPoll,
    };

    ready.clear();
    invalid.clear();
    if rebuild_pfds || pfds.len() != aliases.len() + 1 {
        pfds.clear();
        pfds.push(WSAPOLLFD {
            fd: wake.as_raw_socket() as SOCKET,
            events: POLLRDNORM,
            revents: 0,
        });
        for a in aliases {
            pfds.push(WSAPOLLFD {
                fd: a.sock.as_raw_socket() as SOCKET,
                events: POLLRDNORM,
                revents: 0,
            });
        }
    }
    let deadline = Instant::now().checked_add(timeout);
    loop {
        let ms = poll_timeout_ms(deadline);
        for pfd in pfds.iter_mut() {
            pfd.revents = 0;
        }
        // SAFETY: `pfds` is a valid contiguous slice of `WSAPOLLFD` structs.
        let rc = unsafe { WSAPoll(pfds.as_mut_ptr(), pfds.len() as u32, ms) };
        if rc > 0 {
            let Some((wake_pfd, rest)) = pfds.split_first() else {
                return PollOutcome {
                    wake_ready: false,
                    wake_broken: false,
                };
            };
            let wake_revents = wake_pfd.revents;
            let wake_broken = (wake_revents & POLLNVAL) != 0;
            let wake_ready = !wake_broken && (wake_revents & (POLLRDNORM | POLLERR | POLLHUP)) != 0;
            for (i, pfd) in rest.iter().enumerate() {
                if (pfd.revents & POLLNVAL) != 0 {
                    invalid.push(i);
                } else if (pfd.revents & (POLLRDNORM | POLLERR | POLLHUP)) != 0 {
                    ready.push(i);
                }
            }
            return PollOutcome {
                wake_ready,
                wake_broken,
            };
        }
        if rc == 0 {
            return PollOutcome {
                wake_ready: false,
                wake_broken: false,
            };
        }
        // SAFETY: Called immediately after `WSAPoll` failed on this thread.
        let err = std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
        if err.kind() == std::io::ErrorKind::Interrupted {
            if deadline.is_some_and(|dl| Instant::now() >= dl) {
                return PollOutcome {
                    wake_ready: false,
                    wake_broken: false,
                };
            }
            continue;
        }
        thread::sleep(Duration::from_millis(5));
        return PollOutcome {
            wake_ready: false,
            wake_broken: false,
        };
    }
}

fn sweep_udp_aliases(me: &Forwarder, idle_limit: Duration) {
    let mut routes = me.udp_routes.write();
    let before_udp = routes.udp.len();
    let before_addr = routes.by_addr.len();
    routes.udp.retain(|_, a| {
        if a.dead.load(Ordering::Relaxed) || a.idle() > idle_limit {
            a.dead.store(true, Ordering::Relaxed);
            false
        } else {
            true
        }
    });
    routes
        .by_addr
        .retain(|_, a| !a.dead.load(Ordering::Relaxed));
    if routes.udp.len() != before_udp || routes.by_addr.len() != before_addr {
        routes.route_gen = routes.route_gen.wrapping_add(1);
        me.udp_reactor
            .route_gen
            .store(routes.route_gen, Ordering::Release);
    }
}

fn run_udp_reactor(
    weak: Weak<Forwarder>,
    stop: Arc<AtomicBool>,
    wake: Arc<WakeSocket>,
    gen_id: u64,
) {
    let mut bufs = UdpAliasBuf::new();
    let mut aliases: Vec<Arc<Alias>> = Vec::new();
    let mut pfds: Vec<PollFd> = Vec::new();
    let mut ready: Vec<usize> = Vec::new();
    let mut invalid: Vec<usize> = Vec::new();
    let mut last_sweep = Instant::now();
    let mut last_route_gen: Option<u64> = None;
    let mut force_refresh = true;
    let mut pfds_dirty = true;

    while !stop.load(Ordering::Acquire) {
        let Some(me) = weak.upgrade() else { break };
        let idle_limit = me.udp_idle_timeout();
        let sweep_every = UDP_SWEEP_INTERVAL.min(idle_limit);
        let need_sweep = last_sweep.elapsed() >= sweep_every;
        let cur_gen = me.udp_reactor.route_gen.load(Ordering::Acquire);

        if force_refresh || need_sweep || last_route_gen != Some(cur_gen) {
            aliases.clear();
            let mut has_evictable = false;
            {
                let routes = me.udp_routes.read();
                for a in routes.udp.values() {
                    if a.dead.load(Ordering::Relaxed) || a.idle() > idle_limit {
                        has_evictable = true;
                    } else {
                        aliases.push(a.clone());
                    }
                }
                last_route_gen = Some(routes.route_gen);
            }
            if has_evictable || need_sweep {
                sweep_udp_aliases(&me, idle_limit);
                last_sweep = Instant::now();
                last_route_gen = Some(me.udp_reactor.route_gen.load(Ordering::Acquire));
            }
            force_refresh = false;
            pfds_dirty = true;
        }
        if aliases.is_empty() {
            let mut guard = me.udp_reactor.state.lock();
            if me.udp_routes.read().udp.is_empty() {
                if guard.as_ref().is_some_and(|h| h.gen_id == gen_id) {
                    *guard = None;
                }
                break;
            }
            drop(guard);
            force_refresh = true;
            continue;
        }

        let timeout = sweep_every
            .saturating_sub(last_sweep.elapsed())
            .max(Duration::from_millis(1));
        // Release the strong Forwarder handle before blocking in poll/WSAPoll so dropping
        // the last external Forwarder handle triggers Drop and wakes us immediately.
        drop(me);
        if stop.load(Ordering::Acquire) {
            break;
        }

        let outcome = poll_udp_sockets(
            &wake.sock,
            &aliases,
            timeout,
            &mut pfds,
            &mut ready,
            &mut invalid,
            pfds_dirty,
        );
        pfds_dirty = false;
        if outcome.wake_ready {
            // Event::PeerLeft marks aliases dead and wakes us without bumping route_gen.
            force_refresh = true;
        }
        if outcome.wake_broken || (outcome.wake_ready && !wake.drain()) {
            break;
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        if !invalid.is_empty() {
            force_refresh = true;
        }
        for &idx in &invalid {
            if let Some(a) = aliases.get(idx) {
                a.dead.store(true, Ordering::Relaxed);
            }
        }
        if !ready.is_empty() {
            let Some(me) = weak.upgrade() else { break };
            let touch_throttle_ms = me.udp_touch_throttle_ms();
            for &idx in &ready {
                let Some(a) = aliases.get(idx) else {
                    continue;
                };
                if a.dead.load(Ordering::Relaxed) {
                    continue;
                }
                if drain_udp_alias(
                    &a.sock,
                    a.target.ip(),
                    a.remote,
                    a.local,
                    &mut bufs,
                    |pkt| {
                        me.lan
                            .send(a.peer, UDP_SOCKET, DATA, pkt, crate::SendOpts::UNRELIABLE);
                    },
                ) {
                    a.touch(touch_throttle_ms);
                }
            }
        }
    }

    aliases.clear();
    if let Some(me) = weak.upgrade() {
        let mut guard = me.udp_reactor.state.lock();
        if guard.as_ref().is_some_and(|h| h.gen_id == gen_id) {
            *guard = None;
        }
    }
}

impl Alias {
    pub(super) fn touch(&self, throttle_ms: u64) {
        let now_ms = self.born.elapsed().as_millis() as u64;
        let last = self.last_ms.load(Ordering::Relaxed);
        if throttle_ms > 0 && last != 0 && now_ms.saturating_sub(last) < throttle_ms {
            return;
        }
        self.last_ms.store(now_ms, Ordering::Relaxed);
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
        let (vlan, now) = (self.vlan_mode.load(Ordering::Relaxed), Instant::now());
        let refill = |at: Option<Instant>, tok: f32| {
            at.map_or(BROADCAST_BURST, |p| {
                let dt = now.saturating_duration_since(p).as_secs_f32();
                (tok + dt / BROADCAST_EVERY.as_secs_f32()).min(BROADCAST_BURST)
            })
        };
        {
            let mut st = self.st.lock();
            let tokens = refill(st.bcast_at, st.bcast_tokens);
            if tokens < 1.0 {
                (st.bcast_at, st.bcast_tokens) = (Some(now), tokens);
                return;
            }
        }
        let standing = self.lan.standing_relay_peers();
        let mut peers = [PeerId([0; 16]); MAX_BROADCAST_PEERS];
        let mut n_peers = 0usize;
        {
            let mut st = self.st.lock();
            let primary_net = (!vlan).then(|| Self::primary_net(&mut st)).flatten();
            for (p, is_internet, game_ip) in standing {
                let is_local_slot = st.local_peers.contains(&p);
                let peer_ip = (!is_local_slot).then_some(game_ip).flatten();
                if should_relay_peer(is_internet, peer_ip, is_local_slot, vlan, primary_net)
                    && let Some(slot) = peers.get_mut(n_peers)
                {
                    *slot = p;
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
            let tokens = refill(st.bcast_at, st.bcast_tokens);
            st.bcast_at = Some(now);
            if tokens < 1.0 {
                st.bcast_tokens = tokens;
                return;
            }
            st.bcast_tokens = tokens - 1.0;
            // Ensure a brand-new ephemeral broadcaster socket is visible to replies immediately.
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
        self.last_bcast_local.store(local, Ordering::Relaxed);
        for &peer in peers.get(..n_peers).unwrap_or(&[]) {
            self.lan
                .send(peer, UDP_SOCKET, DATA, framed, crate::SendOpts::UNRELIABLE);
        }
    }

    /// Where a UDP datagram from our game's port `local` to `dest` should really go,
    /// when `dest` is a peer's stand-in or virtual LAN address.
    pub fn udp_dest(&self, dest: SocketAddrV4, local: u16) -> Option<SocketAddr> {
        let ip = *dest.ip();
        let vlan_lookup = if is_stand_in(ip) {
            false
        } else if is_vlan_ip(ip) && self.routes_vlan_ip() {
            true
        } else {
            return None;
        };
        let peer = self.peer_at_kind(ip, vlan_lookup)?;
        let key = (peer, dest.port(), local);
        let touch_throttle_ms = self.udp_touch_throttle_ms();
        let existing = self
            .udp_routes
            .read()
            .udp
            .get(&key)
            .filter(|a| !a.dead.load(Ordering::Relaxed))
            .map(|a| {
                a.touch(touch_throttle_ms);
                a.addr
            });
        self.ensure_pump();
        if let Some(addr) = existing {
            return Some(addr);
        }
        let a = self.alias(peer, dest.port(), local, ip)?;
        a.touch(0);
        Some(a.addr)
    }

    /// What our game should see as the sender of a datagram from `from`: the peer's
    /// stand-in and port, when `from` is one of our aliases.
    pub fn udp_from(&self, from: SocketAddr) -> Option<SocketAddrV4> {
        let from = normalize_addr(from);
        let routes = self.udp_routes.read();
        let a = routes.by_addr.get(&from)?;
        if a.dead.load(Ordering::Relaxed) {
            return None;
        }
        Some(SocketAddrV4::new(a.shown, a.remote))
    }

    pub(super) fn udp_touch_throttle_ms(&self) -> u64 {
        #[cfg(test)]
        {
            let ms = self.udp_idle_ms.load(Ordering::Relaxed);
            if ms > 0 {
                return (ms / 4).min(UDP_TOUCH_THROTTLE_MS);
            }
        }
        UDP_TOUCH_THROTTLE_MS
    }

    fn udp_idle_timeout(&self) -> Duration {
        #[cfg(test)]
        {
            let ms = self.udp_idle_ms.load(Ordering::Relaxed);
            if ms > 0 {
                return Duration::from_millis(ms);
            }
        }
        UDP_IDLE
    }

    #[cfg(test)]
    pub(super) fn set_udp_idle(&self, d: Duration) {
        self.udp_idle_ms
            .store(d.as_millis().max(1) as u64, Ordering::Relaxed);
        self.udp_reactor.wake();
    }

    fn ensure_udp_reactor(&self) -> bool {
        if self.udp_reactor.stop.load(Ordering::Acquire) {
            return false;
        }
        let mut guard = self.udp_reactor.state.lock();
        if let Some(h) = guard.as_ref() {
            h.wake.wake();
            return true;
        }
        let Some(wake) = WakeSocket::new().map(Arc::new) else {
            return false;
        };
        let gen_id = self.udp_reactor.next_gen.fetch_add(1, Ordering::Relaxed);
        let weak = self.me.clone();
        let stop = self.udp_reactor.stop.clone();
        let wake_for_thread = wake.clone();
        *guard = Some(UdpReactorHandle { wake, gen_id });
        let spawned = thread::Builder::new()
            .name("peerparty-ipfwd-udp".into())
            .spawn(move || {
                run_udp_reactor(weak, stop, wake_for_thread, gen_id);
            });
        if spawned.is_err() {
            *guard = None;
            return false;
        }
        #[cfg(test)]
        self.udp_reactor.starts.fetch_add(1, Ordering::Relaxed);
        true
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
        let is_public = self.lan.peer_trust(peer).is_none_or(|t| t == Trust::Public);
        // Snapshot non-public peers before taking `udp_routes.write()` to avoid lock nesting.
        let non_public: HashSet<PeerId> = if is_public {
            let mut non_public: HashSet<PeerId> = self
                .udp_routes
                .read()
                .udp
                .keys()
                .map(|&(p, _, _)| p)
                .filter(|&p| p != peer)
                .collect();
            non_public.retain(|&p| self.lan.peer_trust(p).is_some_and(|t| t != Trust::Public));
            non_public
        } else {
            HashSet::new()
        };
        let mut routes = self.udp_routes.write();
        if let Some(a) = routes.udp.get(&key)
            && !a.dead.load(Ordering::Relaxed)
        {
            return Some(a.clone());
        }
        if !can_add_udp_alias(
            routes.udp.keys().copied(),
            peer,
            is_public,
            MAX_UDP_PER_PEER,
            MAX_PUBLIC_UDP_TOTAL,
            |p| !non_public.contains(&p),
        ) {
            return None;
        }
        let sock = UdpSocket::bind((ip, 0)).ok()?;
        let addr = sock.local_addr().ok()?;
        if !ip.is_loopback() {
            self.lan_aliases.store(true, Ordering::Relaxed);
        }
        sock.set_nonblocking(true).ok()?;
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
        routes.route_gen = routes.route_gen.wrapping_add(1);
        self.udp_reactor
            .route_gen
            .store(routes.route_gen, Ordering::Release);
        drop(routes);
        if !self.ensure_udp_reactor() {
            a.dead.store(true, Ordering::Relaxed);
            let mut routes = self.udp_routes.write();
            let mut removed = false;
            if routes.udp.get(&key).is_some_and(|x| Arc::ptr_eq(x, &a)) {
                routes.udp.remove(&key);
                removed = true;
            }
            if routes
                .by_addr
                .get(&a.addr)
                .is_some_and(|x| Arc::ptr_eq(x, &a))
            {
                routes.by_addr.remove(&a.addr);
                removed = true;
            }
            if removed {
                routes.route_gen = routes.route_gen.wrapping_add(1);
                self.udp_reactor
                    .route_gen
                    .store(routes.route_gen, Ordering::Release);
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
        if let Some(entry) = st.pub_udp_budget.get_mut(&peer) {
            let elapsed = now.saturating_duration_since(entry.1).as_secs_f32();
            let tokens = (entry.0 + elapsed / PUBLIC_UNSOLICITED_UDP_EVERY.as_secs_f32())
                .min(PUBLIC_UNSOLICITED_UDP_BURST);
            entry.1 = now;
            if tokens < 1.0 {
                entry.0 = tokens;
                return false;
            }
            entry.0 = tokens - 1.0;
            return true;
        }
        if st.pub_udp_budget.len() >= MAX_PUBLIC_BUDGET_PEERS {
            // Evict the oldest idle entry to keep memory bounded.
            if let Some((&oldest, _)) = st.pub_udp_budget.iter().min_by_key(|(_, (_, at))| *at) {
                st.pub_udp_budget.remove(&oldest);
            }
        }
        st.pub_udp_budget
            .insert(peer, (PUBLIC_UNSOLICITED_UDP_BURST - 1.0, now));
        true
    }
}

/// Checks per-peer and global public UDP alias caps in a single pass over active route keys.
fn can_add_udp_alias(
    keys: impl Iterator<Item = (PeerId, u16, u16)>,
    peer: PeerId,
    is_public: bool,
    max_per_peer: usize,
    max_public_total: usize,
    mut peer_is_public: impl FnMut(PeerId) -> bool,
) -> bool {
    let mut peer_count = 0usize;
    let mut public_count = 0usize;
    for (p, _, _) in keys {
        if p == peer {
            peer_count += 1;
            if peer_count >= max_per_peer {
                return false;
            }
            if is_public {
                public_count += 1;
                if public_count >= max_public_total {
                    return false;
                }
            }
        } else if is_public && peer_is_public(p) {
            public_count += 1;
            if public_count >= max_public_total {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
#[path = "udp_tests.rs"]
mod udp_alias_cap_tests;
