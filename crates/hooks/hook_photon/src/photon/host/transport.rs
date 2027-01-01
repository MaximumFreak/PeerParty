use super::super::enet::{self, Peer, State};
use super::super::server::{Out, Server, WS_BASE, WSS_BASE, is_tcp};
use super::super::ws;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a write to a TCP or WebSocket client may take (see `Adapter::put`).
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// What the reader threads hand the server thread.
pub(super) enum Input {
    Udp(usize, SocketAddr, Vec<u8>),
    /// A UDP datagram received on the direct Chat FrontEnd port (5057), routed to Master.
    ChatUdp(SocketAddr, Vec<u8>),
    TcpOpen(usize, SocketAddr, TcpStream),
    /// A WebSocket client after its handshake; true when PeerParty made its Init (the
    /// server's Init response is then not for the client).
    WsOpen(usize, SocketAddr, TcpStream, bool),
    /// Bytes to write to a client as they are (WebSocket frames: ping answers, pongs).
    Write(usize, SocketAddr, Vec<u8>),
    /// A framed message: channel, reliable, the message.
    TcpFrame(usize, SocketAddr, u8, bool, Vec<u8>),
    /// A ping with the client's time.
    TcpPing(usize, SocketAddr, [u8; 4]),
    TcpClosed(usize, SocketAddr),
}

/// Maximum queued outbound frames per TCP/WebSocket client before closing a stalled peer.
const MAX_SEND_QUEUE: usize = 64;

/// A TCP client's ENet stand-in.
pub(super) struct Adapter {
    pub(super) peer: Peer,
    pub(super) stream: TcpStream,
    /// Bounded outbound queue drained by a dedicated writer thread so a stalled
    /// client never blocks `run_server_loop`.
    wtx: mpsc::SyncSender<Vec<u8>>,
    /// Frames that came before the peer was connected.
    pub(super) queued: Vec<(u8, bool, Vec<u8>)>,
    /// A WebSocket client: messages go out as WebSocket frames.
    ws: bool,
    /// The server's Init response is dropped (the client sent no Init).
    drop_init_response: bool,
}

/// The reader thread holds its own handle to the stream: shutting it down is what ends
/// that thread when the server stops, not only when the client goes.
impl Drop for Adapter {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

impl Adapter {
    pub(super) fn new(
        peer: Peer,
        stream: TcpStream,
        ws: bool,
        drop_init_response: bool,
    ) -> Adapter {
        let (wtx, wrx) = mpsc::sync_channel::<Vec<u8>>(MAX_SEND_QUEUE);
        if let Ok(mut wstream) = stream.try_clone() {
            let _ = std::thread::Builder::new()
                .name("photon-tcp-write".into())
                .spawn(move || {
                    while let Ok(bytes) = wrx.recv() {
                        if wstream.write_all(&bytes).is_err() {
                            let _ = wstream.shutdown(std::net::Shutdown::Both);
                            break;
                        }
                    }
                });
        }
        Adapter {
            peer,
            stream,
            wtx,
            queued: Vec::new(),
            ws,
            drop_init_response,
        }
    }

    pub(super) fn write(&mut self, channel: u8, reliable: bool, msg: &[u8]) {
        if self.ws {
            if self.drop_init_response
                && msg.first().is_some_and(|b| matches!(b, 0xF3 | 0xFD))
                && msg.get(1).is_some_and(|b| b & 0x7F == 1)
            {
                self.drop_init_response = false;
                return;
            }
            self.put_owned(ws::frame(ws::OP_BINARY, msg));
            return;
        }
        let mut f = Vec::with_capacity(msg.len() + 7);
        f.push(0xFB);
        f.extend_from_slice(&((msg.len() + 7) as u32).to_be_bytes());
        f.push(channel);
        f.push(u8::from(reliable));
        f.extend_from_slice(msg);
        self.put_owned(f);
    }

    /// Enqueues bytes for the per-client writer thread without blocking `run_server_loop`.
    /// If the client stalls and fills `MAX_SEND_QUEUE`, the socket is shut down immediately.
    pub(super) fn put(&mut self, bytes: &[u8]) {
        self.put_owned(bytes.to_vec());
    }

