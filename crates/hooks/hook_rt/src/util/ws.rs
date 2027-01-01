//! WebSocket (RFC 6455) for the servers the stand-ins run: the handshake's accept key and
//! the framing. Client frames are masked, the server's aren't. Photon's WebSocket
//! transport (photon/ws.rs) and Unity's Wire (ugs/wire.rs) speak their own protocols
//! inside these frames.

use std::io::{self, Read, Write};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError};
use std::time::{Duration, Instant};

/// Text frames (Wire's).
pub const OP_TEXT: u8 = 1;
/// Binary frames.
pub const OP_BINARY: u8 = 2;
/// Connection close control frame.
pub const OP_CLOSE: u8 = 8;
/// Ping control frame.
pub const OP_PING: u8 = 9;
/// Pong control frame.
pub const OP_PONG: u8 = 10;

/// RFC 6455 section 1.3's GUID, appended to the client's key.
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// RFC 6455 section 4.2.2: the server's Sec-WebSocket-Accept for the client's key.
pub fn accept_key(key: &str) -> String {
    crate::util::encoding::base64(&crate::util::crypto::sha1(
        format!("{}{GUID}", key.trim()).as_bytes(),
    ))
}

/// A server frame (unmasked), FIN set.
pub fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => out.push(n as u8),
        n if n <= 0xffff => {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

/// One complete frame at the start of `buf`: (fin, opcode, unmasked payload, bytes used).
/// None while it isn't all there (or its length can't be one).
pub fn parse_frame(buf: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    let (&b0, &b1) = (buf.first()?, buf.get(1)?);
    let fin = b0 & 0x80 != 0;
    let opcode = b0 & 0x0f;
    let masked = b1 & 0x80 != 0;
    let mut len = (b1 & 0x7f) as u64;
    let mut at: usize = 2;
    if len == 126 {
        let len_bytes: [u8; 2] = buf.get(2..4)?.try_into().ok()?;
        len = u16::from_be_bytes(len_bytes) as u64;
        at = 4;
    } else if len == 127 {
        let len_bytes: [u8; 8] = buf.get(2..10)?.try_into().ok()?;
        len = u64::from_be_bytes(len_bytes);
        at = 10;
    }
    let mask = if masked {
        let mask_end = at.checked_add(4)?;
        let m: [u8; 4] = buf.get(at..mask_end)?.try_into().ok()?;
        at = mask_end;
        Some(m)
    } else {
        None
    };
    let end = at.checked_add(usize::try_from(len).ok()?)?;
    let mut payload = buf.get(at..end)?.to_vec();
    if let Some(m) = mask {
        unmask(&mut payload, m);
    }
    Some((fin, opcode, payload, end))
}

/// Reads one frame from a stream: (fin, opcode, unmasked payload). A frame longer than
/// `max` is an error before anything is allocated for it.
pub fn read_frame(s: &mut impl Read, max: usize) -> io::Result<(bool, u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h)?;
    let (fin, opcode, masked) = (h[0] & 0x80 != 0, h[0] & 0x0F, h[1] & 0x80 != 0);
    let len = match h[1] & 0x7F {
        126 => {
            let mut b = [0u8; 2];
            s.read_exact(&mut b)?;
            u16::from_be_bytes(b) as u64
        }
        127 => {
            let mut b = [0u8; 8];
            s.read_exact(&mut b)?;
            u64::from_be_bytes(b)
        }
        n => n as u64,
    };
    if len > max as u64 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too big"));
    }
    let mut mask = [0u8; 4];
    if masked {
        s.read_exact(&mut mask)?;
    }
    let mut payload = vec![0u8; len as usize];
    s.read_exact(&mut payload)?;
    if masked {
        unmask(&mut payload, mask);
    }
    Ok((fin, opcode, payload))
}

