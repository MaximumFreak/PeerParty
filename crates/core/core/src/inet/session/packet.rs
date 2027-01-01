//! Tunnel packet wire format, frame constants, post-lock action buffer (`ActBuf`),
//! outgoing packet batch queue (`TxBatch`), and socket context (`Ctx`).

use crate::inet::*;

/// The first byte of every tunnel packet. STUN's is below 0x40, the DHT's is 'd'.
pub(in crate::inet) const MAGIC: u8 = 0xC7;
/// The tunnel's own version, apart from the mesh's.
pub(in crate::inet) const PROTO: u8 = 1;
pub(in crate::inet) const T_INIT: u8 = 1;
pub(in crate::inet) const T_CONFIRM: u8 = 2;
pub(in crate::inet) const T_DATA: u8 = 3;
/// Public sessions' answer to a first INIT: a cookie, not a session (see COOKIE_FOR).
pub(in crate::inet) const T_COOKIE: u8 = 4;
pub(in crate::inet) const HEAD: usize = 3;
pub(in crate::inet) const INIT_LEN: usize = HEAD + 8 + 48 + 16;
/// An INIT carrying the cookie it was answered with, before its MAC.
pub(in crate::inet) const INIT_COOKIE_LEN: usize = INIT_LEN + 16;
/// [head][room id][the INIT's blob][cookie]: no bigger than the INIT it answers.
pub(in crate::inet) const COOKIE_LEN: usize = HEAD + 8 + 48 + 16;
pub(in crate::inet) const CONFIRM_AD: usize = HEAD + 8 + 48 + 48;
pub(in crate::inet) const F_SEG: u8 = 1;
pub(in crate::inet) const F_ACK: u8 = 2;
pub(in crate::inet) const F_DGRAM: u8 = 3;
pub(in crate::inet) const F_PING: u8 = 4;
pub(in crate::inet) const F_PONG: u8 = 5;
pub(in crate::inet) const F_CLOSE: u8 = 6;
/// After F_CLOSE: the sender is leaving for good (it quit, switched internet play off,
/// or blocked us), not just ending this session. Its mesh peer then leaves at once
/// instead of being waited for (`Host::tunnel_down`).
pub(in crate::inet) const CLOSE_LEAVING: u8 = 1;
/// What `frames` ends a session with for such a goodbye.
pub(in crate::inet) const LEAVING: &str = "\0leaving";
/// Our IPv6 addresses (`[n]`, then n × 16-byte address and port, little-endian), sent
/// inside the session in a packet of its own (older peers skip a frame they don't know
/// and the rest of its packet). The peer then tries them: direct IPv6 needs no NAT.
pub(in crate::inet) const F_ADDRS6: u8 = 7;
/// IPv6 dual stack: the session starts over IPv4 (the DHT and STUN are IPv4) and moves
/// to an IPv6 address the peer sent once a packet from there decrypts.
pub(in crate::inet) const MAX_ALT: usize = 4;
pub(in crate::inet) const PROBE_FOR: Duration = Duration::from_secs(20);
pub(in crate::inet) const PROBE_EVERY: Duration = Duration::from_secs(1);
/// Back to IPv4 when the IPv6 path has been quiet this long (the peer pings every
/// KEEPALIVE when idle).
pub(in crate::inet) const PATH_QUIET: Duration = Duration::from_secs(12);
pub(in crate::inet) const ADVERT_EVERY: Duration = Duration::from_secs(60);
/// Plaintext bytes in one data packet, for the stream (datagrams may be bigger).
pub(in crate::inet) const MAX_PLAIN: usize = 1200;
pub(in crate::inet) const INIT_EVERY: Duration = Duration::from_millis(250);
pub(in crate::inet) const INIT_FAST_FOR: Duration = Duration::from_secs(5);
pub(in crate::inet) const INIT_SLOW: Duration = Duration::from_secs(1);
/// How long an unanswered outbound punch tries the advertised port alone before
/// fanning out to predicted symmetric-NAT ports.
pub(in crate::inet) const PREDICT_AFTER: Duration = Duration::from_secs(3);
pub(in crate::inet) const KEEPALIVE: Duration = Duration::from_secs(5);
pub(in crate::inet) const DEAD_AFTER: Duration = Duration::from_secs(30);
/// Our mesh finished its side of a tunnelled connection (it moved to a better path):
/// the session stays until the peer has everything we sent, this long at most.
pub(in crate::inet) const FINISH_FOR: Duration = Duration::from_secs(10);
pub(in crate::inet) const MAX_EARLY: usize = 8 << 20;
pub(in crate::inet) const PUBLIC_MAX_EARLY: usize = 1 << 20;
pub(in crate::inet) const PUBLIC_HALF_OPEN: Duration = Duration::from_secs(10);
pub(in crate::inet) const PUBLIC_PER_KEY: usize = 4;
pub(in crate::inet) const PUBLIC_HALF_OPEN_PER_IP: usize = 8;
/// ... and in all, whatever addresses they come from (a UDP packet's source is whatever
/// its sender wrote there): half the session table. The other half stays free for
/// finished sessions and for our own punches to players the DHT found, so a flood of
/// first packets from made-up addresses can't keep us from meeting anyone. A player we
/// punch as well gets in through that punch.
pub(in crate::inet) const PUBLIC_HALF_OPEN_TOTAL: usize = PUBLIC_MAX_SESSIONS / 2;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::inet) struct PeerInfo {
    pub(in crate::inet) id: PeerId,
    pub(in crate::inet) game: String,
    pub(in crate::inet) name: String,
}