    /// Like [`Self::put`], taking ownership of `bytes` to avoid a second allocation and copy.
    pub(super) fn put_owned(&mut self, bytes: Vec<u8>) {
        if self.wtx.try_send(bytes).is_err() {
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Reads one TCP client's frames and pings until it closes.
pub(super) fn read_tcp(sock: usize, from: SocketAddr, s: TcpStream, tx: mpsc::SyncSender<Input>) {
    read_tcp_from(sock, from, io::BufReader::new(s), &tx);
}

fn read_tcp_from(sock: usize, from: SocketAddr, mut s: impl Read, tx: &mpsc::SyncSender<Input>) {
    let mut first = [0u8; 1];
    loop {
        if s.read_exact(&mut first).is_err() {
            break;
        }
        match first[0] {
            0xF0 => {
                let mut t = [0u8; 4];
                if s.read_exact(&mut t).is_err() || tx.send(Input::TcpPing(sock, from, t)).is_err()
                {
                    break;
                }
            }
            0xFB => {
                let mut h = [0u8; 6];
                if s.read_exact(&mut h).is_err() {
                    break;
                }
                let len = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
                if !(7..=enet::MAX_MESSAGE + 7).contains(&len) {
                    break;
                }
                let mut msg = vec![0u8; len - 7];
                if s.read_exact(&mut msg).is_err() {
                    break;
                }
                // Delivery modes 1 and 3 are reliable.
                if tx
                    .send(Input::TcpFrame(sock, from, h[4], h[5] & 1 == 1, msg))
                    .is_err()
                {
                    break;
                }
            }
            _ => break,
        }
    }
    let _ = tx.send(Input::TcpClosed(sock, from));
}

pub(super) fn has_wss_header(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head);
    text.split("\r\n").skip(1).any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim()
                .eq_ignore_ascii_case(super::super::wss::INTERNAL_WSS_HEADER)
                && v.trim() == "1"
        })
    })
}

/// Builds a 32-byte RFC 5389 STUN Binding Success Response with `XOR-MAPPED-ADDRESS`
/// (IPv4) when `data` is a valid STUN Binding Request.
pub(super) fn stun_binding_response(data: &[u8], from: SocketAddr) -> Option<[u8; 32]> {
    const MAGIC_COOKIE: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];
    const MAGIC_U32: u32 = 0x2112_A442;
    const MAGIC_HI: u16 = 0x2112;

    if data.len() < 20
        || data.get(0..2) != Some(&[0x00, 0x01][..])
        || data.get(4..8) != Some(&MAGIC_COOKIE[..])
    {
        return None;
    }
    let (Some(&l0), Some(&l1), Some(tx_id)) = (data.get(2), data.get(3), data.get(8..20)) else {
        return None;
    };
    let msg_len = u16::from_be_bytes([l0, l1]) as usize;
    if !msg_len.is_multiple_of(4) || 20 + msg_len > data.len() {
        return None;
    }
    let SocketAddr::V4(v4) = from else {
        return None;
    };

    let mut out = [0u8; 32];
    // Binding Success Response (0x0101), length 12, magic cookie, transaction ID.
    out[0..2].copy_from_slice(&0x0101u16.to_be_bytes());
    out[2..4].copy_from_slice(&12u16.to_be_bytes());
    out[4..8].copy_from_slice(&MAGIC_COOKIE);
    out[8..20].copy_from_slice(tx_id);
    // XOR-MAPPED-ADDRESS (0x0020), length 8, reserved 0, family IPv4 (0x01).
    out[20..22].copy_from_slice(&0x0020u16.to_be_bytes());
    out[22..24].copy_from_slice(&8u16.to_be_bytes());
    out[24] = 0x00;
    out[25] = 0x01;
    out[26..28].copy_from_slice(&(v4.port() ^ MAGIC_HI).to_be_bytes());
    let x_ip = u32::from_be_bytes(v4.ip().octets()) ^ MAGIC_U32;
    out[28..32].copy_from_slice(&x_ip.to_be_bytes());
    Some(out)
}

