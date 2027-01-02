use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::conn::Conn;
use super::sink::{ChanDataItem, Sink};
use super::types::{
    CAP_SEQ, DGRAM_MSG, DGRAM_PING, DGRAM_PONG, DGRAM_SEQ, PING_MAX_DATAGRAM, SEQ_HEADER,
    encode_ping_pong,
};
use crate::id::PeerId;
pub(super) use crate::inet::dgram_wire::parse_datagram;

/// Maximum datagrams processed per wake on the `peerparty-udp` thread (1 blocking
/// `recv_from` + up to `UDP_RECV_BATCH - 1` drained via `recv_batch_nonblocking`).
const UDP_RECV_BATCH: usize = 16;

/// Whether a datagram claiming to be a peer's comes from somewhere other than that
/// peer. Across a network that's another address than its TCP connection's. On this PC
/// every peer has the same address (a second copy of the game, and every internet
/// player, whose tunnel ends here), so there it's another port than the one the peer's
/// Hello named: or one internet player could speak as another, or as the copy beside us.
pub(super) fn elsewhere(from: SocketAddr, tcp: SocketAddr, said: Option<SocketAddr>) -> bool {
    from.ip() != tcp.ip() || (from.ip().is_loopback() && said != Some(from))
}

/// Whether a datagram from an address other than the peer's TCP connection's may count
/// (a PC with several addresses answers from whichever its routes pick): only when it
/// carries an epoch that went to, or came from, the peer over UDP. A pong must echo our
/// epoch (it saw our ping); a ping or sequenced datagram must carry the peer's epoch we
/// already know. Someone off the path knows neither; unsequenced datagrams (older
/// copies) carry no epoch and stay dropped.
pub(super) fn foreign_ok(kind: u8, body: &[u8], ours: u32, theirs: Option<u32>) -> bool {
    match kind {
        DGRAM_PONG => parse_caps(body).is_some_and(|(_, _, echo)| echo == Some(ours)),
        DGRAM_PING => {
            theirs.is_some() && parse_caps(body).is_some_and(|(_, e, _)| Some(e) == theirs)
        }
        DGRAM_SEQ => theirs.is_some() && parse_seq(body).is_some_and(|(e, _, _)| Some(e) == theirs),
        _ => false,
    }
}

/// A sequenced datagram's body, built the plain way (`unreliable_datagram` builds the
/// whole datagram in one buffer); tests check one against the other.
#[cfg(test)]
pub(super) fn seq_body(epoch: u32, seq: u32, msg: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(SEQ_HEADER + msg.len());
    b.extend_from_slice(&epoch.to_le_bytes());
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(msg);
    b
}

/// (epoch, seq, message) of a sequenced datagram's body.
pub(super) fn parse_seq(body: &[u8]) -> Option<(u32, u32, &[u8])> {
    let (head, rest) = body.split_at_checked(SEQ_HEADER)?;
    let epoch = u32::from_le_bytes(head.get(..4)?.try_into().ok()?);
    let seq = u32::from_le_bytes(head.get(4..8)?.try_into().ok()?);
    Some((epoch, seq, rest))
}

/// (capabilities, epoch, echoed epoch) from a ping or pong body; None for an older
/// copy's empty body.
pub(super) fn parse_caps(body: &[u8]) -> Option<(u8, u32, Option<u32>)> {
    let (&caps, rest) = body.split_first()?;
    let epoch = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
    let echo = rest
        .get(4..8)
        .and_then(|e| e.try_into().ok())
        .map(u32::from_le_bytes);
    Some((caps, epoch, echo))
}

pub(super) struct IncomingDgram<'a> {
    pub(super) kind: u8,
    pub(super) peer: PeerId,
    pub(super) body: &'a [u8],
    pub(super) from: Option<SocketAddr>,
    pub(super) elsewhere: bool,
}

#[cfg(test)]
pub(super) fn handle_datagram(
    dgram: IncomingDgram<'_>,
    conn: &Arc<Conn>,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
) {
    let mut out = Vec::new();
    handle_datagram_into(dgram, conn, data, sink, &mut out);
    if !out.is_empty() {
        sink.chan_data_batch(&out);
    }
}