/// Builds an RFC 6455 `HTTP/1.1 101 Switching Protocols` response from `req`.
///
/// When `echo_subprotocol` is `true` and `Sec-WebSocket-Protocol` is present, echoes
/// the first non-empty token that contains no `\r` or `\n`.
pub fn handshake_response(
    req: &crate::util::http::Request,
    echo_subprotocol: bool,
) -> Option<String> {
    let key = req.header("sec-websocket-key")?;
    let accept = accept_key(key);
    let proto_hdr = if echo_subprotocol {
        req.header("sec-websocket-protocol")
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|p| !p.is_empty() && !p.contains(['\r', '\n']))
            .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    Some(format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\
         {proto_hdr}\r\n"
    ))
}

/// Writes a single unmasked text frame and flushes `stream`. Returns `false` on I/O error.
pub fn write_text_frame<S: Write>(stream: &mut S, text: &str) -> bool {
    stream.write_all(&frame(OP_TEXT, text.as_bytes())).is_ok() && stream.flush().is_ok()
}

/// Result returned by the `on_message` callback of [`serve_frames`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameAction {
    /// Continue serving the WebSocket connection.
    Continue,
    /// Stop serving the connection cleanly (caller handles any final close/ack frame).
    Stop,
}

fn drain_outgoing<S: Write, Out>(
    stream: &mut S,
    rx: &Receiver<Out>,
    write_out: &mut impl FnMut(&mut S, Out) -> bool,
) -> bool {
    loop {
        match rx.try_recv() {
            Ok(msg) => {
                if !write_out(stream, msg) {
                    return false;
                }
            }
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

fn send_close<S: Write>(stream: &mut S, code: Option<u16>) {
    let payload = code.map(u16::to_be_bytes);
    let bytes: &[u8] = payload.as_ref().map_or(&[], <[u8; 2]>::as_slice);
    let _ = stream.write_all(&frame(OP_CLOSE, bytes));
    let _ = stream.flush();
}

/// Keepalive and optional silence-timeout configuration for [`serve_frames_with_keepalive`].
#[derive(Clone, Copy, Debug)]
pub struct KeepaliveConfig {
    /// Interval between invocations of the `on_keepalive` callback.
    pub interval: Duration,
    /// Optional maximum duration without any received data before disconnecting.
    pub max_silence: Option<Duration>,
}

/// Runs an RFC 6455 server frame loop until close, error, or [`FrameAction::Stop`].
///
/// Owns outgoing queue draining via `write_out`, `OP_PING`/`OP_PONG`/`OP_CLOSE` handling,
/// fragmentation reassembly (closing with `1002` on orphan continuation or interleaved data
/// frames), `1009` close
/// with `flush()` on oversize messages or read buffers (`> max_msg_bytes`), and
/// `WouldBlock`/`TimedOut`/`Interrupted` read retries.
pub fn serve_frames<S, Out, W, M>(
    stream: &mut S,
    initial: Vec<u8>,
    rx: &Receiver<Out>,
    max_msg_bytes: usize,
    write_out: W,
    on_message: M,
) where
    S: Read + Write,
    W: FnMut(&mut S, Out) -> bool,
    M: FnMut(&mut S, u8, &[u8]) -> FrameAction,
{
    serve_frames_with_keepalive(
        stream,
        initial,
        rx,
        max_msg_bytes,
        None,
        write_out,
        on_message,
        |_| FrameAction::Continue,
    );
}

/// Runs an RFC 6455 server frame loop with periodic keepalive callbacks and an optional
/// max-silence disconnect timeout.
///
/// Shares all framing, RFC 6455 125-byte `OP_PING` rejection (`1002`), fragmentation
/// reassembly, `1009` oversize protection, and `drain_outgoing` semantics with
/// [`serve_frames`].
///
/// `on_keepalive` is invoked whenever `keepalive.interval` elapses since the previous
/// tick (or loop start). Returning [`FrameAction::Stop`] terminates the loop cleanly.
/// When `keepalive.max_silence` is `Some(limit)`, the loop returns once no bytes have
/// been received for at least `limit`.
#[expect(
    clippy::too_many_arguments,
    reason = "shares frame loop with optional keepalive callback without breaking serve_frames"
)]
pub fn serve_frames_with_keepalive<S, Out, W, M, K>(
    stream: &mut S,
    initial: Vec<u8>,
    rx: &Receiver<Out>,
    max_msg_bytes: usize,
    keepalive: Option<KeepaliveConfig>,
    mut write_out: W,
    mut on_message: M,
    mut on_keepalive: K,
) where
    S: Read + Write,
    W: FnMut(&mut S, Out) -> bool,
    M: FnMut(&mut S, u8, &[u8]) -> FrameAction,
    K: FnMut(&mut S) -> FrameAction,
{
    let mut read_buf = initial;
    let mut frag_op: u8 = 0;
    let mut frag_buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut last_keepalive = Instant::now();
    let mut last_recv = Instant::now();
    let mut fast_would_block = 0u32;

    loop {
        if !drain_outgoing(stream, rx, &mut write_out) {
            break;
        }

        let mut cursor = 0;
        while let Some((fin, opcode, payload, consumed)) =
            read_buf.get(cursor..).and_then(parse_frame)
        {
            last_recv = Instant::now();
            cursor += consumed;
            match opcode {
                OP_CLOSE => {
                    send_close(stream, None);
                    return;
                }
                OP_PING => {
                    if payload.len() > 125 {
                        send_close(stream, Some(1002));
                        return;
                    }
                    if stream.write_all(&frame(OP_PONG, &payload)).is_err()
                        || stream.flush().is_err()
                    {
                        return;
                    }
                }
                OP_PONG => {}
                0 | OP_TEXT | OP_BINARY => {
                    if (opcode == 0 && frag_op == 0) || (opcode != 0 && frag_op != 0) {
                        send_close(stream, Some(1002));
                        return;
                    }
                    if fin && opcode != 0 {
                        if payload.len() > max_msg_bytes {
                            send_close(stream, Some(1009));
                            return;
                        }
                        if on_message(stream, opcode, &payload) == FrameAction::Stop {
                            return;
                        }
                        continue;
                    }
                    let effective_op = if opcode == 0 { frag_op } else { opcode };
                    if opcode != 0 {
                        frag_op = opcode;
                        frag_buf.clear();
                    }
                    if frag_buf.len().saturating_add(payload.len()) > max_msg_bytes {
                        send_close(stream, Some(1009));
                        return;
                    }
                    frag_buf.extend_from_slice(&payload);
                    if fin {
                        let action = on_message(stream, effective_op, &frag_buf);
                        frag_buf.clear();
                        frag_op = 0;
                        if action == FrameAction::Stop {
                            return;
                        }
                    }
                }
                _ => {
                    send_close(stream, Some(1002));
                    return;
                }
            }
        }
        if cursor == read_buf.len() {
            read_buf.clear();
        } else if cursor > 0 {
            read_buf.drain(..cursor);
        }

        if !drain_outgoing(stream, rx, &mut write_out) {
            break;
        }

        if let Some(cfg) = keepalive {
            if let Some(limit) = cfg.max_silence
                && last_recv.elapsed() >= limit
            {
                break;
            }
            if last_keepalive.elapsed() >= cfg.interval {
                if on_keepalive(stream) == FrameAction::Stop {
                    return;
                }
                last_keepalive = Instant::now();
            }
        }

        let read_started = Instant::now();
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                fast_would_block = 0;
                last_recv = Instant::now();
                if read_buf.len().saturating_add(n) > max_msg_bytes.saturating_add(14) {
                    send_close(stream, Some(1009));
                    return;
                }
                if let Some(bytes) = chunk.get(..n) {
                    read_buf.extend_from_slice(bytes);
                }
            }
            Err(e) => match e.kind() {
                io::ErrorKind::WouldBlock => {
                    if read_started.elapsed() < Duration::from_millis(1) {
                        fast_would_block = fast_would_block.saturating_add(1);
                    } else {
                        fast_would_block = 0;
                    }
                    if fast_would_block >= 4 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                io::ErrorKind::TimedOut | io::ErrorKind::Interrupted => fast_would_block = 0,
                _ => break,
            },
        }
    }
}

