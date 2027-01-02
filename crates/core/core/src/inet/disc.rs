//! Finding peers: the DHT (announce and look up this hour's topic), STUN, static
//! addresses, the candidates to punch and how they back off, and the block list, friends
//! and pins read again as their files change.

use super::*;

/// Between DHT lookups in the first two minutes while no one is connected
/// (`Config::early_lookup_every`); 30 s after that, 120 s once someone is.
pub(super) const EARLY_LOOKUP_EVERY: Duration = Duration::from_secs(15);
/// How long we punch an address that doesn't answer.
pub(super) const PUNCH_FOR: Duration = Duration::from_secs(40);
/// A DHT find that has never answered is punched for less: the DHT keeps handing out
/// addresses of copies that are long gone (earlier runs, other ports), and those
/// shouldn't hold a punching slot for long.
pub(super) const PUNCH_DHT_FOR: Duration = Duration::from_secs(20);
/// ... and less again once it has failed.
pub(super) const PUNCH_RETRY_FOR: Duration = Duration::from_secs(10);
/// At most this share (in quarters) of the session table punches addresses that haven't
/// answered, so stale finds can't fill it and crowd out a real peer's handshake: 12 of
/// 16 public sessions, 24 of 32 in a room. Addresses that answered this run don't
/// count, and a handshake arriving at a full table replaces the oldest such punch.
pub(super) const PUNCHING_QUARTERS: usize = 3;
/// A DHT find that never answered goes after this many failed tries, and is ignored
/// for GIVE_UP_FOR if a lookup returns it again (a real peer at that address that
/// punches us still gets in: an inbound handshake doesn't need a candidate).
pub(super) const CAND_MAX_FAILS: u32 = 3;
/// An address that answered earlier in the run (a peer that since left) goes after this
/// many failed tries in a row, backing off in between.
pub(super) const ANSWERED_MAX_FAILS: u32 = 8;
pub(super) const GIVE_UP_FOR: Duration = Duration::from_secs(1800);
/// A DHT find that never answered and no lookup has returned for this long goes.
pub(super) const CAND_STALE: Duration = Duration::from_secs(600);
/// At most this many candidate addresses are kept.
pub(super) const MAX_CANDS: usize = 256;
pub(super) const SLOT_SECS: u64 = 3600;
/// Wait this long for direct UDP hole punching before initiating a relayed tunnel.
pub(super) const RELAY_GRACE: Duration = Duration::from_secs(4);

/// Candidate peer address with orthogonal provenance and liveness flags (`from_dht`,
/// `current`, `answered` are independent ranking attributes, not exclusive states).
pub(super) struct Cand {
    pub(super) from_dht: bool,
    pub(super) next_try: Instant,
    pub(super) fails: u32,
    /// When a DHT lookup last returned it (or it was added).
    pub(super) seen: Instant,
    /// A lookup of this hour's topic returned it (the last hour's holds older
    /// announcements).
    pub(super) current: bool,
    /// A handshake with it has finished this run: a live address, punched first and
    /// kept.
    pub(super) answered: bool,
}

impl Cand {
    pub(super) fn new(from_dht: bool, now: Instant) -> Cand {
        Cand {
            from_dht,
            next_try: now,
            fails: 0,
            seen: now,
            current: false,
            answered: false,
        }
    }

    /// How long a punch to it lasts.
    pub(super) fn punch_for(&self) -> Duration {
        if self.answered || !self.from_dht {
            PUNCH_FOR
        } else if self.fails == 0 {
            PUNCH_DHT_FOR
        } else {
            PUNCH_RETRY_FOR
        }
    }

    /// Punch order: addresses that answered, then PEERPARTY_INET_PEERS, then this
    /// hour's finds, fewest failures and most recently returned first.
    pub(super) fn rank(&self) -> (bool, bool, bool, u32, std::cmp::Reverse<Instant>) {
        (
            !self.answered,
            self.from_dht,
            !self.current,
            self.fails,
            std::cmp::Reverse(self.seen),
        )
    }
}

/// Opt-in UDP relay registration and peer-list polling lifecycle.
pub(super) enum RelayState {
    Unconfigured,
    Registering {
        addr: SocketAddr,
        nonce: Option<[u8; 8]>,
        next_reg: Instant,
    },
    Registered {
        addr: SocketAddr,
        nonce: Option<[u8; 8]>,
        next_reg: Instant,
        next_list: Instant,
    },
}