/// Does a WebSocket client's handshake, then reads its messages until it closes.
pub(super) fn read_ws(
    role: usize,
    from: SocketAddr,
    mut s: TcpStream,
    tx: mpsc::SyncSender<Input>,
    start: Instant,
) {
    let _ = s.set_read_timeout(Some(WRITE_TIMEOUT));
    let Ok(head) = ws::read_head_tcp(&mut s) else {
        return;
    };
    let sock = if has_wss_header(&head) {
        WSS_BASE + role
    } else {
        WS_BASE + role
    };
    let Ok(hs) = ws::accept_head(&head, &mut s) else {
        return;
    };
    let _ = s.set_read_timeout(None);
    let Ok(w) = s.try_clone() else { return };
    if tx
        .send(Input::WsOpen(sock, from, w, hs.init.is_some()))
        .is_err()
    {
        return;
    }
    if let Some(init) = hs.init
        && tx.send(Input::TcpFrame(sock, from, 0, true, init)).is_err()
    {
        return;
    }
    read_ws_from(sock, from, io::BufReader::new(s), hs.proto, &tx, start);
}

fn read_ws_from(
    sock: usize,
    from: SocketAddr,
    mut s: impl Read,
    proto: super::super::message::Proto,
    tx: &mpsc::SyncSender<Input>,
    start: Instant,
) {
    let mut msg: Vec<u8> = Vec::new();
    let mut fragmented = false;
    while let Ok((fin, op, payload)) = ws::read_frame(&mut s) {
        match op {
            ws::OP_CLOSE => {
                if !fin || payload.len() > 125 {
                    break;
                }
                let _ = tx.send(Input::Write(
                    sock,
                    from,
                    ws::frame(
                        ws::OP_CLOSE,
                        payload.get(..payload.len().min(2)).unwrap_or(&payload),
                    ),
                ));
                break;
            }
            ws::OP_PING => {
                if !fin || payload.len() > 125 {
                    break;
                }
                let _ = tx.send(Input::Write(sock, from, ws::frame(ws::OP_PONG, &payload)));
                continue;
            }
            ws::OP_PONG => {
                if !fin || payload.len() > 125 {
                    break;
                }
                continue;
            }
            0 if !fragmented => break,
            1 | ws::OP_BINARY if fragmented => break,
            0 | 1 | ws::OP_BINARY => {}
            _ => break,
        }
        msg.extend_from_slice(&payload);
        if msg.len() > enet::MAX_MESSAGE {
            break;
        }
        if !fin {
            fragmented = true;
            continue;
        }
        fragmented = false;
        let whole = std::mem::take(&mut msg);
        let out = match ws::sort(whole, proto, start.elapsed().as_millis() as i32) {
            ws::Message::ToServer(m) => Input::TcpFrame(sock, from, 0, true, m),
            ws::Message::Ping(answer) => {
                Input::Write(sock, from, ws::frame(ws::OP_BINARY, &answer))
            }
            ws::Message::Drop => continue,
        };
        if tx.send(out).is_err() {
            break;
        }
    }
    let _ = tx.send(Input::TcpClosed(sock, from));
}

/// Outgoing UDP sockets, including the optional direct Chat FrontEnd socket (5057).
pub(super) struct UdpSenders {
    pub(super) sockets: Vec<Option<UdpSocket>>,
    pub(super) chat: Option<UdpSocket>,
    pub(super) chat_peers: HashSet<SocketAddr>,
}

impl UdpSenders {
    pub(super) fn send(&self, sock: usize, to: SocketAddr, data: &[u8]) {
        if sock == 1
            && self.chat_peers.contains(&to)
            && let Some(s) = self.chat.as_ref()
        {
            let _ = s.send_to(data, to);
        } else if let Some(Some(s)) = self.sockets.get(sock) {
            let _ = s.send_to(data, to);
        }
    }