fn unmask(payload: &mut [u8], mask: [u8; 4]) {
    let mask64 = u64::from_ne_bytes([
        mask[0], mask[1], mask[2], mask[3], mask[0], mask[1], mask[2], mask[3],
    ]);
    let (chunks, rem) = payload.as_chunks_mut::<8>();
    for chunk in chunks {
        *chunk = (u64::from_ne_bytes(*chunk) ^ mask64).to_ne_bytes();
    }
    for (i, b) in rem.iter_mut().enumerate() {
        if let Some(&m) = mask.get(i & 3) {
            *b ^= m;
        }
    }
}

/// In-memory duplex stream mock for unit-testing WebSocket handlers.
#[doc(hidden)]
pub struct DuplexMock {
    pub read_buf: io::Cursor<Vec<u8>>,
    pub written: Vec<u8>,
}

/// Tuple returned when registering a WebSocket connection in [`WsSocketRegistry`].
pub type WsSocketReg<M = String> = (u64, SyncSender<M>, Receiver<M>);

type SocketMap<M> = std::collections::HashMap<u64, SyncSender<M>>;

/// Bounded registry of active WebSocket outbound senders shared by BaaS stand-in hubs.
pub struct WsSocketRegistry<M = String> {
    name: &'static str,
    max_sockets: usize,
    queue_cap: usize,
    next_id: std::sync::atomic::AtomicU64,
    sockets: peerparty_core::sync::traced::Mutex<SocketMap<M>>,
}