impl RelayState {
    pub(super) fn addr(&self) -> Option<SocketAddr> {
        match self {
            Self::Unconfigured => None,
            Self::Registering { addr, .. } | Self::Registered { addr, .. } => Some(*addr),
        }
    }

    pub(super) fn is_registered(&self) -> bool {
        matches!(self, Self::Registered { .. })
    }

    pub(super) fn matches_nonce(&self, want: [u8; 8]) -> bool {
        matches!(
            self,
            Self::Registering { nonce: Some(n), .. } | Self::Registered { nonce: Some(n), .. } if *n == want
        )
    }

    pub(super) fn set_addr(&mut self, addr: Option<SocketAddr>, now: Instant) -> bool {
        if self.addr() == addr {
            return false;
        }
        *self = match addr {
            Some(a) => Self::Registering {
                addr: a,
                nonce: None,
                next_reg: now,
            },
            None => Self::Unconfigured,
        };
        true
    }

    /// Marks the relay as registered if `want` matches our in-flight challenge nonce.
    /// Returns `(accepted, first_registration)`.
    pub(super) fn on_registered(&mut self, want: [u8; 8], now: Instant) -> (bool, bool) {
        let (addr, first) = match *self {
            Self::Registering {
                addr,
                nonce: Some(n),
                ..
            } if n == want => (addr, true),
            Self::Registered {
                addr,
                nonce: Some(n),
                ..
            } if n == want => (addr, false),
            _ => return (false, false),
        };
        *self = Self::Registered {
            addr,
            nonce: None,
            next_reg: now + Duration::from_secs(50),
            next_list: now + Duration::from_secs(10),
        };
        (true, first)
    }

    pub(super) fn poll_reg(&mut self, now: Instant) -> Option<(SocketAddr, [u8; 8])> {
        match self {
            Self::Registering {
                addr,
                nonce,
                next_reg,
            }
            | Self::Registered {
                addr,
                nonce,
                next_reg,
                ..
            } if *next_reg <= now => {
                let n = crypto::random_array::<8>();
                *nonce = Some(n);
                *next_reg = now + Duration::from_secs(5);
                Some((*addr, n))
            }
            _ => None,
        }
    }

    pub(super) fn poll_list(&mut self, now: Instant) -> Option<SocketAddr> {
        if let Self::Registered {
            addr, next_list, ..
        } = self
            && *next_list <= now
        {
            *next_list = now + Duration::from_secs(10);
            Some(*addr)
        } else {
            None
        }
    }
}

pub(super) struct Disc {
    pub(super) dht: Option<Dht>,
    pub(super) next_lookup: Instant,
    pub(super) started: Instant,
    pub(super) stun_servers: Vec<SocketAddr>,
    pub(super) stun_tx: HashMap<[u8; 12], SocketAddr>,
    pub(super) stun_mapped: HashMap<SocketAddr, SocketAddr>,
    pub(super) next_stun: Instant,
    pub(super) cands: HashMap<SocketAddr, Cand>,
    pub(super) statics: Vec<SocketAddr>,
    pub(super) selves: HashSet<SocketAddr>,
    pub(super) banned: HashMap<SocketAddr, Instant>,
    pub(super) next_banned_expire: Option<Instant>,
    /// DHT finds given up on (CAND_MAX_FAILS), until then.
    pub(super) given_up: HashMap<SocketAddr, Instant>,
    pub(super) next_given_up_expire: Option<Instant>,
    pub(super) next_cand_expire: Option<Instant>,
    pub(super) next_resolve: Instant,
    pub(super) next_save: Instant,
    pub(super) relay: RelayState,
    pub(super) relay_peers: HashMap<[u8; 16], Instant>,
}

const MAX_BANNED: usize = 4096;
pub(super) const MAX_GIVEN_UP: usize = 4096;
/// At most this many external addresses for ourselves are tracked.
pub(super) const MAX_SELVES: usize = 64;
const BAN_FOR: Duration = Duration::from_secs(600);

