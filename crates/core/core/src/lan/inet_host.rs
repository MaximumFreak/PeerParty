use super::*;

/// The internet side: a room and / or public sessions. The player can switch it off and
/// on while the game runs (the overlay's Internet page): off stops both and drops the
/// players they brought, and LAN players stay connected; on starts them again from the
/// same settings.
pub(super) struct NetSide {
    /// What each starts from (keys filled in), kept for switching back on.
    pub(super) room_cfg: Option<inet::Config>,
    pub(super) public_cfg: Option<inet::Config>,
    pub(super) room: Mutex<Option<Arc<inet::Inet>>>,
    pub(super) public: Mutex<Option<Arc<inet::Inet>>>,
    pub(super) on: std::sync::atomic::AtomicBool,
    /// One switch at a time.
    pub(super) switching: Mutex<()>,
}

impl NetSide {
    pub(super) fn room(&self) -> Option<Arc<inet::Inet>> {
        self.room.lock().clone()
    }

    pub(super) fn public(&self) -> Option<Arc<inet::Inet>> {
        self.public.lock().clone()
    }
}

/// The engine as the internet layer sees it.
pub(super) struct InetHost {
    pub(super) inner: Arc<Inner>,
    pub(super) mesh: Arc<Mesh>,
    /// The public sessions instance (else the room one).
    pub(super) public: bool,
}

impl inet::Host for InetHost {
    fn me(&self) -> PeerId {
        self.inner.me
    }
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    fn game(&self) -> String {
        self.inner.game.clone()
    }
    fn knows(&self, id: PeerId) -> bool {
        match Sink::conn(&*self.inner, id) {
            None => false,
            // A room peer we only know through public sessions still gets its room
            // tunnel (which then takes over: see `connected`).
            // Nor is a peer we reach only through another player (`relay`): its tunnel
            // takes over as a better path.
            Some(c) if self.inner.relayed(&c) => false,
            Some(c) => self.public || !c.is_public(),
        }
    }

    fn attach_tunnel(&self, tunnel: inet::DirectTunnel, expect: Option<PeerId>) -> io::Result<()> {
        self.mesh.attach_direct(tunnel, expect)
    }
    fn tunnel_dgram(&self, mesh: SocketAddr, data: &[u8]) {
        self.mesh.deliver_dgram(mesh, data);
    }
    fn tunnel_dgrams(&self, dgrams: &[(SocketAddr, &[u8])]) {
        self.mesh.deliver_dgrams(dgrams);
    }
    fn tunnel_up(&self, mesh: SocketAddr, t: inet::Tunnel) {
        self.inner.register_tunnel(mesh, t, None);
    }
    fn tunnel_down(&self, mesh: SocketAddr, leaving: bool) {
        // Kept until the mesh connection on it is gone (`Sink::disconnected`).
        if let Some(e) = self.inner.tunnels.lock().get_mut(&mesh) {
            e.down.get_or_insert_with(Instant::now);
        }
        // Its peer left for good: when the mesh connection ends, so does the peer,
        // without waiting for it to come back (LINK_GRACE).
        if leaving {
            let mut s = self.inner.state.lock();
            let who = s
                .peers
                .iter_mut()
                .find(|(_, p)| p.conn.addr == mesh)
                .map(|(id, p)| {
                    p.bye = true;
                    *id
                });
            drop(s);
            match who {
                Some(id) => (self.inner.log)(&format!(
                    "lan peer {id} left through its tunnel: gone once that connection ends"
                )),
                None => (self.inner.log)(
                    "lan: a tunnel's peer left, but no peer is on that tunnel's connection now",
                ),
            }
        }
    }
    fn tunnel_closed(&self, mesh: SocketAddr) {
        // Gone already (`Sink::disconnected`) when the connection ended as it should.
        if let Some(e) = self.inner.tunnels.lock().get_mut(&mesh) {
            e.closed.get_or_insert_with(Instant::now);
        }
    }
    fn log(&self, line: &str) {
        (self.inner.log)(line);
    }
}

