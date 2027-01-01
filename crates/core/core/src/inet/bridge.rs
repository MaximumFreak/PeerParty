//! Direct in-process bridge between an internet tunnel session and our local mesh:
//! stream bytes flow through an in-memory pipe (`PipeWriter` -> `PipeReader`) and
//! `DirectWriter` -> `Session::stream`, and unreliable datagrams flow directly between
//! `mesh::Conn` and `SessionTx::send_dgram` / `Host::tunnel_dgram` with zero loopback
//! sockets and zero extra relay threads per peer. The first frame (the Hello) is still
//! rewritten on the way (`peer_hello` / `HelloRewriter`) so the wire protocol and
//! security checks stay identical.

use std::collections::VecDeque;
use std::io::{IoSlice, Read, Write};
use std::sync::Weak;

use super::*;

const WRITE_CHUNK: usize = 64 * 1024;

/// The peer's side of a tunnel's mesh connection: its Hello must be from `expect`; its
/// UDP port becomes our non-zero marker (when the peer advertised UDP), and its name the
/// cleaned-up one (for a public player, the one its signed handshake gave).
pub(super) fn peer_hello(
    filter: &mut HelloRewriter,
    data: &[u8],
    expect: PeerId,
    relay: u16,
    name: Option<&str>,
) -> Result<Option<Vec<u8>>, crate::hello::HelloError> {
    filter.edit(data, &mut |id, n, udp| {
        if id != expect {
            return Err(crate::hello::HelloError::Rejected(format!(
                "the tunnel's hello is from {id}, not {expect}"
            )));
        }
        *n = match name {
            Some(name) => name.to_string(),
            None => public::sanitize_name(n),
        };
        if *udp != 0 {
            *udp = relay;
        }
        Ok(())
    })
}

/// Allocates a synthetic loopback `SocketAddr` in `127.128.0.0/9` with a non-zero port.
/// Never collides with real OS loopback sockets on `127.0.0.1`.
fn next_direct_addr() -> SocketAddr {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let port = (n % 65535) as u16 + 1;
    let q = n / 65535;
    let ip = Ipv4Addr::new(
        127,
        128 + ((q >> 16) & 0x7f) as u8,
        ((q >> 8) & 0xff) as u8,
        (q & 0xff) as u8,
    );
    SocketAddr::from((ip, port))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PushError {
    Full,
    Closed,
}

#[derive(Default)]
struct PipeState {
    buf: VecDeque<u8>,
    write_closed: bool,
    read_closed: bool,
}

pub(super) struct PipeHalf {
    state: Mutex<PipeState>,
    wake_read: Condvar,
}

impl PipeHalf {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PipeState::default()),
            wake_read: Condvar::new(),
        })
    }

    fn push_slice(&self, data: &[u8], max_bytes: usize) -> Result<(), PushError> {
        if data.is_empty() {
            return Ok(());
        }
        let mut s = self.state.lock();
        if s.write_closed || s.read_closed {
            return Err(PushError::Closed);
        }
        if s.buf.len().saturating_add(data.len()) > max_bytes {
            return Err(PushError::Full);
        }
        let was_empty = s.buf.is_empty();
        s.buf.extend(data);
        drop(s);
        if was_empty {
            self.wake_read.notify_one();
        }
        Ok(())
    }

    /// Graceful write-side EOF: already-buffered bytes remain readable before EOF.
    fn close_write(&self) {
        let mut s = self.state.lock();
        if !s.write_closed {
            s.write_closed = true;
            drop(s);
            self.wake_read.notify_all();
        }
    }

    /// Hard close: drops unread bytes and immediately wakes any blocked reader with EOF.
    fn close_both(&self) {
        let mut s = self.state.lock();
        s.write_closed = true;
        s.read_closed = true;
        s.buf.clear();
        drop(s);
        self.wake_read.notify_all();
    }

    fn close_read(&self) {
        let mut s = self.state.lock();
        s.read_closed = true;
        s.buf.clear();
        drop(s);
        self.wake_read.notify_all();
    }
}