fn bump_min_expire(slot: &mut Option<Instant>, exp: Instant) {
    *slot = Some(slot.map_or(exp, |cur| cur.min(exp)));
}

fn prune_until_map(
    map: &mut HashMap<SocketAddr, Instant>,
    next: &mut Option<Instant>,
    now: Instant,
) {
    if map.is_empty() {
        *next = None;
        return;
    }
    if next.is_none_or(|t| now < t) {
        return;
    }
    let mut min_next: Option<Instant> = None;
    map.retain(|_, until| {
        if *until > now {
            bump_min_expire(&mut min_next, *until);
            true
        } else {
            false
        }
    });
    *next = min_next;
}

/// Records an observed external address for ourselves, bounded at `MAX_SELVES` so
/// untrusted DHT replies cannot grow the set without bound.
pub(super) fn record_self(selves: &mut HashSet<SocketAddr>, addr: SocketAddr) {
    if selves.len() < MAX_SELVES {
        selves.insert(addr);
    }
}

impl Disc {
    /// Replaces the tracked relay peer set with the latest snapshot from the relay,
    /// preserving first-seen timestamps for active peers and evicting departed ones so
    /// stale tokens cannot permanently fill `MAX_PEERS_LIST` or trigger endless punches.
    pub(super) fn update_relay_peers(&mut self, me: [u8; 16], tokens: &[[u8; 16]], now: Instant) {
        if tokens.len() > 8 {
            let live: HashSet<&[u8; 16]> = tokens.iter().collect();
            self.relay_peers.retain(|t, _| live.contains(t));
        } else {
            self.relay_peers.retain(|t, _| tokens.contains(t));
        }
        for &t in tokens {
            if t != me && self.relay_peers.len() < relay::MAX_PEERS_LIST {
                self.relay_peers.entry(t).or_insert(now);
            }
        }
    }

    pub(super) fn prune_banned(&mut self, now: Instant) {
        prune_until_map(&mut self.banned, &mut self.next_banned_expire, now);
    }

    pub(super) fn prune_given_up(&mut self, now: Instant) {
        prune_until_map(&mut self.given_up, &mut self.next_given_up_expire, now);
    }

    pub(super) fn record_given_up(&mut self, addr: SocketAddr, until: Instant, now: Instant) {
        if let Some(entry) = self.given_up.get_mut(&addr) {
            *entry = until;
            bump_min_expire(&mut self.next_given_up_expire, until);
            return;
        }
        let mut evicted = false;
        if self.given_up.len() >= MAX_GIVEN_UP {
            self.prune_given_up(now);
            if self.given_up.len() >= MAX_GIVEN_UP
                && let Some(oldest) = self
                    .given_up
                    .iter()
                    .min_by_key(|(_, exp)| **exp)
                    .map(|(k, _)| *k)
            {
                self.given_up.remove(&oldest);
                evicted = true;
            }
        }
        self.given_up.insert(addr, until);
        if evicted {
            self.next_given_up_expire = self.given_up.values().copied().min();
        } else {
            bump_min_expire(&mut self.next_given_up_expire, until);
        }
    }

    pub(super) fn note_cand_expiry(&mut self, seen: Instant) {
        bump_min_expire(&mut self.next_cand_expire, seen + CAND_STALE);
    }

    pub(super) fn prune_cands(&mut self, now: Instant) {
        if self.cands.is_empty() {
            self.next_cand_expire = None;
            return;
        }
        if self.next_cand_expire.is_none_or(|t| now < t) {
            return;
        }
        let mut min_next: Option<Instant> = None;
        self.cands.retain(|_, c| {
            if !c.from_dht || c.answered {
                return true;
            }
            if now.duration_since(c.seen) < CAND_STALE {
                bump_min_expire(&mut min_next, c.seen + CAND_STALE);
                true
            } else {
                false
            }
        });
        self.next_cand_expire = min_next;
    }

    /// Temporarily bans `addr` from outbound punches, bounded at `MAX_BANNED` entries
    /// (pruning expired entries first) so remote public-session rejections cannot grow
    /// the table without bound.
    pub(super) fn ban(&mut self, addr: SocketAddr, now: Instant) {
        let until = now + BAN_FOR;
        if let Some(entry) = self.banned.get_mut(&addr) {
            *entry = until;
            bump_min_expire(&mut self.next_banned_expire, until);
            return;
        }
        if self.banned.len() >= MAX_BANNED {
            self.prune_banned(now);
        }
        if self.banned.len() < MAX_BANNED {
            self.banned.insert(addr, until);
            bump_min_expire(&mut self.next_banned_expire, until);
        }
    }
}