impl PeerInfo {
    pub(in crate::inet) fn encode(&self) -> Vec<u8> {
        let game = self.game.as_bytes();
        let game = game.get(..game.len().min(1024)).unwrap_or(game);
        let name = self.name.as_bytes();
        let name = name.get(..name.len().min(1024)).unwrap_or(name);
        let mut b = Vec::with_capacity(16 + 4 + game.len() + name.len());
        b.extend_from_slice(&self.id.0);
        for s in [game, name] {
            b.extend_from_slice(&(s.len() as u16).to_le_bytes());
            b.extend_from_slice(s);
        }
        b
    }

    pub(in crate::inet) fn decode(b: &[u8]) -> Option<PeerInfo> {
        let (id_bytes, rest) = b.split_first_chunk::<16>()?;
        let id = PeerId(*id_bytes);
        fn read_str(input: &[u8]) -> Option<(String, &[u8])> {
            let (len_bytes, after_len) = input.split_first_chunk::<2>()?;
            let len = u16::from_le_bytes(*len_bytes) as usize;
            let (s_bytes, after_s) = after_len.split_at_checked(len)?;
            Some((String::from_utf8_lossy(s_bytes).into_owned(), after_s))
        }
        let (game, rest) = read_str(rest)?;
        let (name, _rest) = read_str(rest)?;
        Some(PeerInfo { id, game, name })
    }
}

/// What a session is part of: a room (the players given its code; each signs with its own
/// key, `Config::room_key`) or public sessions (anyone who runs the game with them on: a
/// verified key per player, a block list, tighter limits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::inet) enum Mode {
    Room,
    Public,
}

/// What a tick or a packet leaves to do once the sessions are unlocked.
pub(in crate::inet) enum Act {
    Bridge(SocketAddr, u64, PeerId),
    /// An authenticated mesh datagram from a bridged peer, backed by `ActBuf::dgram_bytes`
    /// and delivered after unlocking `sessions`.
    Dgram(SocketAddr, std::ops::Range<usize>),
    /// A session's bridge goes; whether its peer said it's leaving for good.
    Gone(Option<Bridge>, bool),
    Log(String),
    /// A session ended: whether it had ever connected.
    Ended(SocketAddr, bool),
    /// A handshake with this address finished: it's live (see Cand::answered).
    Heard(SocketAddr),
    Ban(SocketAddr),
    /// A public player's key to remember (`public::Pins::remember`, which writes a file).
    RememberPin(PeerId, [u8; public::KEY_LEN]),
}

/// Reusable post-lock action buffer shared across receive/tick iterations so steady-state
/// `F_DGRAM` dispatch does zero per-datagram heap allocations.
#[derive(Default)]
pub(in crate::inet) struct ActBuf {
    pub(in crate::inet) acts: Vec<Act>,
    pub(in crate::inet) dgram_bytes: Vec<u8>,
}

impl ActBuf {
    pub(in crate::inet) fn push(&mut self, act: Act) {
        self.acts.push(act);
    }

    pub(in crate::inet) fn push_dgram(&mut self, mesh: SocketAddr, data: &[u8]) {
        let start = self.dgram_bytes.len();
        self.dgram_bytes.extend_from_slice(data);
        self.acts
            .push(Act::Dgram(mesh, start..self.dgram_bytes.len()));
    }

    pub(in crate::inet) fn clear_bytes(&mut self) {
        self.dgram_bytes.clear();
        if self.dgram_bytes.capacity() > 256 * 1024 {
            self.dgram_bytes.shrink_to(64 * 1024);
        }
    }
}

/// Reusable TX batch queue for outgoing tunnel datagrams so burst paths (stream flushes,
/// multi-session ticks, RX batch responses, NAT port fan-out) accumulate encrypted packets
/// with zero steady-state heap allocations and flush in a single `send_batch` per socket.
#[derive(Default)]
pub(in crate::inet) struct TxBatch {
    pub(super) bytes: Vec<u8>,
    pub(super) v4: Vec<(std::ops::Range<usize>, SocketAddr)>,
    pub(super) v6: Vec<(std::ops::Range<usize>, SocketAddr)>,
}