pub(super) struct PipeWriter {
    pub(super) half: Arc<PipeHalf>,
}

impl PipeWriter {
    pub(super) fn push_slice(&self, data: &[u8], max_bytes: usize) -> Result<(), PushError> {
        self.half.push_slice(data, max_bytes)
    }

    pub(super) fn close_write(&self) {
        self.half.close_write();
    }

    pub(super) fn close_both(&self) {
        self.half.close_both();
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        self.half.close_write();
    }
}

/// Read end of the in-process tunnel pipe, consumed by `mesh`'s handshake and reader thread.
pub struct PipeReader {
    pub(super) half: Arc<PipeHalf>,
    pub(super) read_timeout: Option<Duration>,
}

impl PipeReader {
    /// Sets the timeout for subsequent `read` calls.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        self.read_timeout = timeout;
    }

    /// Closes the read side and drops any buffered unread bytes.
    pub fn close(&self) {
        self.half.close_read();
    }
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let deadline = self.read_timeout.map(|d| Instant::now() + d);
        let mut s = self.half.state.lock();
        loop {
            if !s.buf.is_empty() {
                let n = s.buf.len().min(buf.len());
                let (a, b) = s.buf.as_slices();
                if let (Some(dst), Some(src)) = (buf.get_mut(..n), a.get(..n)) {
                    dst.copy_from_slice(src);
                } else {
                    if let Some(dst) = buf.get_mut(..a.len()) {
                        dst.copy_from_slice(a);
                    }
                    let rem = n.saturating_sub(a.len());
                    if let (Some(dst), Some(src)) = (buf.get_mut(a.len()..n), b.get(..rem)) {
                        dst.copy_from_slice(src);
                    }
                }
                s.buf.drain(..n);
                return Ok(n);
            }
            if s.write_closed || s.read_closed {
                return Ok(0);
            }
            match deadline {
                None => s = self.half.wake_read.wait(s),
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
                    }
                    s = self
                        .half
                        .wake_read
                        .wait_timeout(s, dl.saturating_duration_since(now))
                        .0;
                }
            }
        }
    }
}

impl Drop for PipeReader {
    fn drop(&mut self) {
        self.half.close_read();
    }
}

/// Shared shutdown handle held by `mesh::Conn` and `DirectTunnel`. Dropping the last
/// reference or calling `shutdown()` closes the incoming pipe and marks the tunnel EOF
/// so `tick_sessions` drains in-flight stream bytes (up to `FINISH_FOR`) before closing.
pub struct DirectControl {
    in_pipe: Arc<PipeHalf>,
    closed: Arc<AtomicBool>,
    eof: Arc<AtomicBool>,
}