pub(super) fn resolve(names: &[String]) -> Vec<SocketAddr> {
    resolve_with(names, |a| a.is_ipv4())
}

/// `PEERPARTY_INET_PEERS`: IPv4, and IPv6 ("[2001:db8::5]:4000") when we have an IPv6
/// socket and the address is one worth trying.
pub(super) fn resolve_peers(names: &[String], v6: bool, allow_private: bool) -> Vec<SocketAddr> {
    resolve_with(names, |a| {
        a.is_ipv4() || (v6 && usable_v6(*a, allow_private))
    })
}

pub(super) fn resolve_with(
    names: &[String],
    keep: impl Fn(&SocketAddr) -> bool,
) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for n in names {
        if let Ok(addrs) = n.to_socket_addrs() {
            out.extend(addrs.filter(&keep));
        }
    }
    out.dedup();
    out
}

pub(super) fn load_nodes(path: &Option<PathBuf>) -> Vec<([u8; 20], SocketAddr)> {
    let Some(p) = path else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(p) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let (id, addr) = l.trim().split_once(' ')?;
            Some((crate::unhex::<20>(id)?, addr.parse().ok()?))
        })
        .take(200)
        .collect()
}

fn format_nodes(nodes: &[([u8; 20], SocketAddr)]) -> String {
    use std::fmt::Write as _;
    let take_n = nodes.len().min(200);
    let mut out = String::with_capacity(take_n * 64);
    for (id, addr) in nodes.iter().rev().take(take_n) {
        let _ = writeln!(out, "{} {addr}", crate::hex(id));
    }
    out
}

pub(super) fn save_nodes(path: &Option<PathBuf>, nodes: &[([u8; 20], SocketAddr)]) {
    let Some(p) = path else { return };
    if nodes.is_empty() {
        return;
    }
    let text = format_nodes(nodes);
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = super::write_file_atomic(p, text.as_bytes());
}

pub(super) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Starts a session to `addr` unless there is one: it punches until answered, for
/// `punch_for` at most.
pub(super) fn punch(sh: &Arc<Shared>, addr: SocketAddr, punch_for: Duration) -> bool {
    let now = Instant::now();
    if sh.is_blocked_addr(addr, now) || sh.is_rejected_addr(addr, now) {
        return false;
    }
    let mut tx = TxBatch::default();
    let addr_key = public::limit_key(addr.ip());
    let inserted = {
        let mut ss = sh.sessions.write();
        if ss.contains_key(&addr)
            || ss.len() >= sh.max_sessions
            || (sh.mode() == Mode::Public
                && ss
                    .keys()
                    .filter(|k| public::limit_key(k.ip()) == addr_key)
                    .count()
                    >= PUBLIC_PER_IP)
        {
            false
        } else {
            let mut s = Session::new(addr, sh.epoch(), now, false, sh.mode());
            s.punch_for = punch_for;
            s.send_init(&mut sh.cx_batched(&mut tx), now);
            ss.insert(addr, SessionSlot::new(s));
            true
        }
    };
    if inserted {
        tx.flush(&sh.sock, sh.sock6.as_ref());
    }
    inserted
}

pub(super) fn disc_loop(sh: &Arc<Shared>) {
    while !sh.stop.load(Ordering::Relaxed) {
        disc_tick(sh, Instant::now());
        if sh.naps.nap(Duration::from_millis(100)) {
            return;
        }
    }
}