impl<M> WsSocketRegistry<M> {
    /// Creates a new registry enforcing `max_sockets` concurrent senders and `queue_cap`
    /// buffered outbound messages per socket.
    pub fn new(name: &'static str, max_sockets: usize, queue_cap: usize) -> Self {
        Self {
            name,
            max_sockets,
            queue_cap,
            next_id: std::sync::atomic::AtomicU64::new(1),
            sockets: peerparty_core::sync::traced::Mutex::new(name, SocketMap::new()),
        }
    }

    fn lock(
        &self,
    ) -> crate::sys::lock_order::OrderedGuard<
        peerparty_core::sync::traced::MutexGuard<'_, SocketMap<M>>,
    > {
        crate::sys::lock_order::lock_ordered(
            &self.sockets,
            crate::sys::lock_order::LockLevel::SdkState,
            self.name,
        )
    }

    /// Registers a new outbound channel sender if under `max_sockets`.
    pub fn register(&self) -> Option<WsSocketReg<M>> {
        let conn_id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::sync_channel::<M>(self.queue_cap);
        let mut st = self.lock();
        if st.len() >= self.max_sockets {
            return None;
        }
        st.insert(conn_id, tx.clone());
        Some((conn_id, tx, rx))
    }

    /// Removes a previously registered connection sender.
    pub fn remove(&self, conn_id: u64) {
        self.lock().remove(&conn_id);
    }

    /// Inserts a test sender directly under `conn_id`.
    #[cfg(any(test, feature = "test-util"))]
    pub fn insert_test_socket(&self, conn_id: u64, tx: SyncSender<M>) {
        self.lock().insert(conn_id, tx);
    }

    /// Removes and returns the test sender registered under `conn_id`.
    #[cfg(any(test, feature = "test-util"))]
    pub fn take_test_socket(&self, conn_id: u64) -> Option<SyncSender<M>> {
        self.lock().remove(&conn_id)
    }
}