/// Whether a tunnel's connection crosses the internet: every room or public tunnel, and a
/// relay unless it runs between LAN players.
pub(super) fn crosses_internet(e: &TunnelEntry) -> bool {
    e.relayed != Some(Trust::Lan)
}

impl Inner {
    pub(super) fn tunnel(&self, conn: &Conn) -> Option<inet::Tunnel> {
        if !conn.addr.ip().is_loopback() {
            return None;
        }
        self.tunnels
            .lock()
            .get(&conn.addr)
            .map(|e| e.tunnel.clone())
    }

    /// Registers a tunnel entry at loopback `mesh`, pruning stale/oldest down entries
    /// once the table reaches 1024 entries.
    pub(super) fn register_tunnel(
        &self,
        mesh: SocketAddr,
        tunnel: inet::Tunnel,
        relayed: Option<Trust>,
    ) {
        let mut m = self.tunnels.lock();
        if m.len() >= 1024 {
            // Down long enough that whatever ran on them is long cut (RETIRE_GRACE).
            m.retain(|_, e| e.down.is_none_or(|d| d.elapsed() < Duration::from_secs(60)));
        }
        if m.len() >= 1024
            && let Some(oldest) = m
                .iter()
                .filter_map(|(a, e)| e.down.map(|d| (*a, d)))
                .min_by_key(|(_, d)| *d)
                .map(|(a, _)| a)
        {
            m.remove(&oldest);
        }
        m.insert(
            mesh,
            TunnelEntry {
                tunnel,
                down: None,
                closed: None,
                relayed,
            },
        );
    }

    /// The address games are told a peer on this connection is at (see `Lan::peer_ip`).
    pub(super) fn shown_ip(&self, conn: &Conn) -> IpAddr {
        if conn.addr.ip().is_loopback() && self.tunnels.lock().contains_key(&conn.addr) {
            return crate::redact::stand_in(&conn.peer.0).into();
        }
        conn.addr.ip()
    }

    /// Looked up once in `Sink::connected` from `self.tunnels`.
    pub(super) fn lookup_is_public(&self, conn: &Conn) -> bool {
        conn.addr.ip().is_loopback()
            && self
                .tunnels
                .lock()
                .get(&conn.addr)
                .is_some_and(|e| e.tunnel.public)
    }

    pub(super) fn trust(&self, conn: &Conn) -> Trust {
        if !conn.addr.ip().is_loopback() {
            return Trust::Lan;
        }
        match self
            .tunnels
            .lock()
            .get(&conn.addr)
            .map(|e| (e.tunnel.public, e.relayed))
        {
            Some((_, Some(t))) => t,
            Some((true, None)) => Trust::Public,
            Some((false, None)) => Trust::Room,
            None => Trust::Lan,
        }
    }

    /// Whether a connection crosses the internet (see `Lan::peer_is_internet`): through a
    /// tunnel, unless that is a relay between LAN players. Such a relay still has a
    /// loopback end and a stand-in (`shown_ip`), and no direct address
    /// (`Lan::peer_direct_ip`): the LAN address the game could open a socket to is one
    /// this PC can't reach.
    pub(super) fn internet(&self, conn: &Conn) -> bool {
        conn.addr.ip().is_loopback()
            && self
                .tunnels
                .lock()
                .get(&conn.addr)
                .is_some_and(crosses_internet)
    }

    /// Whether a connection runs through another player (`relay`).
    pub(super) fn relayed(&self, conn: &Conn) -> bool {
        conn.addr.ip().is_loopback()
            && self
                .tunnels
                .lock()
                .get(&conn.addr)
                .is_some_and(|e| e.relayed.is_some())
    }