/// Ends the sessions of players on the block list, and ignores their addresses a while.
pub(super) fn kick_blocked(sh: &Arc<Shared>) {
    let Some(p) = &sh.pubs else { return };
    let now = Instant::now();
    let mut acts = ActBuf::default();
    let mut tx = TxBatch::default();
    let entries: Vec<(SocketAddr, Arc<SessionSlot>)> = sh
        .sessions
        .read()
        .iter()
        .map(|(a, s)| (*a, s.clone()))
        .collect();
    let mut to_kick = Vec::new();
    for (a, slot) in entries {
        let blocked = {
            let s = slot.inner.lock();
            !s.removed && s.fp.as_deref().is_some_and(|f| p.blocked.is_blocked(f))
        };
        if blocked {
            to_kick.push((a, slot));
        }
    }
    if !to_kick.is_empty() {
        let mut removed = Vec::new();
        {
            let mut ss = sh.sessions.write();
            for (a, slot) in to_kick {
                if ss.get(&a).is_some_and(|cur| Arc::ptr_eq(cur, &slot)) {
                    ss.remove(&a);
                    removed.push((a, slot));
                }
            }
        }
        let mut cx = sh.cx_batched(&mut tx);
        for (a, slot) in &removed {
            let (already_removed, bridge, fp) = {
                let mut s = slot.inner.lock();
                let already = std::mem::replace(&mut s.removed, true);
                if already {
                    (true, None, None)
                } else {
                    s.send_close(&mut cx, now, true);
                    (false, s.bridge.take_bridge(), s.fp.clone())
                }
            };
            slot.notify_all();
            if !already_removed {
                sh.block_addr(*a, fp.as_deref(), now);
                acts.push(Act::Log(format!(
                    "{} ({}) is on the block list: dropped",
                    redact::RedactedAddr::new(*a),
                    fp.as_deref().unwrap_or("?")
                )));
                acts.push(Act::Gone(bridge, true));
                acts.push(Act::Ban(*a));
            }
        }
        if !removed.is_empty() {
            sh.clear_dup_rejections();
            let mut alts = sh.alt_sessions.write();
            alts.retain(|_, list| {
                list.retain(|(_, cur)| !removed.iter().any(|(_, s)| Arc::ptr_eq(cur, s)));
                !list.is_empty()
            });
        }
    }
    tx.flush(&sh.sock, sh.sock6.as_ref());
    run(sh, &mut acts);
}

pub(super) fn disc_tick(sh: &Arc<Shared>, now: Instant) {
    if let Some(p) = &sh.pubs {
        if p.blocked.refresh() {
            kick_blocked(sh);
        }
        // Friends added or removed in the file count from the next session on.
        p.friends.refresh();
        p.pins.refresh();
    }
    resolve_if_due(sh, now);
    let ended = sh.take_ended();
    let mut d = sh.disc.lock();
    let d = &mut *d;
    process_ended_sessions(sh, d, ended, now);
    poll_stun(sh, d, now);
    poll_dht(sh, d, now);
    for &a in &d.statics {
        d.cands.entry(a).or_insert_with(|| Cand::new(false, now));
    }
    d.prune_banned(now);
    d.prune_given_up(now);
    if d.next_save <= now {
        d.next_save = now + Duration::from_secs(300);
        if let Some(x) = &d.dht {
            save_nodes(&sh.cfg.node_cache, &x.good_nodes());
        }
    }
    punch_due_candidates(sh, d, now);
    // DHT finds that never answered and no lookup returns any more go.
    d.prune_cands(now);
    poll_relay(sh, d, now);
}

/// Resolves bootstrap, STUN, static peer, and relay hostnames outside the lock when due.
fn resolve_if_due(sh: &Arc<Shared>, now: Instant) {
    if sh.disc.lock().next_resolve > now {
        return;
    }
    let seeds = if sh.cfg.dht {
        resolve(&sh.cfg.bootstrap)
    } else {
        Vec::new()
    };
    let stuns = resolve(&sh.cfg.stun);
    let statics = resolve_peers(&sh.cfg.peers, sh.sock6.is_some(), sh.cfg.allow_private);
    let relay_addr = sh
        .cfg
        .relay
        .as_ref()
        .and_then(|r| resolve(std::slice::from_ref(r)).into_iter().next());
    let mut d = sh.disc.lock();
    let ok = (seeds.is_empty() == sh.cfg.bootstrap.is_empty() || !sh.cfg.dht)
        && stuns.is_empty() == sh.cfg.stun.is_empty()
        && (sh.cfg.relay.is_none() || relay_addr.is_some())
        && statics.len() >= sh.cfg.peers.len().min(1);
    d.next_resolve = now
        + if ok {
            Duration::from_secs(600)
        } else {
            Duration::from_secs(30)
        };
    if d.relay.set_addr(relay_addr, now) {
        d.relay_peers.clear();
        sh.set_relay_addr(relay_addr);
    }
    if !ok {
        sh.log(&format!(
            "couldn't look up some names (offline?): {} bootstrap, {} stun; trying again in 30 s",
            seeds.len(),
            stuns.len()
        ));
    }
    if let Some(x) = &mut d.dht
        && !seeds.is_empty()
    {
        x.set_seeds(seeds);
    }
    if !stuns.is_empty() {
        d.stun_servers = stuns;
    }
    for a in &statics {
        if !d.statics.contains(a) {
            d.statics.push(*a);
        }
    }
}

