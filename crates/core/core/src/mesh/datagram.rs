use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::conn::Conn;
use super::{ChanDataItem, Sink};
use crate::id::PeerId;
#[cfg(any(test, feature = "test-util"))]
use crate::wire::Msg;
use crate::wire::VERSION;

/// Biggest datagram we send: under a typical 1500-byte MTU with room for headers.
pub(super) const MAX_DATAGRAM: usize = 1200;
pub(super) const DGRAM_PING: u8 = 0;
pub(super) const DGRAM_PONG: u8 = 1;
pub(super) const DGRAM_MSG: u8 = 2;
/// Channel data with the sender's epoch and a sequence number; only sent to a peer that
/// echoed our epoch with `CAP_SEQ` (older copies ignore unknown kinds).
pub(super) const DGRAM_SEQ: u8 = 3;
/// Capability bits in a ping or pong body.
pub(super) const CAP_SEQ: u8 = 1;
/// Sequence numbers this far behind the newest are too old to deliver.
const SEQ_WINDOW: u32 = 64;
/// Maximum datagrams processed per wake on the `peerparty-udp` thread (1 blocking
/// `recv_from` + up to `UDP_RECV_BATCH - 1` drained via `recv_batch_nonblocking`).
const UDP_RECV_BATCH: usize = 16;

/// Which recent sequence numbers arrived: drops duplicates and datagrams more than
/// SEQ_WINDOW behind the newest, delivers reordered ones inside the window.
#[derive(Default)]
pub(crate) struct SeqWindow {
    started: bool,
    newest: u32,
    /// Bit i: newest - i arrived.
    seen: u64,
}

impl SeqWindow {
    /// Whether `seq` is new; records it.
    pub(crate) fn accept(&mut self, seq: u32) -> bool {
        if !self.started {
            self.started = true;
            self.newest = seq;
            self.seen = 1;
            return true;
        }
        let ahead = seq.wrapping_sub(self.newest) as i32;
        if ahead > 0 {
            let ahead = ahead as u32;
            self.seen = if ahead >= SEQ_WINDOW {
                0
            } else {
                self.seen << ahead
            };
            self.seen |= 1;
            self.newest = seq;
            return true;
        }
        let behind = ahead.unsigned_abs();
        if behind >= SEQ_WINDOW {
            return false;
        }
        let bit = 1u64 << behind;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }
}

/// What came of the peer's sequenced datagrams on one connection: its epoch (from its
/// pings and pongs) and the window of sequence numbers seen in that epoch.
#[derive(Default)]
pub(crate) struct PeerSeq {
    epoch: Option<u32>,
    window: SeqWindow,
}

impl PeerSeq {
    /// The peer's epoch, from a ping or pong. A different one is a new sequence (the
    /// peer's side of the connection changed, say after a tie-break), so the window
    /// starts over: kept, the old sequence's newest number would make the new one's
    /// first datagrams look stale and drop them.
    pub(crate) fn set_epoch(&mut self, epoch: u32) {
        if self.epoch != Some(epoch) {
            self.epoch = Some(epoch);
            self.window = SeqWindow::default();
        }
    }

    /// Whether a sequenced datagram is from the peer's current epoch and new; records it.
    pub(crate) fn accept(&mut self, epoch: u32, seq: u32) -> bool {
        self.epoch == Some(epoch) && self.window.accept(seq)
    }

    pub(crate) fn epoch(&self) -> Option<u32> {
        self.epoch
    }
}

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

const SEQ_HEADER: usize = 4 + 4;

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
    if body.len() < SEQ_HEADER {
        return None;
    }
    let epoch = u32::from_le_bytes(body[..4].try_into().ok()?);
    let seq = u32::from_le_bytes(body[4..8].try_into().ok()?);
    Some((epoch, seq, &body[SEQ_HEADER..]))
}

/// A ping body (`echo` None) or a pong body (`echo` = the epoch of the ping it answers):
/// our capabilities and epoch.
pub(super) fn caps_body(epoch: u32, echo: Option<u32>) -> Vec<u8> {
    let mut b = vec![CAP_SEQ];
    b.extend_from_slice(&epoch.to_le_bytes());
    if let Some(e) = echo {
        b.extend_from_slice(&e.to_le_bytes());
    }
    b
}

/// (capabilities, epoch, echoed epoch) from a ping or pong body; None for an older
/// copy's empty body.
pub(super) fn parse_caps(body: &[u8]) -> Option<(u8, u32, Option<u32>)> {
    if body.len() < 5 {
        return None;
    }
    let epoch = u32::from_le_bytes(body[1..5].try_into().ok()?);
    let echo = body
        .get(5..9)
        .and_then(|e| e.try_into().ok())
        .map(u32::from_le_bytes);
    Some((body[0], epoch, echo))
}