impl DirectControl {
    /// Closes the incoming pipe and marks the tunnel as EOF for graceful draining.
    pub fn shutdown(&self) {
        self.in_pipe.close_both();
        if !self.closed.load(Ordering::Relaxed) {
            self.eof.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for DirectControl {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Write end of the in-process tunnel, feeding bytes directly from `mesh` into the
/// session's reliable `Stream` with `stream::MAX_QUEUED` backpressure.
/// Holds a `Weak<Shared>` so `Inet::stop` can drop the tunnel UDP socket immediately
/// without waiting for `mesh::Conn`'s sender thread to unwind, and a direct
/// `Arc<SessionSlot>` so stream writes lock only their own session with no map lookup
/// or cross-peer contention.
pub struct DirectWriter {
    pub(super) sh: Weak<Shared>,
    pub(super) slot: Arc<SessionSlot>,
    pub(super) closed: Arc<AtomicBool>,
    /// Public sessions: our Hello carries our public name, not the LAN one.
    pub(super) ours: Option<HelloRewriter>,
    pub(super) write_timeout: Option<Duration>,
    /// Reusable TX batch queue for flushing multi-segment stream bursts after releasing
    /// the per-session lock. Boxed to keep `DirectTunnel` compact.
    pub(super) tx: Box<TxBatch>,
}

impl DirectWriter {
    /// Sets the timeout for subsequent write calls when the stream buffer is full.
    pub fn set_write_timeout(&mut self, timeout: Option<Duration>) {
        self.write_timeout = timeout;
    }

    fn write_slices_atomic(&mut self, slices: &[&[u8]]) -> io::Result<()> {
        let Some(sh) = self.sh.upgrade() else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "tunnel stopped"));
        };
        let deadline = self.write_timeout.map(|d| Instant::now() + d);
        let mut s = self.slot.inner.lock();
        loop {
            if self.closed.load(Ordering::Relaxed) || sh.stop.load(Ordering::Relaxed) || s.removed {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "tunnel closed"));
            }
            if s.stream.backlog() < stream::MAX_QUEUED {
                for slice in slices {
                    if !slice.is_empty() {
                        s.stream.write(slice);
                    }
                }
                // Sent now, not at the next tick (up to a timer tick, 15.6 ms on
                // Windows, on every message's way).
                let mut cx = sh.cx_batched(&mut self.tx);
                s.flush(&mut cx, Instant::now());
                drop(s);
                self.tx.flush(&sh.sock, sh.sock6.as_ref());
                return Ok(());
            }
            let wait_for = match deadline {
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
                    }
                    dl.saturating_duration_since(now)
                        .min(Duration::from_millis(50))
                }
                None => Duration::from_millis(50),
            };
            struct WaitGuard<'a>(&'a AtomicUsize);
            impl Drop for WaitGuard<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::Relaxed);
                }
            }
            self.slot.drain_waiters.fetch_add(1, Ordering::Relaxed);
            let _guard = WaitGuard(&self.slot.drain_waiters);
            s = self.slot.drained.wait_timeout(s, wait_for).0;
        }
    }

    fn write_chunked(&mut self, data: &[u8]) -> io::Result<()> {
        for chunk in data.chunks(WRITE_CHUNK) {
            self.write_slices_atomic(&[chunk])?;
        }
        Ok(())
    }

    fn write_filtered(&mut self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if let Some(filter) = &mut self.ours {
            let Some(sh) = self.sh.upgrade() else {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "tunnel stopped"));
            };
            let r = filter.edit(data, &mut |_, n, _| {
                *n = sh.me.name.clone();
                Ok(())
            });
            match r {
                Ok(Some(out)) => {
                    if !out.is_empty() {
                        self.write_chunked(&out)?;
                    }
                    return Ok(());
                }
                Ok(None) => {
                    self.ours = None;
                }
                Err(e) => {
                    self.closed.store(true, Ordering::Relaxed);
                    return Err(io::Error::new(io::ErrorKind::InvalidData, e));
                }
            }
        }
        self.write_chunked(data)
    }
}