fn process_ended_sessions(
    sh: &Arc<Shared>,
    d: &mut Disc,
    ended: Vec<(SocketAddr, bool)>,
    now: Instant,
) {
    for (addr, up) in ended {
        let statik = d.statics.contains(&addr);
        let mut give_up = false;
        if let Some(c) = d.cands.get_mut(&addr) {
            if up {
                c.answered = true;
                c.fails = 0;
                c.next_try = now + Duration::from_secs(2);
            } else {
                c.fails += 1;
                // Addresses that answered this run and PEERPARTY_INET_PEERS are retried
                // soon; DHT finds that never answered back off, then go.
                let wait = if statik || (c.answered && c.fails <= 2) {
                    5
                } else {
                    (15u64 << c.fails.min(4)).min(300)
                };
                c.next_try = now + Duration::from_secs(wait);
                give_up = !statik
                    && if c.answered {
                        c.fails >= ANSWERED_MAX_FAILS
                    } else {
                        c.from_dht && c.fails >= CAND_MAX_FAILS
                    };
            }
        }
        if give_up {
            d.cands.remove(&addr);
            d.record_given_up(addr, now + GIVE_UP_FOR, now);
            sh.log(&format!(
                "giving up on {}: no answer after several tries",
                redact::RedactedAddr::new(addr)
            ));
        }
    }
}

/// Sends STUN binding requests now and every five minutes.
fn poll_stun(sh: &Arc<Shared>, d: &mut Disc, now: Instant) {
    if d.next_stun > now || d.stun_servers.is_empty() {
        return;
    }
    d.next_stun = now + Duration::from_secs(300);
    d.stun_tx.clear();
    for s in d.stun_servers.clone() {
        let txid = crypto::random_array::<12>();
        d.stun_tx.insert(txid, s);
        let _ = sh.sock.send_to(&stun::request(&txid), s);
    }
}