    /// How good a connection's path is (`rank`).
    pub(super) fn rank_of(&self, conn: &Conn) -> u8 {
        if !conn.addr.ip().is_loopback() {
            return rank(Trust::Lan, false);
        }
        let (trust, relayed) = match self
            .tunnels
            .lock()
            .get(&conn.addr)
            .map(|e| (e.tunnel.public, e.relayed))
        {
            Some((_, Some(t))) => (t, true),
            Some((true, None)) => (Trust::Public, false),
            Some((false, None)) => (Trust::Room, false),
            None => (Trust::Lan, false),
        };
        rank(trust, relayed)
    }

    /// How a connection reaches us, for the log (no internet address).
    pub(super) fn how(&self, conn: &Conn) -> String {
        if !conn.addr.ip().is_loopback() {
            return crate::redact::RedactedLanAddr::new(conn.addr).to_string();
        }
        let trust = match self
            .tunnels
            .lock()
            .get(&conn.addr)
            .map(|e| (e.tunnel.public, e.relayed))
        {
            Some((_, Some(_))) => return "another player".into(),
            Some((true, None)) => Trust::Public,
            Some((false, None)) => Trust::Room,
            None => Trust::Lan,
        };
        match trust {
            Trust::Lan => crate::redact::RedactedLanAddr::new(conn.addr).to_string(),
            t => describe(t).into(),
        }
    }
}

impl Lan {
    /// Starts the room and public sessions (whichever are set up). `retry`: switching on
    /// again. A stopped instance waits for its threads (`Inet::stop`) and frees its port
    /// as it is dropped, so the fixed port is normally free at once; it is retried
    /// briefly (RETRY_PORT) in case something still held the old instance a moment
    /// longer (a status read), then any port is taken.
    pub(super) fn internet_up(&self, retry: bool) {
        let net = &self.net;
        net.on.store(true, std::sync::atomic::Ordering::Relaxed);
        let start = |cfg: &inet::Config, public: bool| -> Option<Arc<inet::Inet>> {
            let what = if public { "public sessions" } else { "inet" };
            let mut cfg = cfg.clone();
            let mut tries = if retry && cfg.port != 0 {
                RETRY_PORT.0
            } else {
                0
            };
            loop {
                let host = Arc::new(InetHost {
                    inner: self.inner.clone(),
                    mesh: self.mesh.clone(),
                    public,
                });
                match inet::Inet::start(cfg.clone(), host) {
                    Ok(i) => return Some(Arc::new(i)),
                    Err(e) if retry && cfg.port != 0 && e.kind() == io::ErrorKind::AddrInUse => {
                        if tries > 0 {
                            tries -= 1;
                            thread::sleep(RETRY_PORT.1);
                        } else {
                            (self.inner.log)(&format!(
                                "{what}: udp {} still in use; taking any port",
                                cfg.port
                            ));
                            cfg.port = 0;
                        }
                    }
                    Err(e) => {
                        (self.inner.log)(&format!("{what} couldn't start: {e}"));
                        return None;
                    }
                }
            }
        };
        if let Some(cfg) = &net.room_cfg {
            let i = start(cfg, false);
            *net.room.lock() = i;
        }
        if let Some(cfg) = &net.public_cfg {
            let i = start(cfg, true);
            *net.public.lock() = i;
        }
    }

    /// Whether a room code or public sessions is set up (so `set_internet` has anything
    /// to switch).
    pub fn internet_configured(&self) -> bool {
        self.net.room_cfg.is_some() || self.net.public_cfg.is_some()
    }