#[cfg(test)]
pub(super) fn handle_datagram_into<'a>(
    dgram: IncomingDgram<'a>,
    conn: &Arc<Conn>,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    out: &mut Vec<ChanDataItem<'a>>,
) {
    handle_datagram_with(
        dgram,
        conn,
        data,
        sink,
        |conn, socket, channel, reliable, payload| {
            out.push(ChanDataItem {
                conn,
                socket,
                channel,
                reliable,
                data: payload,
            });
        },
    );
}

pub(super) fn handle_datagram_with<'a>(
    dgram: IncomingDgram<'a>,
    conn: &Arc<Conn>,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    mut on_chan: impl FnMut(Arc<Conn>, &'a str, u8, bool, &'a [u8]),
) {
    let IncomingDgram {
        kind,
        peer,
        body,
        from,
        elsewhere,
    } = dgram;
    match kind {
        DGRAM_PING => {
            // A ping from another of the peer's addresses gets its pong
            // there, but our traffic keeps going where it went.
            if let Some(from) = from
                && !elsewhere
            {
                conn.set_udp(Some(from));
            }
            let mut mismatch = false;
            let echo = parse_caps(body).map(|(_, epoch, _)| {
                let mut seq_in = conn.seq_in.lock();
                if !conn.udp_ok.load(Ordering::Acquire) || seq_in.epoch().is_none() {
                    seq_in.set_epoch(epoch);
                } else if seq_in.epoch() != Some(epoch) {
                    mismatch = true;
                }
                epoch
            });
            // Never overwrite an established epoch from an unauthenticated ping;
            // instead send a rate-limited reprobe ping so a pong carrying the peer's
            // live epoch heals any epoch poisoned by a tie-break's retiring connection.
            if mismatch && !elsewhere && !conn.retired() {
                conn.maybe_reprobe_udp();
            }
            // An older copy pings with an empty body and gets an empty pong
            // back, as it always did.
            let caps = echo.map(|e| (conn.epoch, Some(e)));
            let mut pkt = [0u8; PING_MAX_DATAGRAM];
            let len = encode_ping_pong(DGRAM_PONG, conn.local, caps, &mut pkt);
            if let Some(bytes) = pkt.get(..len) {
                if let Some(from) = from {
                    let _ = data.send_to(bytes, from);
                } else {
                    let _ = conn.send_dgram(bytes);
                }
            }
        }
        DGRAM_PONG => {
            let caps = parse_caps(body);
            if caps.is_some_and(|(_, _, echo)| echo != Some(conn.epoch)) {
                // An answer to another connection's ping (one the
                // tie-break or a move just replaced): it says nothing
                // about this one, and taking it would leave this one
                // unsequenced for good, as the pings stop once UDP works.
                return;
            }
            if let Some((caps, epoch, echo)) = caps {
                conn.seq_in.lock().set_epoch(epoch);
                if caps & CAP_SEQ != 0
                    && echo == Some(conn.epoch)
                    && !conn.peer_seq.swap(true, Ordering::Release)
                {
                    sink.log(&format!("lan udp to {peer} is sequenced"));
                }
            }
            if !conn.udp_ok.swap(true, Ordering::Release) {
                let _tx = conn.tx.lock();
                conn.ping_wake.notify_all();
                drop(_tx);
                match from {
                    Some(from) => sink.log(&format!(
                        "lan udp to {peer} works ({})",
                        crate::redact::RedactedLanAddr::new(from)
                    )),
                    None => sink.log(&format!("lan udp to {peer} works (tunnel)")),
                }
            }
        }
        DGRAM_MSG => {
            if let Some((socket, channel, reliable, payload)) =
                crate::wire::decode_chan_data_ref(body)
            {
                on_chan(conn.clone(), socket, channel, reliable, payload);
            }
        }
        DGRAM_SEQ => {
            let Some((epoch, seq, body)) = parse_seq(body) else {
                return;
            };
            let (fresh, wrong_epoch) = {
                let mut seq_in = conn.seq_in.lock();
                (seq_in.accept(epoch, seq), seq_in.epoch() != Some(epoch))
            };
            if !fresh {
                if wrong_epoch && !elsewhere && !conn.retired() {
                    conn.maybe_reprobe_udp();
                }
                let n = conn.dgram_drops.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 3 || n.is_power_of_two() {
                    sink.log(&format!(
                        "lan dropped a stale, duplicate or foreign datagram from {peer} (seq {seq}; {n} so far)"
                    ));
                }
                return;
            }
            if let Some((socket, channel, reliable, payload)) =
                crate::wire::decode_chan_data_ref(body)
            {
                on_chan(conn.clone(), socket, channel, reliable, payload);
            }
        }
        _ => {}
    }
}