/// Announces and looks up this hour's DHT topic (and the last hour's, early on).
fn poll_dht(sh: &Arc<Shared>, d: &mut Disc, now: Instant) {
    let Some(x) = &mut d.dht else { return };
    let slot = unix_now() / SLOT_SECS;
    for done in x.tick(now) {
        let mut extra = String::new();
        if done.timed_out {
            extra.push_str(", timed out");
        }
        if done.evicted > 0 {
            extra.push_str(&format!(", evicted {} dead cached node(s)", done.evicted));
        }
        if done.seeded {
            extra.push_str(", queried bootstrap seeds");
        }
        sh.log(&format!(
            "dht lookup {}: {} node(s) answered, {} address(es) found, announced to {} (slot {slot}, topic {:02x}{:02x}{:02x}{:02x}, cache {} node(s){extra})",
            done.id,
            done.replied,
            done.values,
            done.announced,
            done.target[0],
            done.target[1],
            done.target[2],
            done.target[3],
            x.good_node_count()
        ));
    }
    if d.next_lookup <= now && !x.busy() {
        let connected = {
            let slots: Vec<Arc<SessionSlot>> = sh.sessions.read().values().cloned().collect();
            slots
                .iter()
                .any(|slot| slot.inner.lock().handshake.is_confirmed())
        };
        let unix = unix_now();
        let slot = unix / SLOT_SECS;
        let game = &sh.me.game;
        x.lookup(sh.cfg.room.topic(game, slot), Some(sh.local_port), now);
        if unix % SLOT_SECS < 900 && slot > 0 {
            x.lookup(sh.cfg.room.topic(game, slot - 1), None, now);
        }
        let early = now.duration_since(d.started) < Duration::from_secs(120);
        d.next_lookup = now
            + if connected {
                Duration::from_secs(120)
            } else if early {
                sh.cfg.early_lookup_every
            } else {
                Duration::from_secs(30)
            };
    }
    for (to, q) in x.drain_out() {
        let _ = sh.sock.send_to(&q, to);
    }
    // A find at our own public IP is another copy behind our router. Routers that
    // don't loop their own address back ("hairpinning") drop that path, so also try
    // the same port at our own LAN address: that reaches another copy on this PC
    // when the router kept the port. (Another PC on this LAN is found by LAN
    // discovery anyway.)
    if let Some(e) = x.external {
        record_self(&mut d.selves, e);
    }
    let mut lan_ip = None;
    let this_hour = sh.cfg.room.topic(&sh.me.game, unix_now() / SLOT_SECS);
    for (topic, addr) in x.drain_found() {
        let ours = d.selves.iter().any(|s| s.ip() == addr.ip()) && !d.selves.contains(&addr);
        let mut add: [Option<SocketAddr>; 2] = [Some(addr), None];
        if ours && let Some(ip) = *lan_ip.get_or_insert_with(lan_ipv4) {
            let alt = SocketAddr::new(ip.into(), addr.port());
            if alt.port() != sh.local_port {
                add = [Some(addr), Some(alt)];
            }
        }
        for a in add.into_iter().flatten() {
            if d.selves.contains(&a) {
                continue;
            }
            if d.given_up.get(&a).is_some_and(|t| *t > now) {
                continue;
            }
            if d.cands.len() >= MAX_CANDS && !d.cands.contains_key(&a) {
                continue;
            }
            let mut inserted = false;
            let c = d.cands.entry(a).or_insert_with(|| {
                inserted = true;
                Cand::new(true, now)
            });
            c.seen = now;
            c.current |= topic == this_hour;
            if inserted {
                d.note_cand_expiry(now);
            }
        }
    }
}

/// Punches due candidates, best first, capping unanswered punches so stale finds cannot
/// starve a real peer's address.
fn punch_due_candidates(sh: &Arc<Shared>, d: &mut Disc, now: Instant) {
    let mut v: Vec<(&SocketAddr, &Cand)> = d
        .cands
        .iter()
        .filter(|(a, c)| c.next_try <= now && !d.selves.contains(a) && !d.banned.contains_key(a))
        .collect();
    if v.is_empty() {
        return;
    }
    let local = sh.sock.local_addr().ok();
    v.retain(|(a, _)| Some(**a) != local);
    if v.is_empty() {
        return;
    }
    v.sort_by_key(|(_, c)| c.rank());
    let mut due: Vec<(SocketAddr, bool)> = v.into_iter().map(|(a, c)| (*a, c.answered)).collect();
    if due.iter().any(|(_, answered)| !answered) {
        let mut room = {
            let slots: Vec<Arc<SessionSlot>> = sh.sessions.read().values().cloned().collect();
            let cap = sh.max_sessions * PUNCHING_QUARTERS / 4;
            cap.saturating_sub(
                slots
                    .iter()
                    .filter(|slot| {
                        let s = slot.inner.lock();
                        !s.removed
                            && !s.inbound
                            && !s.handshake.is_confirmed()
                            && s.handshake.peer().is_none()
                    })
                    .count(),
            )
        };
        due.retain(|(_, answered)| {
            if *answered {
                return true;
            }
            let ok = room > 0;
            room = room.saturating_sub(1);
            ok
        });
    }
    for (a, _) in due {
        let Some(c) = d.cands.get_mut(&a) else {
            continue;
        };
        let punch_for = c.punch_for();
        c.next_try = now + punch_for + Duration::from_secs(1);
        if punch(sh, a, punch_for) {
            sh.log(&format!(
                "punching to {} ({})",
                redact::RedactedAddr::new(a),
                if c.answered {
                    "it reached us before"
                } else if c.from_dht {
                    "found on the DHT"
                } else {
                    crate::env::INET_PEERS
                }
            ));
        }
    }
}