    /// Whether internet play is switched on (see `set_internet`).
    pub fn internet_on(&self) -> bool {
        self.net.on.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Switches internet play (the room and public sessions) on or off while running.
    /// Off: both stop, their port mappings go, and the players they brought leave; LAN
    /// players stay connected (a player reachable both ways moves to the LAN). On: both
    /// start again from the same settings and find their players again. Returns whether
    /// anything changed.
    pub fn set_internet(&self, on: bool) -> bool {
        let _one = self.net.switching.lock();
        if on == self.internet_on() {
            return false;
        }
        if on {
            self.internet_up(true);
            (self.inner.log)(&format!(
                "internet play switched on{}",
                if self.internet_configured() {
                    ""
                } else {
                    " (no room code or public sessions set up)"
                }
            ));
            return true;
        }
        self.net
            .on
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let room = self.net.room.lock().take();
        let public = self.net.public.lock().take();
        for i in [room, public].into_iter().flatten() {
            i.stop();
        }
        // Whatever still runs over a tunnel goes now (the bridges shut as the sessions
        // ended; this doesn't wait for the mesh to notice). LAN connections stay.
        let mut dropped = 0;
        {
            let mut s = self.inner.state.lock();
            let internet: Vec<PeerId> = s
                .peers
                .iter()
                .filter(|(_, p)| p.trust != Trust::Lan)
                .map(|(id, _)| *id)
                .collect();
            for id in internet {
                let Some(p) = s.peers.get_mut(&id) else {
                    continue;
                };
                p.bye = true;
                dropped += 1;
                if p.connected() {
                    p.conn.bye();
                } else {
                    // Its connection had dropped already: nothing will say it ended.
                    s.peers.remove(&id);
                    s.peer_lost(self.inner.me, id);
                }
            }
        }
        (self.inner.log)(&format!(
            "internet play switched off: local network only ({dropped} internet player(s) disconnected)"
        ));
        true
    }

    /// Turns voice and party chat with public players on or off (it starts as
    /// `PEERPARTY_PUBLIC_VOICE` says: on unless that's 0). Room and LAN players always
    /// have voice.
    pub fn set_public_voice(&self, on: bool) {
        self.inner
            .public_voice
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether voice and party chat with public players is on.
    pub fn public_voice(&self) -> bool {
        self.inner
            .public_voice
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Turns LAN discovery (beacons and the same-PC board) on or off while running.
    pub fn set_lan_discovery(&self, on: bool) {
        self.mesh.set_lan_discovery(on);
        (self.inner.log)(&format!("lan discovery {}", if on { "on" } else { "off" }));
    }

    /// How many times we tried the LAN path to a peer we reach through a tunnel.
    #[doc(hidden)]
    pub fn lan_upgrade_tries(&self) -> u64 {
        self.mesh
            .upgrades
            .tries
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The internet layer's state, when it's on.
    pub fn internet_status(&self) -> Option<inet::Status> {
        self.net.room().map(|i| i.status())
    }

    /// Public sessions' state, when they're on.
    pub fn public_status(&self) -> Option<inet::Status> {
        self.net.public().map(|i| i.status())
    }

    /// Mesh connections whose tunnel's bridge closed its end TUNNEL_END_WAIT ago and
    /// that are still open: our end never heard. Cut from our side, which ends them as
    /// the bridge's close should have (the peer leaves, or gets its grace).
    pub(super) fn cut_closed_tunnels(&self, s: &State, now: Instant) {
        let due: Vec<SocketAddr> = {
            let mut t = self.inner.tunnels.lock();
            t.iter_mut()
                .filter(|(_, e)| {
                    e.closed
                        .is_some_and(|c| now.duration_since(c) >= TUNNEL_END_WAIT)
                })
                .map(|(a, e)| {
                    e.closed = None;
                    *a
                })
                .collect()
        };
        for mesh in due {
            for (id, p) in &s.peers {
                for c in std::iter::once(&p.conn)
                    .chain(p.prior.iter().map(|x| &x.conn))
                    .filter(|c| c.addr == mesh)
                {
                    (self.inner.log)(&format!(
                        "lan peer {id} ({}): its tunnel closed {}s ago and the connection on it didn't end: cutting it",
                        p.name,
                        TUNNEL_END_WAIT.as_secs()
                    ));
                    c.close();
                }
            }
        }
    }
}