struct PendingChanData {
    conn: Arc<Conn>,
    src: Option<usize>,
    sock_start: usize,
    sock_end: usize,
    data_start: usize,
    data_end: usize,
    channel: u8,
    reliable: bool,
}

fn slice_range(base: &[u8], sub: &[u8]) -> Option<(usize, usize)> {
    let start = (sub.as_ptr() as usize).checked_sub(base.as_ptr() as usize)?;
    let end = start.checked_add(sub.len())?;
    (end <= base.len()).then_some((start, end))
}

fn resolve_pending<'a>(
    p: PendingChanData,
    first: &'a [u8],
    extra: &'a [Vec<u8>],
) -> Option<ChanDataItem<'a>> {
    let buf = match p.src {
        None => first,
        Some(i) => extra.get(i)?.as_slice(),
    };
    let socket = std::str::from_utf8(buf.get(p.sock_start..p.sock_end)?).ok()?;
    let data = buf.get(p.data_start..p.data_end)?;
    Some(ChanDataItem {
        conn: p.conn,
        socket,
        channel: p.channel,
        reliable: p.reliable,
        data,
    })
}

fn dispatch_pending(
    sink: &Arc<dyn Sink>,
    first: &[u8],
    extra: &[Vec<u8>],
    pending: &mut Vec<PendingChanData>,
) {
    let n = pending.len();
    if n == 0 {
        return;
    }
    let it = pending
        .drain(..)
        .filter_map(|p| resolve_pending(p, first, extra));
    dispatch_chan_data_batch(sink, n, it);
}

pub(super) fn dispatch_chan_data_batch<'a>(
    sink: &Arc<dyn Sink>,
    n: usize,
    mut it: impl Iterator<Item = ChanDataItem<'a>>,
) {
    if n == 0 {
        return;
    }
    macro_rules! dispatch_exact {
        ($v:ident) => {
            if let Some($v) = it.next() {
                sink.chan_data_batch(&[$v]);
            }
        };
        ($($v:ident),+ $(,)?) => {
            match ($({ let _ = stringify!($v); it.next() }),+) {
                ($(Some($v)),+) => sink.chan_data_batch(&[$($v),+]),
                ($($v),+) => {
                    let fallback: Vec<ChanDataItem<'_>> =
                        [$($v),+].into_iter().flatten().chain(it).collect();
                    if !fallback.is_empty() {
                        sink.chan_data_batch(&fallback);
                    }
                }
            }
        };
    }
    match n {
        1 => dispatch_exact!(a),
        2 => dispatch_exact!(a, b),
        3 => dispatch_exact!(a, b, c),
        4 => dispatch_exact!(a, b, c, d),
        5 => dispatch_exact!(a, b, c, d, e),
        6 => dispatch_exact!(a, b, c, d, e, f),
        7 => dispatch_exact!(a, b, c, d, e, f, g),
        8 => dispatch_exact!(a, b, c, d, e, f, g, h),
        9 => dispatch_exact!(a, b, c, d, e, f, g, h, i),
        10 => dispatch_exact!(a, b, c, d, e, f, g, h, i, j),
        11 => dispatch_exact!(a, b, c, d, e, f, g, h, i, j, k),
        12 => dispatch_exact!(a, b, c, d, e, f, g, h, i, j, k, l),
        13 => dispatch_exact!(a, b, c, d, e, f, g, h, i, j, k, l, m),
        14 => dispatch_exact!(a, b, c, d, e, f, g, h, i, j, k, l, m, p),
        15 => dispatch_exact!(a, b, c, d, e, f, g, h, i, j, k, l, m, p, q),
        16 => dispatch_exact!(a, b, c, d, e, f, g, h, i, j, k, l, m, p, q, r),
        _ => {
            let out: Vec<ChanDataItem<'_>> = it.collect();
            if !out.is_empty() {
                sink.chan_data_batch(&out);
            }
        }
    }
}