/// Registers with the opt-in zero-knowledge UDP relay, polls room peers, and opens
/// relayed sessions for peers not yet reached directly after `RELAY_GRACE`.
fn poll_relay(sh: &Arc<Shared>, d: &mut Disc, now: Instant) {
    if d.relay.addr().is_none() {
        return;
    }
    if let Some((r_addr, nonce)) = d.relay.poll_reg(now) {
        let _ = sh
            .sock
            .send_to(&relay::encode_challenge_req(&nonce), r_addr);
    }
    if let Some(r_addr) = d.relay.poll_list(now) {
        let _ = sh.sock.send_to(
            &relay::encode_list(&sh.relay_room_tag, &sh.relay_token),
            r_addr,
        );
    }
    if d.relay_peers.is_empty() {
        return;
    }
    let (pending, slots) = {
        let ss = sh.sessions.read();
        if ss.len() >= sh.max_sessions {
            return;
        }
        let pending: Vec<(SocketAddr, [u8; 16])> = d
            .relay_peers
            .iter()
            .filter(|(_, first)| now.duration_since(**first) >= RELAY_GRACE)
            .filter_map(|(&t, _)| {
                let synth = relay::synthetic_addr(&t);
                (!ss.contains_key(&synth)).then_some((synth, t))
            })
            .collect();
        if pending.is_empty() {
            return;
        }
        (pending, ss.values().cloned().collect::<Vec<_>>())
    };
    let mut direct_tokens = HashSet::new();
    for slot in &slots {
        let s = slot.inner.lock();
        if !s.removed
            && s.handshake.is_confirmed()
            && let Some(i) = &s.info
        {
            direct_tokens.insert(relay::peer_token(&sh.init_key, &i.id));
        }
    }
    let mut tx = TxBatch::default();
    let mut opened = Vec::new();
    {
        let mut ss = sh.sessions.write();
        let mut cx = sh.cx_batched(&mut tx);
        for (synth, token) in pending {
            if direct_tokens.contains(&token) {
                continue;
            }
            if ss.contains_key(&synth) || ss.len() >= sh.max_sessions {
                continue;
            }
            let mut s = Session::new(synth, sh.epoch(), now, false, sh.mode());
            s.punch_for = PUNCH_FOR;
            s.set_relay_token(Some(token));
            s.send_init(&mut cx, now);
            ss.insert(synth, SessionSlot::new(s));
            opened.push(synth);
        }
    }
    tx.flush(&sh.sock, sh.sock6.as_ref());
    for synth in opened {
        sh.log(&format!(
            "relay: initiating encrypted tunnel to {}",
            redact::RedactedAddr::new(synth)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::format_nodes;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    fn legacy_format_nodes(nodes: &[([u8; 20], SocketAddr)]) -> String {
        nodes
            .iter()
            .rev()
            .take(200)
            .map(|(id, a)| format!("{} {a}\n", crate::hex(id)))
            .collect()
    }

    #[test]
    fn format_nodes_empty() {
        assert_eq!(format_nodes(&[]), "");
    }

    #[test]
    fn format_nodes_ipv4_ipv6_and_all_byte_values() {
        let mut nodes = Vec::new();
        for chunk in 0u8..13 {
            let mut id = [0u8; 20];
            for (i, slot) in id.iter_mut().enumerate() {
                *slot = (chunk as usize * 20 + i) as u8;
            }
            let addr = if chunk % 2 == 0 {
                SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(203, 0, 113, chunk + 1)),
                    4000 + u16::from(chunk),
                )
            } else {
                SocketAddr::new(
                    IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, chunk.into())),
                    5000 + u16::from(chunk),
                )
            };
            nodes.push((id, addr));
        }
        assert_eq!(format_nodes(&nodes), legacy_format_nodes(&nodes));
    }

    #[test]
    fn format_nodes_truncates_at_200_in_reverse_order() {
        let mut nodes = Vec::with_capacity(205);
        for i in 0u16..205 {
            let mut id = [0u8; 20];
            id[0] = (i >> 8) as u8;
            id[19] = (i & 0xff) as u8;
            let addr = SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(198, 51, 100, (i % 250) as u8)),
                6000 + i,
            );
            nodes.push((id, addr));
        }
        let got = format_nodes(&nodes);
        assert_eq!(got.lines().count(), 200);
        assert_eq!(got, legacy_format_nodes(&nodes));
    }
}