impl TxBatch {
    pub(in crate::inet) fn push(&mut self, to: SocketAddr, data: &[u8]) {
        let start = self.bytes.len();
        self.bytes.extend_from_slice(data);
        let range = start..self.bytes.len();
        if to.is_ipv6() {
            self.v6.push((range, to));
        } else {
            self.v4.push((range, to));
        }
    }

    fn flush_queue(
        sock: &UdpSocket,
        bytes: &[u8],
        queue: &mut Vec<(std::ops::Range<usize>, SocketAddr)>,
    ) {
        if queue.is_empty() {
            return;
        }
        const CHUNK: usize = 64;
        let dummy = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        let mut batch: [(&[u8], SocketAddr); CHUNK] = [(&[], dummy); CHUNK];
        for chunk in queue.chunks(CHUNK) {
            let mut n = 0usize;
            for (dst_slot, (range, dst)) in batch.iter_mut().zip(chunk.iter()) {
                if let Some(slice) = bytes.get(range.clone()) {
                    *dst_slot = (slice, *dst);
                    n += 1;
                }
            }
            if let Some(slice) = batch.get(..n) {
                crate::sys::send_batch(sock, slice);
            }
        }
        queue.clear();
    }

    pub(in crate::inet) fn flush(&mut self, sock: &UdpSocket, sock6: Option<&UdpSocket>) {
        Self::flush_queue(sock, &self.bytes, &mut self.v4);
        if let Some(s6) = sock6 {
            Self::flush_queue(s6, &self.bytes, &mut self.v6);
        } else {
            self.v6.clear();
        }
        self.bytes.clear();
        if self.bytes.capacity() > 256 * 1024 {
            self.bytes.shrink_to(64 * 1024);
        }
        if self.v4.capacity() > 512 {
            self.v4.shrink_to(128);
        }
        if self.v6.capacity() > 512 {
            self.v6.shrink_to(128);
        }
    }
}

pub(in crate::inet) struct Ctx<'a> {
    pub(in crate::inet) sock: &'a UdpSocket,
    pub(in crate::inet) sock6: Option<&'a UdpSocket>,
    pub(in crate::inet) allow_private: bool,
    pub(in crate::inet) room_id: [u8; 8],
    /// Borrowed, not copied: key material lives in one place (Shared), wiped on drop.
    pub(in crate::inet) init_key: &'a [u8; 32],
    pub(in crate::inet) psk: &'a [u8; 32],
    pub(in crate::inet) me: &'a PeerInfo,
    #[cfg(any(test, feature = "test-util"))]
    pub(in crate::inet) loss: u8,
    /// Our key, which signs our CONFIRMs (the public one, or the room's).
    pub(in crate::inet) signer: Option<&'a public::IdentityKey>,
    /// Configured UDP relay: `(relay_addr, room_tag, my_token)`.
    pub(in crate::inet) relay: Option<(SocketAddr, [u8; 16], [u8; 16])>,
    /// Optional TX batch queue; when `Some`, outgoing packets accumulate here and are
    /// flushed after releasing `Shared::sessions`.
    pub(in crate::inet) tx: Option<&'a mut TxBatch>,
    /// Reusable relay framing buffer allocated once per `Ctx` when relay traffic is sent.
    pub(in crate::inet) relay_scratch: Vec<u8>,
}

impl Ctx<'_> {
    pub(in crate::inet) fn send(&mut self, to: SocketAddr, d: &[u8]) {
        #[cfg(any(test, feature = "test-util"))]
        if self.loss > 0 && crypto::random_array::<1>()[0] as u32 * 100 / 256 < self.loss as u32 {
            return;
        }
        if to.is_ipv6() && self.sock6.is_none() {
            return;
        }
        if let Some(tx) = &mut self.tx {
            tx.push(to, d);
            return;
        }
        let Some(sock) = (if to.is_ipv6() {
            self.sock6
        } else {
            Some(self.sock)
        }) else {
            return;
        };
        let _ = sock.send_to(d, to);
    }

    pub(in crate::inet) fn send_session(
        &mut self,
        to: SocketAddr,
        relay_token: Option<[u8; 16]>,
        d: &[u8],
    ) {
        if let (Some(dst), Some((r_addr, r_tag, src))) = (relay_token, self.relay) {
            let mut scratch = std::mem::take(&mut self.relay_scratch);
            if scratch.len() < relay::MAX_RELAY_PACKET {
                scratch.resize(relay::MAX_RELAY_PACKET, 0);
            }
            if let Some(out) = relay::encode_forward_into(&r_tag, &src, &dst, d, &mut scratch)
                .and_then(|n| scratch.get(..n))
            {
                self.send(r_addr, out);
            }
            self.relay_scratch = scratch;
            return;
        }
        self.send(to, d);
    }
}