fn for_each_direct_dgram<'a>(
    dgrams: &'a [(SocketAddr, &'a [u8])],
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    mut on_chan: impl FnMut(ChanDataItem<'a>),
) {
    let mut last_conn: Option<(PeerId, Arc<Conn>)> = None;
    for &(mesh_addr, d) in dgrams {
        let Some((kind, peer, body)) = parse_datagram(d) else {
            continue;
        };
        if !matches!(&last_conn, Some((p, _)) if *p == peer) {
            let Some(c) = sink.conn(peer) else {
                continue;
            };
            last_conn = Some((peer, c));
        }
        let Some((_, conn)) = &last_conn else {
            continue;
        };
        if conn.addr != mesh_addr {
            continue;
        }
        handle_datagram_with(
            IncomingDgram {
                kind,
                peer,
                body,
                from: None,
                elsewhere: false,
            },
            conn,
            data,
            sink,
            |conn, socket, channel, reliable, payload| {
                on_chan(ChanDataItem {
                    conn,
                    socket,
                    channel,
                    reliable,
                    data: payload,
                });
            },
        );
    }
}

pub(super) fn deliver_direct_dgrams(
    dgrams: &[(SocketAddr, &[u8])],
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
) {
    if dgrams.is_empty() {
        return;
    }
    if dgrams.len() == 1 {
        for_each_direct_dgram(dgrams, data, sink, |item| sink.chan_data_batch(&[item]));
        return;
    }
    if dgrams.len() <= UDP_RECV_BATCH {
        let mut stack: [Option<ChanDataItem<'_>>; UDP_RECV_BATCH] =
            [const { None }; UDP_RECV_BATCH];
        let mut count = 0usize;
        let mut overflow: Vec<ChanDataItem<'_>> = Vec::new();
        for_each_direct_dgram(dgrams, data, sink, |item| {
            if let Some(slot) = stack.get_mut(count) {
                *slot = Some(item);
                count += 1;
            } else {
                overflow.push(item);
            }
        });
        if overflow.is_empty() {
            dispatch_chan_data_batch(sink, count, stack.into_iter().take(count).flatten());
        } else {
            let out: Vec<ChanDataItem<'_>> = stack
                .into_iter()
                .take(count)
                .flatten()
                .chain(overflow)
                .collect();
            sink.chan_data_batch(&out);
        }
        return;
    }
    let mut out = Vec::with_capacity(dgrams.len());
    for_each_direct_dgram(dgrams, data, sink, |item| out.push(item));
    if !out.is_empty() {
        sink.chan_data_batch(&out);
    }
}

const CONN_CACHE_CAP: usize = 8;

/// Fixed-size 8-slot MRU cache of `(PeerId, Arc<Conn>)` so interleaved UDP traffic in
/// 3–8 player lobbies avoids per-datagram `Sink::conn` mutex lookups.
struct ConnCache {
    slots: [Option<(PeerId, Arc<Conn>)>; CONN_CACHE_CAP],
}

impl ConnCache {
    fn new() -> Self {
        Self {
            slots: [const { None }; CONN_CACHE_CAP],
        }
    }

    fn clear(&mut self) {
        self.slots = [const { None }; CONN_CACHE_CAP];
    }

    fn resolve(
        &mut self,
        peer: PeerId,
        sink: &Arc<dyn Sink>,
        addr_match: impl Fn(&Conn) -> bool,
    ) -> Option<Arc<Conn>> {
        if let Some(idx) = self
            .slots
            .iter()
            .position(|e| matches!(e, Some((p, _)) if *p == peer))
        {
            if let Some((_, c)) = self.slots.get(idx).and_then(Option::as_ref)
                && !c.retired()
                && addr_match(c)
            {
                let conn = c.clone();
                if idx > 0
                    && let Some(prefix) = self.slots.get_mut(..=idx)
                {
                    prefix.rotate_right(1);
                }
                return Some(conn);
            }
            if let Some(slot) = self.slots.get_mut(idx) {
                *slot = None;
            }
        }
        let c = sink.conn(peer)?;
        let out = c.clone();
        self.slots.rotate_right(1);
        if let Some(front) = self.slots.first_mut() {
            *front = Some((peer, c));
        }
        Some(out)
    }
}

pub(super) struct UdpRecvBuf {
    first: Vec<u8>,
    extra: Vec<Vec<u8>>,
    batch: Vec<(usize, usize, SocketAddr)>,
    pending: Vec<PendingChanData>,
    conn_cache: ConnCache,
}

impl UdpRecvBuf {
    pub(super) fn new() -> Self {
        Self {
            first: vec![0u8; 65536],
            extra: (1..UDP_RECV_BATCH).map(|_| vec![0u8; 65536]).collect(),
            batch: Vec::with_capacity(UDP_RECV_BATCH - 1),
            pending: Vec::with_capacity(UDP_RECV_BATCH),
            conn_cache: ConnCache::new(),
        }
    }
}

struct InboundUdp<'a> {
    bytes: &'a [u8],
    src: Option<usize>,
    from: SocketAddr,
}