impl<M: for<'a> From<&'a str> + Clone> WsSocketRegistry<M> {
    /// Broadcasts `text` to all registered sockets outside the lock, pruning disconnected
    /// receivers and returning the number of sends dropped due to full outbound queues.
    pub fn broadcast_pruning_counting_full(&self, text: &str) -> usize {
        let txs: Vec<_> = self
            .lock()
            .iter()
            .map(|(id, tx)| (*id, tx.clone()))
            .collect();
        let (payload, mut stalled, mut full) = (M::from(text), Vec::new(), 0);
        for (id, tx) in txs {
            match tx.try_send(payload.clone()) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => full += 1,
                Err(TrySendError::Disconnected(_)) => stalled.push(id),
            }
        }
        if !stalled.is_empty() {
            let mut st = self.lock();
            for id in stalled {
                st.remove(&id);
            }
        }
        full
    }

    /// Broadcasts `text` to all registered sockets, pruning any disconnected receivers.
    pub fn broadcast_pruning(&self, text: &str) {
        self.broadcast_pruning_counting_full(text);
    }

    /// Broadcasts `text` to all registered sockets, returning the number of full drops.
    pub fn broadcast_counting_full(&self, text: &str) -> usize {
        let payload = M::from(text);
        self.lock()
            .values()
            .filter(|tx| matches!(tx.try_send(payload.clone()), Err(TrySendError::Full(_))))
            .count()
    }
}

impl Read for DuplexMock {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_buf.read(buf)
    }
}