/// An IPv6 address worth trying: global unicast (no Teredo or documentation range), or
/// loopback and unique-local in tests.
pub(in crate::inet) fn usable_v6(a: SocketAddr, allow_private: bool) -> bool {
    let SocketAddr::V6(v) = a else { return false };
    if v.port() == 0 {
        return false;
    }
    let ip = *v.ip();
    let s = ip.segments();
    let global = s[0] & 0xe000 == 0x2000 && !(s[0] == 0x2001 && (s[1] == 0 || s[1] == 0xdb8));
    global || (allow_private && (ip.is_loopback() || s[0] & 0xfe00 == 0xfc00))
}

pub(in crate::inet) fn addrs6_frame(own: &[SocketAddr]) -> Vec<u8> {
    let mut f = Vec::with_capacity(2 + own.len().min(MAX_ALT) * 18);
    f.push(F_ADDRS6);
    f.push(0);
    let mut count = 0u8;
    for a in own.iter().filter(|a| a.is_ipv6()).take(MAX_ALT) {
        if let SocketAddr::V6(v) = a {
            f.extend_from_slice(&v.ip().octets());
            f.extend_from_slice(&v.port().to_le_bytes());
            count += 1;
        }
    }
    if let Some(slot) = f.get_mut(1) {
        *slot = count;
    }
    f
}

pub(in crate::inet) fn ping_frame(s: &Session, now: Instant) -> [u8; 9] {
    let mut ping = [0u8; 9];
    ping[0] = F_PING;
    ping[1..9].copy_from_slice(&(now.duration_since(s.created).as_micros() as u64).to_le_bytes());
    ping
}

pub(in crate::inet) fn head(t: u8) -> [u8; HEAD] {
    [MAGIC, PROTO, t]
}

pub(super) struct InitPacket {
    pub(super) blob: [u8; 48],
    pub(super) cookie: Option<[u8; 16]>,
}

pub(super) fn parse_init(d: &[u8], room_id: &[u8; 8], init_key: &[u8; 32]) -> Option<InitPacket> {
    let n = d.len();
    if !(n == INIT_LEN || n == INIT_COOKIE_LEN) || d.get(HEAD..HEAD + 8)? != room_id {
        return None;
    }
    let (body, tag) = d.split_at_checked(n.checked_sub(16)?)?;
    if !crypto::mac16_ok(init_key, &[body], tag) {
        return None;
    }
    let blob: [u8; 48] = d.get(HEAD + 8..HEAD + 56)?.try_into().ok()?;
    let cookie = if n == INIT_COOKIE_LEN {
        Some(d.get(INIT_LEN - 16..INIT_LEN)?.try_into().ok()?)
    } else {
        None
    };
    Some(InitPacket { blob, cookie })
}

pub(super) struct CookiePacket {
    pub(super) target: [u8; 48],
    pub(super) cookie: [u8; 16],
}

pub(super) fn parse_cookie(d: &[u8], room_id: &[u8; 8]) -> Option<CookiePacket> {
    if d.len() != COOKIE_LEN || d.get(HEAD..HEAD + 8)? != room_id {
        return None;
    }
    let target: [u8; 48] = d.get(HEAD + 8..HEAD + 56)?.try_into().ok()?;
    let cookie: [u8; 16] = d.get(HEAD + 56..COOKIE_LEN)?.try_into().ok()?;
    Some(CookiePacket { target, cookie })
}

pub(super) struct ConfirmHeader {
    pub(super) sender: [u8; 48],
    pub(super) target: [u8; 48],
}

pub(super) fn parse_confirm_header(d: &[u8], room_id: &[u8; 8]) -> Option<ConfirmHeader> {
    if d.len() < CONFIRM_AD + 16 || d.get(HEAD..HEAD + 8)? != room_id {
        return None;
    }
    let sender: [u8; 48] = d.get(HEAD + 8..HEAD + 56)?.try_into().ok()?;
    let target: [u8; 48] = d.get(HEAD + 56..CONFIRM_AD)?.try_into().ok()?;
    Some(ConfirmHeader { sender, target })
}

pub(super) fn parse_data_counter(d: &[u8]) -> Option<u64> {
    if d.len() < HEAD + 8 + 16 {
        return None;
    }
    let c = u64::from_le_bytes(d.get(HEAD..HEAD + 8)?.try_into().ok()?);
    (c != crypto::CONFIRM_COUNTER).then_some(c)
}