fn process_udp_datagram(
    pkt: InboundUdp<'_>,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    foreign: &mut u64,
    conn_cache: &mut ConnCache,
    pending: &mut Vec<PendingChanData>,
) {
    let InboundUdp { bytes, src, from } = pkt;
    let Some((kind, peer, body)) = parse_datagram(bytes) else {
        return;
    };
    let Some(conn) = conn_cache.resolve(peer, sink, |c| c.addr.ip() == from.ip()) else {
        return;
    };
    // Direct in-process tunnels deliver authenticated datagrams via
    // `deliver_dgram`, never over the OS UDP socket (their synthetic
    // `127.128.0.0/9` address is unbound).
    if conn.dgram_tx.is_some() {
        return;
    }
    // Only from where the peer's TCP connection comes from, or vouched
    // for by an epoch (see foreign_ok): a datagram claiming its id from
    // elsewhere could otherwise redirect our traffic (a ping) or inject
    // channel data.
    let elsewhere = elsewhere(from, conn.addr, conn.udp_said);
    if elsewhere && !foreign_ok(kind, body, conn.epoch, conn.seq_in.lock().epoch()) {
        *foreign += 1;
        if *foreign <= 3 || foreign.is_power_of_two() {
            sink.log(&format!(
                "lan ignored a datagram for {peer} from {} (connected from {}; {foreign} so far)",
                crate::redact::RedactedLanAddr::new(from),
                crate::redact::RedactedLanAddr::new(conn.addr)
            ));
        }
        return;
    }
    handle_datagram_with(
        IncomingDgram {
            kind,
            peer,
            body,
            from: Some(from),
            elsewhere,
        },
        &conn,
        data,
        sink,
        |conn, socket, channel, reliable, payload| {
            if let (Some((sock_start, sock_end)), Some((data_start, data_end))) = (
                slice_range(bytes, socket.as_bytes()),
                slice_range(bytes, payload),
            ) {
                pending.push(PendingChanData {
                    conn,
                    src,
                    sock_start,
                    sock_end,
                    data_start,
                    data_end,
                    channel,
                    reliable,
                });
            }
        },
    );
}