    pub(super) fn prune_chat_peers(&mut self, keep: impl Fn(SocketAddr) -> bool) {
        self.chat_peers.retain(|addr| keep(*addr));
    }
}

/// Hands the server's datagrams to UDP sockets or to TCP adapters, and the adapters'
/// answers back to the server, until nothing is left to move.
pub(super) fn route(
    server: &mut Server,
    adapters: &mut HashMap<(usize, SocketAddr), Adapter>,
    senders: &UdpSenders,
    outs: Vec<Out>,
    now: i64,
) {
    let mut work: VecDeque<Out> = outs.into();
    while let Some(o) = work.pop_front() {
        if !is_tcp(o.sock) {
            senders.send(o.sock, o.to, &o.data);
            continue;
        }
        let Some(a) = adapters.get_mut(&(o.sock, o.to)) else {
            continue;
        };
        if let Ok((hdr, cmds)) = enet::parse(&o.data) {
            a.peer.handle(&hdr, cmds, now);
        }
        while let Some(d) = a.peer.dispatch() {
            a.write(d.channel, d.reliable, &d.payload);
        }
        if a.peer.state == State::Connected {
            for (ch, rel, m) in std::mem::take(&mut a.queued) {
                a.peer.send(ch, &m, rel, false);
            }
        }
        for dg in a.peer.flush(now) {
            work.extend(server.on_datagram(o.sock, o.to, &dg, now));
        }
        let dead = matches!(a.peer.state, State::Disconnected | State::TimedOut);
        if dead {
            adapters.remove(&(o.sock, o.to));
        }
    }
}

/// Datagrams an adapter produced, into the server and on to wherever its answers go.
pub(super) fn feed(
    server: &mut Server,
    adapters: &mut HashMap<(usize, SocketAddr), Adapter>,
    senders: &UdpSenders,
    key: (usize, SocketAddr),
    dgs: Vec<Vec<u8>>,
    now: i64,
) {
    for dg in dgs {
        let outs = server.on_datagram(key.0, key.1, &dg, now);
        route(server, adapters, senders, outs, now);
    }
}

/// `Options::allow`, asked once per address every ALLOW_FOR (it can look at every peer).
pub(super) struct Allowed {
    allow: Arc<dyn Fn(SocketAddr) -> bool + Send + Sync>,
    seen: HashMap<IpAddr, (bool, Instant)>,
}

const ALLOW_FOR: Duration = Duration::from_secs(2);

impl Allowed {
    pub(super) fn new(allow: Arc<dyn Fn(SocketAddr) -> bool + Send + Sync>) -> Allowed {
        Allowed {
            allow,
            seen: HashMap::new(),
        }
    }

    pub(super) fn check(&mut self, from: SocketAddr) -> bool {
        if let Some((ok, at)) = self.seen.get(&from.ip())
            && at.elapsed() < ALLOW_FOR
        {
            return *ok;
        }
        if self.seen.len() > 4096 {
            self.seen.clear();
        }
        let ok = (self.allow)(from);
        self.seen.insert(from.ip(), (ok, Instant::now()));
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddrV4};