impl Write for DirectWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_filtered(buf)?;
        Ok(buf.len())
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        if total == 0 {
            return Ok(0);
        }
        // Fast path for normal frames after Hello: write length prefix + body under a
        // single session lock and flush once without intermediate copies.
        if self.ours.is_none() && total <= WRITE_CHUNK && bufs.len() <= 4 {
            let mut slices: [&[u8]; 4] = [&[]; 4];
            let mut count = 0;
            for b in bufs {
                if !b.is_empty()
                    && let Some(slot) = slices.get_mut(count)
                {
                    *slot = b;
                    count += 1;
                }
            }
            if let Some(active) = slices.get(..count) {
                self.write_slices_atomic(active)?;
            }
            return Ok(total);
        }
        for b in bufs {
            self.write_filtered(b)?;
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Direct in-process datagram sender callback.
pub type DgramTx = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Direct in-process transport passed from `inet::bridge` to `Host::attach_tunnel`.
pub struct DirectTunnel {
    /// Synthetic loopback address identifying this tunneled connection.
    pub addr: SocketAddr,
    /// Read end carrying incoming stream bytes from the remote peer.
    pub rx: PipeReader,
    /// Write end forwarding outgoing stream bytes to the tunnel session.
    pub tx: DirectWriter,
    /// Shared handle for signaling graceful shutdown.
    pub control: Arc<DirectControl>,
    /// Callback sending unreliable mesh datagrams through the encrypted tunnel.
    pub dgram_tx: DgramTx,
    /// True for a private room-code tunnel (not public sessions), allowing peers with
    /// different derived game keys to complete the mesh handshake.
    pub is_room: bool,
}

pub(super) struct Bridge {
    /// Synthetic loopback address identifying this connection in `mesh`/`lan` (`Host::tunnel_up`).
    pub(super) mesh: SocketAddr,
    pub(super) in_pipe: PipeWriter,
    pub(super) closed: Arc<AtomicBool>,
    /// Our mesh stopped writing (it finished with the connection, see FINISH_FOR).
    pub(super) eof: Arc<AtomicBool>,
}

impl Bridge {
    /// Hard close (stopping / attachment failure): discards buffered bytes and wakes reader.
    pub(super) fn shut(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.in_pipe.close_both();
    }

    /// Graceful close (session ended): lets `mesh` finish reading already-buffered bytes
    /// before seeing EOF.
    pub(super) fn finish(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.in_pipe.close_write();
    }
}

/// Connects a confirmed session directly to our mesh in-process (no loopback sockets).
pub(super) fn start_bridge(sh: &Arc<Shared>, addr: SocketAddr, epoch: u64, id: PeerId) {
    let tag = redact::RedactedAddr::new(addr);
    let Some(slot) = sh.sessions.read().get(&addr).cloned() else {
        return;
    };
    let tunnel = {
        let mut s = slot.inner.lock();
        if s.removed || s.epoch != epoch {
            return;
        }
        let Some(info) = &s.info else {
            s.bridge = BridgeState::Idle {
                retry_at: Instant::now(),
            };
            return;
        };
        Tunnel {
            id: info.id,
            public: s.mode == Mode::Public,
            key: s.fp.clone(),
            name: info.name.clone(),
        }
    };
    let mesh = next_direct_addr();
    let in_half = PipeHalf::new();
    let closed = Arc::new(AtomicBool::new(false));
    let eof = Arc::new(AtomicBool::new(false));

    // Tell the engine what this connection is before any of the peer's bytes reach it.
    sh.host.tunnel_up(mesh, tunnel);
    let dgram_parts = {
        let mut s = slot.inner.lock();
        if s.removed || s.epoch != epoch {
            drop(s);
            sh.host.tunnel_down(mesh, false);
            sh.host.tunnel_closed(mesh);
            return;
        }
        let Some(keys) = s.handshake.keys_arc() else {
            s.bridge = BridgeState::Idle {
                retry_at: Instant::now() + Duration::from_secs(10),
            };
            drop(s);
            sh.host.tunnel_down(mesh, false);
            sh.host.tunnel_closed(mesh);
            return;
        };
        let tx_state = s.tx_state.handle();
        s.bridge = BridgeState::Attached(Bridge {
            mesh,
            in_pipe: PipeWriter {
                half: in_half.clone(),
            },
            closed: closed.clone(),
            eof: eof.clone(),
        });
        let early = std::mem::take(&mut s.early);
        if let Err(e) = s.deliver(&early) {
            s.early = early;
            closed.store(true, Ordering::Relaxed);
            s.bridge = BridgeState::Idle {
                retry_at: Instant::now() + Duration::from_secs(10),
            };
            Err(format!("{tag}: {e}"))
        } else {
            Ok((keys, tx_state))
        }
    };
    let (keys, tx_state) = match dgram_parts {
        Ok(parts) => parts,
        Err(msg) => {
            in_half.close_both();
            sh.log(&msg);
            sh.host.tunnel_down(mesh, false);
            sh.host.tunnel_closed(mesh);
            return;
        }
    };

    let control = Arc::new(DirectControl {
        in_pipe: in_half.clone(),
        closed: closed.clone(),
        eof,
    });
    let tx = DirectWriter {
        sh: Arc::downgrade(sh),
        slot: slot.clone(),
        closed: closed.clone(),
        ours: (sh.mode() == Mode::Public).then(HelloRewriter::default),
        write_timeout: None,
        tx: Box::default(),
    };
    let dgram_tx: DgramTx = {
        let sh = Arc::downgrade(sh);
        let closed = closed.clone();
        Arc::new(move |data: &[u8]| {
            if closed.load(Ordering::Relaxed) {
                return;
            }
            let Some(sh) = sh.upgrade() else { return };
            if sh.stop.load(Ordering::Relaxed) {
                return;
            }
            let (to, relay_tok) = tx_state.route();
            let mut cx = if relay_tok.is_some() {
                sh.cx()
            } else {
                sh.cx_direct()
            };
            tx_state.send_dgram_to(&keys, &mut cx, to, relay_tok, data, Instant::now());
        })
    };
    let direct = DirectTunnel {
        addr: mesh,
        rx: PipeReader {
            half: in_half,
            read_timeout: None,
        },
        tx,
        control,
        dgram_tx,
        is_room: sh.mode() == Mode::Room,
    };
    let expect = (sh.me.id < id).then_some(id);
    if let Err(e) = sh.host.attach_tunnel(direct, expect) {
        sh.log(&format!("{tag}: tunnel bridge failed: {e}"));
        closed.store(true, Ordering::Relaxed);
        let bridge = {
            let mut s = slot.inner.lock();
            if !s.removed && s.epoch == epoch {
                let b = s.bridge.take_bridge();
                s.bridge = BridgeState::Idle {
                    retry_at: Instant::now() + Duration::from_secs(10),
                };
                b
            } else {
                None
            }
        };
        if let Some(b) = bridge {
            sh.host.tunnel_down(b.mesh, false);
            b.shut();
            sh.host.tunnel_closed(b.mesh);
        }
        return;
    }
    sh.log(&format!(
        "{tag}: the mesh connection to {id} now runs through the tunnel"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_streams_chunks_and_drains_on_graceful_close() {
        let half = PipeHalf::new();
        let w = PipeWriter { half: half.clone() };
        let mut r = PipeReader {
            half,
            read_timeout: None,
        };

        w.push_slice(b"hello ", 1024).unwrap();
        w.push_slice(b"world", 1024).unwrap();
        w.close_write();

        let mut buf = [0u8; 4];
        let mut out = Vec::new();
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn pipe_enforces_backpressure_and_hard_close() {
        let half = PipeHalf::new();
        let w = PipeWriter { half: half.clone() };
        let mut r = PipeReader {
            half,
            read_timeout: None,
        };

        w.push_slice(&[1u8; 8], 10).unwrap();
        assert_eq!(w.push_slice(&[2u8; 4], 10), Err(PushError::Full));
        w.push_slice(&[3u8; 2], 10).unwrap();

        w.close_both();
        let mut buf = [0u8; 16];
        assert_eq!(
            r.read(&mut buf).unwrap(),
            0,
            "hard close drops unread bytes and returns EOF"
        );
        assert_eq!(w.push_slice(&[4u8; 1], 10), Err(PushError::Closed));
    }

    #[test]
    fn pipe_read_timeout_returns_timed_out() {
        let half = PipeHalf::new();
        let _w = PipeWriter { half: half.clone() };
        let mut r = PipeReader {
            half,
            read_timeout: Some(Duration::from_millis(25)),
        };
        let mut buf = [0u8; 8];
        let err = r.read(&mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn direct_addrs_are_unique_non_default_loopback() {
        let a = next_direct_addr();
        let b = next_direct_addr();
        assert_ne!(a, b);
        assert!(a.ip().is_loopback() && b.ip().is_loopback());
        assert_ne!(a.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(b.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(a.port(), 0);
        assert_ne!(b.port(), 0);
    }
}
