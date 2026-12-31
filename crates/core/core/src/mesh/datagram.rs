use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::conn::Conn;
use super::sink::{ChanDataItem, Sink};
#[cfg(any(test, feature = "test-util"))]
use super::types::datagram_head;
use super::types::{
    CAP_SEQ, DGRAM_HEADER, DGRAM_MSG, DGRAM_PING, DGRAM_PONG, DGRAM_SEQ, SEQ_HEADER, caps_body,
    datagram,
};
use crate::id::PeerId;
#[cfg(any(test, feature = "test-util"))]
use crate::wire::Msg;
use crate::wire::VERSION;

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

/// Whether `d` is one of our datagrams and says `peer` sent it.
pub(crate) fn datagram_is_from(d: &[u8], peer: PeerId) -> bool {
    parse_datagram(d).is_some_and(|(_, id, _)| id == peer)
}

/// (kind, sender, body) of one of our datagrams.
pub(super) fn parse_datagram(d: &[u8]) -> Option<(u8, PeerId, &[u8])> {
    let (head, body) = d.split_at_checked(DGRAM_HEADER)?;
    if head.get(..2) != Some(b"PP") || head.get(2..4) != Some(&VERSION.to_le_bytes()) {
        return None;
    }
    let kind = *head.get(4)?;
    let id = PeerId(head.get(5..21)?.try_into().ok()?);
    Some((kind, id, body))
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

pub(super) fn handle_datagram_into<'a>(
    dgram: IncomingDgram<'a>,
    conn: &Arc<Conn>,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    out: &mut Vec<ChanDataItem<'a>>,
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
            let echo = parse_caps(body).map(|(_, epoch, _)| {
                let mut seq_in = conn.seq_in.lock();
                if !conn.udp_ok.load(Ordering::Acquire) || seq_in.epoch().is_none() {
                    seq_in.set_epoch(epoch);
                }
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
    if !matches!(last_conn, Some((p, _)) if *p == peer) {
        let Some(c) = sink.conn(peer) else { return };
        *last_conn = Some((peer, c));
    }
    let Some((_, conn)) = last_conn.as_ref() else {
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
    handle_datagram_into(
        IncomingDgram {
            kind,
            peer,
            body,
            from: Some(from),
            elsewhere,
        },
        conn,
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
    if let Some(first) = bufs.first.get(..n) {
        process_udp_datagram(first, from, data, sink, foreign, &mut last_conn, &mut out);
    }
    let mut read = 1;
    for &(idx, len, from) in &bufs.batch {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(pkt) = bufs.extra.get(idx).and_then(|b| b.get(..len)) {
            process_udp_datagram(pkt, from, data, sink, foreign, &mut last_conn, &mut out);
        }
        read += 1;
    }
    if !out.is_empty() {
        sink.chan_data_batch(&out);
    }
    read
}