    fn test_addr() -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5055))
    }

    fn encode_frame(channel: u8, mode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(payload.len() + 7);
        out.push(0xFB);
        out.extend_from_slice(&((payload.len() + 7) as u32).to_be_bytes());
        out.push(channel);
        out.push(mode);
        out.extend_from_slice(payload);
        out
    }

    struct ChunkedReader<'a> {
        data: &'a [u8],
        pos: usize,
        chunk: usize,
    }

    impl Read for ChunkedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.chunk).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn read_tcp_from_handles_back_to_back_frames_and_pings() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&encode_frame(0, 1, b"first"));
        bytes.extend_from_slice(&[0xF0, 0x11, 0x22, 0x33, 0x44]);
        bytes.extend_from_slice(&encode_frame(2, 0, b"second"));
        bytes.extend_from_slice(&encode_frame(1, 3, b""));
        bytes.extend_from_slice(&[0xF0, 0xAA, 0xBB, 0xCC, 0xDD]);

        let (tx, rx) = mpsc::sync_channel(64);
        read_tcp_from(7, test_addr(), io::BufReader::new(bytes.as_slice()), &tx);
        drop(tx);
        let events: Vec<Input> = rx.into_iter().collect();
        assert_eq!(events.len(), 6);
        assert!(matches!(
            &events[0],
            Input::TcpFrame(7, _, 0, true, msg) if msg == b"first"
        ));
        assert!(matches!(
            &events[1],
            Input::TcpPing(7, _, [0x11, 0x22, 0x33, 0x44])
        ));
        assert!(matches!(
            &events[2],
            Input::TcpFrame(7, _, 2, false, msg) if msg == b"second"
        ));
        assert!(matches!(
            &events[3],
            Input::TcpFrame(7, _, 1, true, msg) if msg.is_empty()
        ));
        assert!(matches!(
            &events[4],
            Input::TcpPing(7, _, [0xAA, 0xBB, 0xCC, 0xDD])
        ));
        assert!(matches!(&events[5], Input::TcpClosed(7, _)));
    }

    #[test]
    fn read_tcp_from_handles_split_chunked_reads() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0xF0, 1, 2, 3, 4]);
        bytes.extend_from_slice(&encode_frame(3, 1, b"chunked-payload"));
        bytes.extend_from_slice(&encode_frame(4, 2, b"tail"));

        let reader = ChunkedReader {
            data: &bytes,
            pos: 0,
            chunk: 1,
        };
        let (tx, rx) = mpsc::sync_channel(64);
        read_tcp_from(9, test_addr(), io::BufReader::new(reader), &tx);
        drop(tx);
        let events: Vec<Input> = rx.into_iter().collect();
        assert_eq!(events.len(), 4);
        assert!(matches!(&events[0], Input::TcpPing(9, _, [1, 2, 3, 4])));
        assert!(matches!(
            &events[1],
            Input::TcpFrame(9, _, 3, true, msg) if msg == b"chunked-payload"
        ));
        assert!(matches!(
            &events[2],
            Input::TcpFrame(9, _, 4, false, msg) if msg == b"tail"
        ));
        assert!(matches!(&events[3], Input::TcpClosed(9, _)));
    }

    #[test]
    fn read_tcp_from_rejects_short_and_oversized_frames() {
        let mut short = vec![0xFB];
        short.extend_from_slice(&6u32.to_be_bytes());
        short.extend_from_slice(&[0, 1]);
        let (tx, rx) = mpsc::sync_channel(64);
        read_tcp_from(1, test_addr(), io::BufReader::new(short.as_slice()), &tx);
        drop(tx);
        let events: Vec<Input> = rx.into_iter().collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Input::TcpClosed(1, _)));

        let mut oversized = vec![0xFB];
        oversized.extend_from_slice(&((enet::MAX_MESSAGE + 8) as u32).to_be_bytes());
        oversized.extend_from_slice(&[0, 1]);
        let (tx, rx) = mpsc::sync_channel(64);
        read_tcp_from(
            2,
            test_addr(),
            io::BufReader::new(oversized.as_slice()),
            &tx,
        );
        drop(tx);
        let events: Vec<Input> = rx.into_iter().collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Input::TcpClosed(2, _)));
    }

    #[test]
    fn read_tcp_from_handles_clean_eof() {
        let (tx, rx) = mpsc::sync_channel(64);
        read_tcp_from(5, test_addr(), io::BufReader::new(&[][..]), &tx);
        drop(tx);
        let events: Vec<Input> = rx.into_iter().collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Input::TcpClosed(5, _)));
    }

    fn encode_masked_ws_frame(fin: bool, op: u8, mask: [u8; 4], payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() <= 125);
        let mut out = Vec::with_capacity(6 + payload.len());
        out.push(if fin { 0x80 | op } else { op });
        out.push(0x80 | payload.len() as u8);
        out.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            out.push(b ^ mask[i % 4]);
        }
        out
    }

    #[test]
    fn read_ws_from_handles_back_to_back_masked_frames() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&encode_masked_ws_frame(
            true,
            ws::OP_BINARY,
            [0x12, 0x34, 0x56, 0x78],
            b"first",
        ));
        bytes.extend_from_slice(&encode_masked_ws_frame(
            true,
            ws::OP_PING,
            [0xAB, 0xCD, 0xEF, 0x01],
            b"hi",
        ));
        bytes.extend_from_slice(&encode_masked_ws_frame(
            true,
            ws::OP_PONG,
            [0x01, 0x02, 0x03, 0x04],
            b"ok",
        ));
        bytes.extend_from_slice(&encode_masked_ws_frame(
            true,
            ws::OP_BINARY,
            [0x9A, 0xBC, 0xDE, 0xF0],
            b"second",
        ));
        bytes.extend_from_slice(&encode_masked_ws_frame(
            true,
            ws::OP_CLOSE,
            [0x11, 0x22, 0x33, 0x44],
            &[0x03, 0xE8],
        ));

        let (tx, rx) = mpsc::sync_channel(64);
        let proto = crate::photon::message::Proto::V18;
        let reader = io::BufReader::new(bytes.as_slice());
        read_ws_from(11, test_addr(), reader, proto, &tx, Instant::now());
        drop(tx);
        let events: Vec<Input> = rx.into_iter().collect();
        assert_eq!(events.len(), 5);
        assert!(matches!(
            &events[0],
            Input::TcpFrame(11, _, 0, true, msg) if msg == b"first"
        ));
        assert!(matches!(
            &events[1],
            Input::Write(11, _, data) if data == &ws::frame(ws::OP_PONG, b"hi")
        ));
        assert!(matches!(
            &events[2],
            Input::TcpFrame(11, _, 0, true, msg) if msg == b"second"
        ));
        assert!(matches!(
            &events[3],
            Input::Write(11, _, data) if data == &ws::frame(ws::OP_CLOSE, &[0x03, 0xE8])
        ));
        assert!(matches!(&events[4], Input::TcpClosed(11, _)));
    }

    #[test]
    fn read_ws_from_handles_split_chunked_reads() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&encode_masked_ws_frame(
            false,
            ws::OP_BINARY,
            [0x31, 0x41, 0x59, 0x26],
            b"chunked-",
        ));
        bytes.extend_from_slice(&encode_masked_ws_frame(
            true,
            0,
            [0x53, 0x58, 0x97, 0x93],
            b"payload",
        ));
        bytes.extend_from_slice(&encode_masked_ws_frame(
            true,
            ws::OP_BINARY,
            [0x23, 0x84, 0x62, 0x64],
            b"tail",
        ));

        let reader = ChunkedReader {
            data: &bytes,
            pos: 0,
            chunk: 1,
        };
        let (tx, rx) = mpsc::sync_channel(64);
        let proto = crate::photon::message::Proto::V18;
        read_ws_from(
            13,
            test_addr(),
            io::BufReader::new(reader),
            proto,
            &tx,
            Instant::now(),
        );
        drop(tx);
        let events: Vec<Input> = rx.into_iter().collect();
        assert_eq!(events.len(), 3);
        assert!(matches!(
            &events[0],
            Input::TcpFrame(13, _, 0, true, msg) if msg == b"chunked-payload"
        ));
        assert!(matches!(
            &events[1],
            Input::TcpFrame(13, _, 0, true, msg) if msg == b"tail"
        ));
        assert!(matches!(&events[2], Input::TcpClosed(13, _)));
    }

    #[test]
    fn read_ws_from_handles_clean_eof() {
        let (tx, rx) = mpsc::sync_channel(64);
        let proto = crate::photon::message::Proto::V18;
        read_ws_from(
            15,
            test_addr(),
            io::BufReader::new(&[][..]),
            proto,
            &tx,
            Instant::now(),
        );
        drop(tx);
        let events: Vec<Input> = rx.into_iter().collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Input::TcpClosed(15, _)));
    }
}