impl Write for DuplexMock {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_key_matches_rfc_6455() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        assert_eq!(
            accept_key(" dGhlIHNhbXBsZSBub25jZQ== "),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn frames_round_trip_with_masks_and_long_lengths() {
        // RFC 6455 section 5.7: a masked "Hello".
        let masked = [
            0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
        ];
        let (fin, op, p, used) = parse_frame(&masked).unwrap();
        assert!(fin && op == OP_TEXT && p == b"Hello" && used == masked.len());
        assert!(
            parse_frame(&masked[..6]).is_none(),
            "incomplete frames wait"
        );
        assert_eq!(
            read_frame(&mut io::Cursor::new(masked), 5).unwrap().2,
            b"Hello"
        );
        for n in [0usize, 125, 126, 300, 65535, 70000] {
            let data = vec![7u8; n];
            let f = frame(OP_BINARY, &data);
            let (_, op, p, used) = parse_frame(&f).unwrap();
            assert_eq!((op, p.len(), used), (OP_BINARY, n, f.len()));
            let (fin, op, got) = read_frame(&mut io::Cursor::new(f), 70000).unwrap();
            assert!(fin && op == OP_BINARY && got == data);
        }
    }

    #[test]
    fn huge_lengths_are_refused_without_allocating() {
        // A 64-bit length near the largest number: not a frame anything waits for.
        let mut f = vec![0x82, 0x7f];
        f.extend_from_slice(&u64::MAX.to_be_bytes());
        assert!(read_frame(&mut io::Cursor::new(f.clone()), 1 << 20).is_err());
        assert!(parse_frame(&f).is_none());
        let mut f = vec![0x82, 0xff];
        f.extend_from_slice(&(usize::MAX as u64 - 2).to_be_bytes());
        f.extend_from_slice(&[1, 2, 3, 4]);
        assert!(
            parse_frame(&f).is_none(),
            "the length plus the header overflows"
        );
    }

    #[test]
    fn handshake_response_handles_missing_key_and_subprotocol() {
        let missing = crate::util::http::Request {
            method: "GET".into(),
            path: "/ws".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert!(handshake_response(&missing, false).is_none());

        let req = crate::util::http::Request {
            method: "GET".into(),
            path: "/ws".into(),
            headers: vec![
                (
                    "Sec-WebSocket-Key".into(),
                    "dGhlIHNhbXBsZSBub25jZQ==".into(),
                ),
                ("Sec-WebSocket-Protocol".into(), "binary, json".into()),
            ],
            body: Vec::new(),
        };
        let plain = handshake_response(&req, false).unwrap();
        assert!(plain.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        assert!(plain.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
        assert!(!plain.contains("Sec-WebSocket-Protocol"));
        assert!(plain.ends_with("\r\n\r\n"));

        let echoed = handshake_response(&req, true).unwrap();
        assert!(echoed.contains("Sec-WebSocket-Protocol: binary\r\n"));
        assert!(echoed.ends_with("\r\n\r\n"));
    }

    #[test]
    fn serve_frames_rejects_orphan_continuation_with_1002() {
        let (_tx, rx) = std::sync::mpsc::channel::<String>();
        let mut stream = DuplexMock {
            read_buf: io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        let orphan = frame(0, b"stray");
        serve_frames(
            &mut stream,
            orphan,
            &rx,
            1024,
            |s, text| write_text_frame(s, &text),
            |_, _, _| FrameAction::Continue,
        );
        let (fin, op, payload, _) = parse_frame(&stream.written).unwrap();
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    #[test]
    fn serve_frames_rejects_interleaved_data_frame_with_1002() {
        let (_tx, rx) = std::sync::mpsc::channel::<String>();
        let mut stream = DuplexMock {
            read_buf: io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        let mut pending = vec![OP_TEXT, 3]; // FIN=0, OP_TEXT
        pending.extend_from_slice(b"abc");
        pending.extend_from_slice(&frame(OP_BINARY, b"interleaved"));
        serve_frames(
            &mut stream,
            pending,
            &rx,
            1024,
            |s, text| write_text_frame(s, &text),
            |_, _, _| FrameAction::Continue,
        );
        let (fin, op, payload, _) = parse_frame(&stream.written).unwrap();
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    #[test]
    fn serve_frames_closes_with_1009_on_oversize_read_and_message() {
        let (_tx, rx) = std::sync::mpsc::channel::<String>();

        let mut stream_read = DuplexMock {
            read_buf: io::Cursor::new(vec![b'a'; 64]),
            written: Vec::new(),
        };
        serve_frames(
            &mut stream_read,
            Vec::new(),
            &rx,
            32,
            |s, text| write_text_frame(s, &text),
            |_, _, _| FrameAction::Continue,
        );
        let (fin, op, payload, _) = parse_frame(&stream_read.written).unwrap();
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1009u16.to_be_bytes());

        let mut stream_msg = DuplexMock {
            read_buf: io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        let big = frame(OP_TEXT, &[b'x'; 40]);
        serve_frames(
            &mut stream_msg,
            big,
            &rx,
            32,
            |s, text| write_text_frame(s, &text),
            |_, _, _| FrameAction::Continue,
        );
        let (fin2, op2, payload2, _) = parse_frame(&stream_msg.written).unwrap();
        assert!(fin2);
        assert_eq!(op2, OP_CLOSE);
        assert_eq!(payload2, 1009u16.to_be_bytes());
    }

    #[test]
    fn serve_frames_rejects_oversize_ping_with_1002() {
        let (_tx, rx) = std::sync::mpsc::channel::<String>();
        let mut stream = DuplexMock {
            read_buf: io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        let oversized_ping = frame(OP_PING, &[b'p'; 126]);
        serve_frames(
            &mut stream,
            oversized_ping,
            &rx,
            256,
            |s, text| write_text_frame(s, &text),
            |_, _, _| FrameAction::Continue,
        );
        let (fin, op, payload, _) =
            parse_frame(&stream.written).expect("close frame written for oversize ping");
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    struct IdleMock {
        written: Vec<u8>,
    }

    impl Read for IdleMock {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            std::thread::sleep(Duration::from_millis(2));
            Err(io::Error::new(io::ErrorKind::WouldBlock, "idle"))
        }
    }

    impl Write for IdleMock {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn serve_frames_with_keepalive_fires_callback_and_stops() {
        let (_tx, rx) = std::sync::mpsc::channel::<()>();
        let mut stream = IdleMock {
            written: Vec::new(),
        };
        let mut ticks = 0usize;
        let start = Instant::now();
        serve_frames_with_keepalive(
            &mut stream,
            Vec::new(),
            &rx,
            256,
            Some(KeepaliveConfig {
                interval: Duration::from_millis(10),
                max_silence: None,
            }),
            |_, ()| true,
            |_, _, _| FrameAction::Continue,
            |s| {
                ticks += 1;
                let _ = s.write_all(&frame(OP_PING, b"ka"));
                let _ = s.flush();
                if ticks >= 2 {
                    FrameAction::Stop
                } else {
                    FrameAction::Continue
                }
            },
        );
        assert_eq!(ticks, 2);
        assert!(start.elapsed() < Duration::from_secs(2));
        let (fin, op, payload, _) = parse_frame(&stream.written).expect("keepalive ping written");
        assert!(fin);
        assert_eq!(op, OP_PING);
        assert_eq!(payload, b"ka");
    }

    #[test]
    fn serve_frames_with_keepalive_disconnects_on_max_silence() {
        let (_tx, rx) = std::sync::mpsc::channel::<()>();
        let mut stream = IdleMock {
            written: Vec::new(),
        };
        let mut ticks = 0usize;
        let start = Instant::now();
        serve_frames_with_keepalive(
            &mut stream,
            Vec::new(),
            &rx,
            256,
            Some(KeepaliveConfig {
                interval: Duration::from_secs(60),
                max_silence: Some(Duration::from_millis(25)),
            }),
            |_, ()| true,
            |_, _, _| FrameAction::Continue,
            |_| {
                ticks += 1;
                FrameAction::Continue
            },
        );
        assert_eq!(ticks, 0);
        assert!(start.elapsed() >= Duration::from_millis(20));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(stream.written.is_empty());
    }

    #[test]
    fn unmask_matches_byte_loop_across_lengths_alignments_and_masks() {
        fn unmask_ref(payload: &mut [u8], mask: [u8; 4]) {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }

        let masks = [
            [0x00, 0x00, 0x00, 0x00],
            [0xff, 0xff, 0xff, 0xff],
            [0x37, 0xfa, 0x21, 0x3d],
            [0x12, 0x34, 0x56, 0x78],
        ];
        let lengths = [0usize, 1, 2, 3, 4, 7, 8, 9, 15, 16, 4096];

        for mask in masks {
            for len in lengths {
                let original: Vec<u8> = (0..len).map(|i| ((i * 31 + 17) & 0xff) as u8).collect();
                let mut got = original.clone();
                let mut expected = original.clone();

                unmask(&mut got, mask);
                unmask_ref(&mut expected, mask);
                assert_eq!(got, expected, "parity failed for len={len}, mask={mask:?}");

                if mask == [0x00; 4] {
                    assert_eq!(got, original, "zero mask must be identity for len={len}");
                }
                if mask == [0xff; 4] {
                    let inverted: Vec<u8> = original.iter().map(|b| !b).collect();
                    assert_eq!(got, inverted, "0xff mask must invert for len={len}");
                }

                // Double-unmask identity
                unmask(&mut got, mask);
                assert_eq!(
                    got, original,
                    "double unmask must restore original for len={len}, mask={mask:?}"
                );
            }
        }

        // Unaligned sub-slice starts: &mut buf[1..] and &mut buf[3..]
        let mask = [0xab, 0xcd, 0xef, 0x01];
        for offset in [1usize, 3] {
            for len in [0usize, 1, 4, 7, 8, 9, 15, 16, 65] {
                let base: Vec<u8> = (0..(len + offset))
                    .map(|i| ((i * 53 + 7) & 0xff) as u8)
                    .collect();
                let mut got = base.clone();
                let mut expected = base.clone();

                unmask(&mut got[offset..], mask);
                unmask_ref(&mut expected[offset..], mask);
                assert_eq!(
                    got, expected,
                    "unaligned parity failed for offset={offset}, len={len}"
                );

                unmask(&mut got[offset..], mask);
                assert_eq!(
                    got, base,
                    "unaligned double unmask failed for offset={offset}, len={len}"
                );
            }
        }
    }

    #[test]
    fn parse_frame_rejects_truncated_headers_and_masks() {
        assert!(parse_frame(&[]).is_none());
        assert!(parse_frame(&[0x81]).is_none());
        // 16-bit extended length (126) truncated at 3 bytes.
        assert!(parse_frame(&[0x82, 126, 0x01]).is_none());
        // 64-bit extended length (127) truncated at 9 bytes.
        assert!(parse_frame(&[0x82, 127, 0, 0, 0, 0, 0, 0, 0]).is_none());
        // Masked frame missing full 4-byte mask.
        assert!(parse_frame(&[0x81, 0x80, 1, 2, 3]).is_none());
        // Masked empty frame with full 4-byte mask succeeds.
        assert_eq!(
            parse_frame(&[0x81, 0x80, 1, 2, 3, 4]),
            Some((true, OP_TEXT, Vec::new(), 6))
        );
        // Non-FIN frame reports fin=false.
        assert_eq!(
            parse_frame(&[OP_TEXT, 2, b'h', b'i']),
            Some((false, OP_TEXT, b"hi".to_vec(), 4))
        );
    }

    #[test]
    fn serve_frames_reassembles_fragments_with_interleaved_ping_and_rejects_bad_opcode() {
        let (_tx, rx) = std::sync::mpsc::channel::<()>();
        let mut wire = Vec::new();
        // Fragment 1: FIN=0, OP_TEXT, "foo"
        wire.extend_from_slice(&[OP_TEXT, 3]);
        wire.extend_from_slice(b"foo");
        // Interleaved control frame: PING "p1"
        wire.extend_from_slice(&frame(OP_PING, b"p1"));
        // Fragment 2: FIN=0, continuation (0), "bar"
        wire.extend_from_slice(&[0x00, 3]);
        wire.extend_from_slice(b"bar");
        // Fragment 3: FIN=1, continuation (0), "ws"
        wire.extend_from_slice(&frame(0, b"ws"));

        let mut stream = DuplexMock {
            read_buf: io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        let mut received = Vec::new();
        serve_frames(
            &mut stream,
            wire,
            &rx,
            1024,
            |_, ()| true,
            |_, op, payload| {
                received.push((op, payload.to_vec()));
                FrameAction::Continue
            },
        );
        assert_eq!(received, vec![(OP_TEXT, b"foobarws".to_vec())]);
        let (fin, op, payload, _) = parse_frame(&stream.written).expect("pong frame");
        assert!(fin);
        assert_eq!(op, OP_PONG);
        assert_eq!(payload, b"p1");

        // Unknown reserved opcode (3) closes with 1002.
        let mut bad_stream = DuplexMock {
            read_buf: io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        serve_frames(
            &mut bad_stream,
            frame(3, b"bad"),
            &rx,
            1024,
            |_, ()| true,
            |_, _, _| FrameAction::Continue,
        );
        let (fin, op, payload, _) = parse_frame(&bad_stream.written).expect("close 1002");
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    #[test]
    fn handshake_response_blocks_subprotocol_crlf_injection() {
        let req = crate::util::http::Request {
            method: "GET".into(),
            path: "/ws".into(),
            headers: vec![
                (
                    "Sec-WebSocket-Key".into(),
                    "dGhlIHNhbXBsZSBub25jZQ==".into(),
                ),
                (
                    "Sec-WebSocket-Protocol".into(),
                    "bad\r\nInjected: yes, valid".into(),
                ),
            ],
            body: Vec::new(),
        };
        let resp = handshake_response(&req, true).expect("handshake");
        assert!(!resp.contains("Injected:"));
        assert!(!resp.contains("Sec-WebSocket-Protocol"));
    }
}