/// Receives one blocking datagram from `data`, drains any immediately queued burst via
/// `recv_batch_nonblocking`, and delivers all `Msg::ChanData` frames in the burst via a
/// single [`Sink::chan_data_batch`] call. Returns the number of datagrams read from the
/// socket (`0` on timeout/error).
pub(super) fn pump_udp_once(
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    stop: &AtomicBool,
    bufs: &mut UdpRecvBuf,
    foreign: &mut u64,
) -> usize {
    let Ok((n, from)) = data.recv_from(&mut bufs.first) else {
        return 0;
    };
    bufs.batch.clear();
    if !stop.load(Ordering::Relaxed) {
        crate::sys::recv_batch_nonblocking(data, &mut bufs.extra, 0, &mut bufs.batch);
    }
    bufs.pending.clear();
    struct ClearConnCacheGuard<'a>(&'a mut ConnCache);
    impl Drop for ClearConnCacheGuard<'_> {
        fn drop(&mut self) {
            self.0.clear();
        }
    }
    let conn_cache = ClearConnCacheGuard(&mut bufs.conn_cache);
    if let Some(first) = bufs.first.get(..n) {
        process_udp_datagram(
            InboundUdp {
                bytes: first,
                src: None,
                from,
            },
            data,
            sink,
            foreign,
            conn_cache.0,
            &mut bufs.pending,
        );
    }
    let mut read = 1;
    for &(idx, len, from) in &bufs.batch {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(pkt) = bufs.extra.get(idx).and_then(|b| b.get(..len)) {
            process_udp_datagram(
                InboundUdp {
                    bytes: pkt,
                    src: Some(idx),
                    from,
                },
                data,
                sink,
                foreign,
                conn_cache.0,
                &mut bufs.pending,
            );
        }
        read += 1;
    }
    drop(conn_cache);
    dispatch_pending(sink, &bufs.first, &bufs.extra, &mut bufs.pending);
    read
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct CountingSink {
        conns: Vec<Arc<Conn>>,
        lookups: AtomicUsize,
    }

    impl Sink for CountingSink {
        fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
            true
        }
        fn message(&self, _: &Arc<Conn>, _: crate::wire::Msg, _: bool) {}
        fn disconnected(&self, _: &Arc<Conn>) {}
        fn knows(&self, _: PeerId) -> bool {
            true
        }
        fn upgradable(&self, _: PeerId) -> bool {
            false
        }
        fn conn(&self, peer: PeerId) -> Option<Arc<Conn>> {
            self.lookups.fetch_add(1, Ordering::Relaxed);
            self.conns.iter().find(|c| c.peer == peer).cloned()
        }
        fn other_version(&self, _: PeerId, _: u16) {}
        fn log(&self, _: &str) {}
    }

    #[cfg(not(miri))]
    #[test]
    fn conn_cache_mru_hit_eviction_and_retired_bypass() {
        let local = PeerId([0xaa; 16]);
        let conns: Vec<Arc<Conn>> = (1u8..=9u8)
            .map(|i| Conn::test_with_channel(PeerId([i; 16]), local).0)
            .collect();
        let counting = Arc::new(CountingSink {
            conns: conns.clone(),
            lookups: AtomicUsize::new(0),
        });
        let sink: Arc<dyn Sink> = counting.clone();
        let mut cache = ConnCache::new();

        // Fill all 8 slots: peer 1..=8.
        for i in 0..8usize {
            let Some(c) = conns.get(i) else { return };
            let got = cache.resolve(c.peer, &sink, |x| x.addr == c.addr);
            assert!(got.is_some());
        }
        assert_eq!(counting.lookups.load(Ordering::Relaxed), 8);

        // Interleaved hits on peers 1 and 2 must bypass sink.conn and promote them to MRU.
        let (Some(c1), Some(c2), Some(c3), Some(c9)) =
            (conns.first(), conns.get(1), conns.get(2), conns.get(8))
        else {
            return;
        };
        assert!(
            cache
                .resolve(c1.peer, &sink, |x| x.addr == c1.addr)
                .is_some()
        );
        assert!(
            cache
                .resolve(c2.peer, &sink, |x| x.addr == c2.addr)
                .is_some()
        );
        assert_eq!(counting.lookups.load(Ordering::Relaxed), 8);

        // Inserting peer 9 evicts peer 3 (oldest untouched), keeping peers 1 and 2 cached.
        assert!(
            cache
                .resolve(c9.peer, &sink, |x| x.addr == c9.addr)
                .is_some()
        );
        assert_eq!(counting.lookups.load(Ordering::Relaxed), 9);
        assert!(
            cache
                .resolve(c1.peer, &sink, |x| x.addr == c1.addr)
                .is_some()
        );
        assert_eq!(counting.lookups.load(Ordering::Relaxed), 9);
        assert!(
            cache
                .resolve(c3.peer, &sink, |x| x.addr == c3.addr)
                .is_some()
        );
        assert_eq!(counting.lookups.load(Ordering::Relaxed), 10);

        // Address mismatch bypasses cache and re-resolves.
        assert!(cache.resolve(c1.peer, &sink, |_| false).is_some());
        assert_eq!(counting.lookups.load(Ordering::Relaxed), 11);

        // Retired connection bypasses cache and re-resolves.
        c1.retire();
        assert!(
            cache
                .resolve(c1.peer, &sink, |x| x.addr == c1.addr)
                .is_some()
        );
        assert_eq!(counting.lookups.load(Ordering::Relaxed), 12);
    }
}