const DGRAM_HEADER: usize = 2 + 2 + 1 + 16;

/// A datagram's header, in a buffer with room for `body` bytes after it.
fn datagram_head(kind: u8, from: PeerId, body: usize) -> Vec<u8> {
    let mut d = Vec::with_capacity(DGRAM_HEADER + body);
    d.extend_from_slice(b"PP");
    d.extend_from_slice(&VERSION.to_le_bytes());
    d.push(kind);
    d.extend_from_slice(&from.0);
    d
}

pub(super) fn datagram(kind: u8, from: PeerId, body: &[u8]) -> Vec<u8> {
    let mut d = datagram_head(kind, from, body.len());
    d.extend_from_slice(body);
    d
}

/// A channel message as one datagram, built in one buffer: sequenced (with our `epoch`
/// and a sequence number of 0 for `set_seq` to fill in once it is sent) or plain.
#[cfg(any(test, feature = "test-util"))]
pub(crate) fn unreliable_datagram(from: PeerId, epoch: Option<u32>, msg: &Msg) -> Vec<u8> {
    let kind = if epoch.is_some() {
        DGRAM_SEQ
    } else {
        DGRAM_MSG
    };
    let mut d = datagram_head(kind, from, SEQ_HEADER + 256);
    if let Some(epoch) = epoch {
        d.extend_from_slice(&epoch.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
    }
    msg.encode_onto(d)
}

/// Encodes a `Msg::ChanData` datagram directly into `out`, returning the written length
/// when it fits (byte-for-byte identical to `unreliable_datagram` for `Msg::ChanData`).
pub(super) fn encode_unreliable_chan(
    from: PeerId,
    epoch: Option<u32>,
    socket: &str,
    channel: u8,
    reliable: bool,
    data: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let seq_len = if epoch.is_some() { SEQ_HEADER } else { 0 };
    // Wire layout of Msg::ChanData: tag(1) + socket_len(4) + socket + channel(1) + reliable(1) + data_len(4) + data.
    let total = DGRAM_HEADER
        .checked_add(seq_len)?
        .checked_add(11)?
        .checked_add(socket.len())?
        .checked_add(data.len())?;
    if total > out.len() {
        return None;
    }
    let socket_len = u32::try_from(socket.len()).ok()?;
    let data_len = u32::try_from(data.len()).ok()?;
    let kind = if epoch.is_some() {
        DGRAM_SEQ
    } else {
        DGRAM_MSG
    };
    let mut pos = 0;
    let mut put = |bytes: &[u8]| {
        out[pos..pos + bytes.len()].copy_from_slice(bytes);
        pos += bytes.len();
    };
    put(b"PP");
    put(&VERSION.to_le_bytes());
    put(&[kind]);
    put(&from.0);
    if let Some(epoch) = epoch {
        put(&epoch.to_le_bytes());
        put(&0u32.to_le_bytes());
    }
    put(&[13u8]);
    put(&socket_len.to_le_bytes());
    put(socket.as_bytes());
    put(&[channel, reliable as u8]);
    put(&data_len.to_le_bytes());
    put(data);
    debug_assert_eq!(pos, total);
    Some(pos)
}

/// Writes a sequenced datagram's sequence number.
pub(super) fn set_seq(d: &mut [u8], seq: u32) {
    if let Some(s) = d.get_mut(DGRAM_HEADER + 4..DGRAM_HEADER + SEQ_HEADER) {
        s.copy_from_slice(&seq.to_le_bytes());
    }
}

/// Whether `d` is one of our datagrams and says `peer` sent it.
pub(crate) fn datagram_is_from(d: &[u8], peer: PeerId) -> bool {
    parse_datagram(d).is_some_and(|(_, id, _)| id == peer)
}

/// (kind, sender, body) of one of our datagrams.
pub(super) fn parse_datagram(d: &[u8]) -> Option<(u8, PeerId, &[u8])> {
    if d.len() < DGRAM_HEADER || &d[..2] != b"PP" || d[2..4] != VERSION.to_le_bytes() {
        return None;
    }
    let id = PeerId(d[5..21].try_into().ok()?);
    Some((d[4], id, &d[DGRAM_HEADER..]))
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "test wrapper forwarding arguments to handle_datagram_into"
)]
pub(super) fn handle_datagram(
    kind: u8,
    peer: PeerId,
    body: &[u8],
    from: Option<SocketAddr>,
    elsewhere: bool,
    conn: &Arc<Conn>,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
) {
    let mut out = Vec::new();
    handle_datagram_into(
        kind, peer, body, from, elsewhere, conn, data, sink, &mut out,
    );
    if !out.is_empty() {
        sink.chan_data_batch(&out);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "hot-path datagram handler taking borrowed slice and output batch buffer"
)]
pub(super) fn handle_datagram_into<'a>(
    kind: u8,
    peer: PeerId,
    body: &'a [u8],
    from: Option<SocketAddr>,
    elsewhere: bool,
    conn: &Arc<Conn>,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    out: &mut Vec<ChanDataItem<'a>>,
) {
    match kind {
        DGRAM_PING => {
            // A ping from another of the peer's addresses gets its pong
            // there, but our traffic keeps going where it went.
            if let Some(from) = from
                && !elsewhere
            {
                conn.set_udp(Some(from));
            }
            let echo = parse_caps(body).map(|(_, epoch, _)| {
                conn.seq_in.lock().set_epoch(epoch);
                epoch
            });
            // An older copy pings with an empty body and gets an empty pong
            // back, as it always did.
            let pong = match echo {
                Some(e) => caps_body(conn.epoch, Some(e)),
                None => Vec::new(),
            };
            let pkt = datagram(DGRAM_PONG, conn.local, &pong);
            if let Some(from) = from {
                let _ = data.send_to(&pkt, from);
            } else {
                let _ = conn.send_dgram(&pkt);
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
            if let Some((socket, channel, reliable, data)) = crate::wire::decode_chan_data_ref(body)
            {
                out.push(ChanDataItem {
                    conn: conn.clone(),
                    socket,
                    channel,
                    reliable,
                    data,
                });
            }
        }
        DGRAM_SEQ => {
            let Some((epoch, seq, body)) = parse_seq(body) else {
                return;
            };
            let fresh = conn.seq_in.lock().accept(epoch, seq);
            if !fresh {
                let n = conn.dgram_drops.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 3 || n.is_power_of_two() {
                    sink.log(&format!(
                        "lan dropped a stale, duplicate or foreign datagram from {peer} (seq {seq}; {n} so far)"
                    ));
                }
                return;
            }
            if let Some((socket, channel, reliable, data)) = crate::wire::decode_chan_data_ref(body)
            {
                out.push(ChanDataItem {
                    conn: conn.clone(),
                    socket,
                    channel,
                    reliable,
                    data,
                });
            }
        }
        _ => {}
    }
}

pub(super) struct UdpRecvBuf {
    first: Vec<u8>,
    extra: Vec<Vec<u8>>,
    batch: Vec<(usize, usize, SocketAddr)>,
}

impl UdpRecvBuf {
    pub(super) fn new() -> Self {
        Self {
            first: vec![0u8; 65536],
            extra: (1..UDP_RECV_BATCH).map(|_| vec![0u8; 65536]).collect(),
            batch: Vec::with_capacity(UDP_RECV_BATCH - 1),
        }
    }
}

fn process_udp_datagram<'a>(
    bytes: &'a [u8],
    from: SocketAddr,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    foreign: &mut u64,
    last_conn: &mut Option<(PeerId, Arc<Conn>)>,
    out: &mut Vec<ChanDataItem<'a>>,
) {
    let Some((kind, peer, body)) = parse_datagram(bytes) else {
        return;
    };
    let conn = match last_conn {
        Some((p, c)) if *p == peer => c.clone(),
        _ => {
            let Some(c) = sink.conn(peer) else { return };
            *last_conn = Some((peer, c.clone()));
            c
        }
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
    handle_datagram_into(
        kind,
        peer,
        body,
        Some(from),
        elsewhere,
        &conn,
        data,
        sink,
        out,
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
    let mut out = Vec::with_capacity(1 + bufs.batch.len());
    let mut last_conn: Option<(PeerId, Arc<Conn>)> = None;
    process_udp_datagram(
        &bufs.first[..n],
        from,
        data,
        sink,
        foreign,
        &mut last_conn,
        &mut out,
    );
    let mut read = 1;
    for &(idx, len, from) in &bufs.batch {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        process_udp_datagram(
            &bufs.extra[idx][..len],
            from,
            data,
            sink,
            foreign,
            &mut last_conn,
            &mut out,
        );
        read += 1;
    }
    if !out.is_empty() {
        sink.chan_data_batch(&out);
    }
    read
}
