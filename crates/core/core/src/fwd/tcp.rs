use super::*;

/// Encodes a TCP flow-control `ACK` frame on the stack (`[ACK, done_be64]`).
pub(super) fn ack_frame(done: u64) -> [u8; 9] {
    let mut m = [0u8; 9];
    m[0] = ACK;
    m[1..9].copy_from_slice(&done.to_be_bytes());
    m
}

/// A `(PeerId, String)` map/set key looked up as `(PeerId, &str)` (`tcp_key`) without
/// allocating a `String` on every inbound TCP packet.
pub(super) trait TcpKey {
    fn parts(&self) -> (PeerId, &str);
}

impl TcpKey for (PeerId, String) {
    fn parts(&self) -> (PeerId, &str) {
        (self.0, &self.1)
    }
}

impl TcpKey for (PeerId, &str) {
    fn parts(&self) -> (PeerId, &str) {
        (self.0, self.1)
    }
}

impl<'a> Borrow<dyn TcpKey + 'a> for (PeerId, String) {
    fn borrow(&self) -> &(dyn TcpKey + 'a) {
        self
    }
}

impl Hash for dyn TcpKey + '_ {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.parts().hash(h);
    }
}

impl PartialEq for dyn TcpKey + '_ {
    fn eq(&self, o: &Self) -> bool {
        self.parts() == o.parts()
    }
}

impl Eq for dyn TcpKey + '_ {}

pub(super) fn tcp_key<'a>(k: &'a (PeerId, &'a str)) -> &'a (dyn TcpKey + 'a) {
    k
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TcpWriteOutcome {
    /// Clean EOF sentinel received and all preceding data written.
    Eof,
    /// Queue disconnected (stream killed or dropped).
    Disconnected,
    /// Write error on the local TCP socket.
    WriteErr,
}

/// Writes every chunk in `bufs` (at most `TCP_WRITE_BATCH` chunks) using `write_vectored`,
/// advancing across partial writes and `Interrupted` errors without heap allocation.
fn write_all_vectored(w: &mut impl Write, bufs: &[Vec<u8>]) -> std::io::Result<()> {
    if let [only] = bufs {
        return w.write_all(only);
    }
    let mut idx = 0usize;
    let mut off = 0usize;
    while let Some(cur) = bufs.get(idx) {
        let mut slices = [IoSlice::new(&[]); TCP_WRITE_BATCH];
        let count = (bufs.len() - idx).min(TCP_WRITE_BATCH);
        let Some(first_slot) = slices.first_mut() else {
            break;
        };
        *first_slot = IoSlice::new(cur.get(off..).unwrap_or(&[]));
        if let (Some(dst_rest), Some(src_rest)) =
            (slices.get_mut(1..count), bufs.get(idx + 1..idx + count))
        {
            for (dst, src) in dst_rest.iter_mut().zip(src_rest) {
                *dst = IoSlice::new(src);
            }
        }
        let iov = slices.get(..count).unwrap_or(&[]);
        match w.write_vectored(iov) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(mut n) => {
                while n > 0 {
                    let Some(buf) = bufs.get(idx) else { break };
                    let avail = buf.len().saturating_sub(off);
                    if n >= avail {
                        n -= avail;
                        idx += 1;
                        off = 0;
                    } else {
                        off += n;
                        n = 0;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Drains queued chunks from `rx` into `w` using batched vectored writes, preserving
/// exact ordering, `queued` byte accounting, stack `ACK` framing, and empty-`Vec` EOF
/// sentinel handling.
pub(super) fn run_tcp_writer<W: Write>(
    w: &mut W,
    rx: &mpsc::Receiver<Vec<u8>>,
    queued: &AtomicUsize,
    mut on_ack: impl FnMut([u8; 9]),
) -> TcpWriteOutcome {
    let mut batch: Vec<Vec<u8>> = Vec::with_capacity(TCP_WRITE_BATCH);
    let (mut done, mut acked) = (0u64, 0u64);
    loop {
        batch.clear();
        let Ok(first) = rx.recv() else {
            return TcpWriteOutcome::Disconnected;
        };
        if first.is_empty() {
            return TcpWriteOutcome::Eof;
        }
        let mut batch_bytes = first.len();
        batch.push(first);
        let mut eof = false;
        let mut disconnected = false;
        while batch.len() < TCP_WRITE_BATCH {
            match rx.try_recv() {
                Ok(buf) if buf.is_empty() => {
                    eof = true;
                    break;
                }
                Ok(buf) => {
                    batch_bytes += buf.len();
                    batch.push(buf);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        let res = write_all_vectored(w, &batch);
        queued.fetch_sub(batch_bytes, Ordering::Relaxed);
        if res.is_err() {
            return TcpWriteOutcome::WriteErr;
        }
        done += batch_bytes as u64;
        if eof {
            return TcpWriteOutcome::Eof;
        }
        if done - acked >= ACK_EVERY {
            acked = done;
            on_ack(ack_frame(done));
        }
        if disconnected {
            return TcpWriteOutcome::Disconnected;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FlowState {
    Opening,
    Open,
    Closed,
}

pub(super) struct Flow {
    pub(super) acked: u64,
    pub(super) state: FlowState,
    pub(super) reading: bool,
    pub(super) writing: bool,
    /// The peer sent `DONE`.
    pub(super) peer_done: bool,
}

pub(super) struct Tcp {
    pub(super) peer: PeerId,
    pub(super) socket: String,
    pub(super) stream: TcpStream,
    /// True for client-side streams (`tcp_dest`), false for server-side (`request`).
    pub(super) opener: bool,
    /// `stream.local_addr()` cached once at start (what the game sees as the peer).
    pub(super) local_addr: Option<SocketAddr>,
    pub(super) out: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    pub(super) queued: AtomicUsize,
    /// Mirror of bytes accepted for transmission for lock-free ACK/window checks.
    pub(super) sent: AtomicU64,
    /// Mirror of `flow.acked` for lock-free window checks on the TCP reader fast path.
    pub(super) acked: AtomicU64,
    /// Mirror of `flow.state == FlowState::Closed` for lock-free reader checks.
    pub(super) closed: AtomicBool,
    pub(super) flow: Mutex<Flow>,
    pub(super) cv: Condvar,
}

impl Tcp {
    pub(super) fn enqueue(&self, data: Vec<u8>) -> bool {
        let len = data.len();
        if self
            .queued
            .fetch_add(len, Ordering::Relaxed)
            .saturating_add(len)
            > RECV_QUEUE_MAX
        {
            self.queued.fetch_sub(len, Ordering::Relaxed);
            self.kill();
            return false;
        }
        let out = self.out.lock();
        let Some(tx) = out.as_ref() else {
            self.queued.fetch_sub(len, Ordering::Relaxed);
            return true;
        };
        if tx.send(data).is_err() {
            self.queued.fetch_sub(len, Ordering::Relaxed);
        }
        true
    }

    pub(super) fn kill(&self) {
        {
            let mut f = self.flow.lock();
            f.state = FlowState::Closed;
            self.closed.store(true, Ordering::Release);
        }
        self.out.lock().take();
        let _ = self.stream.shutdown(Shutdown::Both);
        self.cv.notify_all();
    }
}

impl Forwarder {
    pub(super) fn sync_incoming_tcp(&self, st: &St) {
        let n = st.connecting.len() + st.tcp.values().filter(|t| !t.opener).count();
        self.incoming_tcp.store(n, Ordering::Release);
    }

    /// What our game should see as the peer of a TCP socket connected to `local`
    /// (handed out by `tcp_dest`): the peer's original stand-in and remote port.
    pub fn tcp_peer_dest_of(&self, local: SocketAddrV4) -> Option<SocketAddrV4> {
        self.st
            .lock()
            .tcp_dests
            .get(&local)
            .map(|(_, dest, _)| *dest)
    }

    pub(super) fn remove_tcp_dest(&self, addr: SocketAddrV4, id: u64) {
        let mut st = self.st.lock();
        if st.tcp_dests.get(&addr).is_some_and(|(n, _, _)| *n == id) {
            st.tcp_dests.remove(&addr);
        }
    }

    /// Counts active and pending TCP streams for `peer` (and across public peers when
    /// `is_public`). Lock order: callers hold `fwd.st`, and this acquires `lan.state`
    /// (`fwd.st -> lan.state`) via `self.lan.peer_trust`.
    fn tcp_counts(&self, st: &St, is_public: bool, peer: PeerId) -> (usize, usize) {
        let count = st
            .tcp
            .keys()
            .chain(st.connecting.iter())
            .filter(|(p, _)| *p == peer)
            .count()
            + st.tcp_dests
                .values()
                .filter(|(_, _, p)| *p == Some(peer))
                .count();
        let public_total = if is_public {
            let mut is_pub_cache: HashMap<PeerId, bool> = HashMap::new();
            let mut check_pub = |p: PeerId| -> bool {
                if p == peer {
                    return true;
                }
                *is_pub_cache
                    .entry(p)
                    .or_insert_with(|| self.lan.peer_trust(p).is_none_or(|t| t == Trust::Public))
            };
            st.tcp
                .keys()
                .chain(st.connecting.iter())
                .filter(|(p, _)| check_pub(*p))
                .count()
                + st.tcp_dests
                    .values()
                    .filter_map(|(_, _, p)| *p)
                    .filter(|p| check_pub(*p))
                    .count()
        } else {
            0
        };
        (count, public_total)
    }

    /// Where a TCP `connect` to `dest` should really go, when `dest` is a peer's stand-in.
    pub fn tcp_dest(&self, dest: SocketAddrV4) -> Option<SocketAddrV4> {
        let peer = self.peer_at(*dest.ip())?;
        let me = self.arc()?;
        self.ensure_pump();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let SocketAddr::V4(addr) = listener.local_addr().ok()? else {
            return None;
        };
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let socket = format!("{TCP_PREFIX}{}:{n}", dest.port());
        let own = crate::own::tcp(addr.port());
        {
            let mut st = self.st.lock();
            let (count, _) = self.tcp_counts(&st, false, peer);
            if count >= MAX_TCP_PER_PEER {
                (self.log)("ipfwd: too many TCP streams to one peer; refusing another");
                return None;
            }
            st.tcp_dests.insert(addr, (n, dest, Some(peer)));
        }
        let spawned = thread::Builder::new()
            .name("peerparty-ipfwd-accept".into())
            .spawn(move || {
                let _own = own;
                if let Some(stream) = crate::accept_with_deadline(&listener, OPEN_WAIT) {
                    me.run_tcp(peer, socket, stream, true, Some((addr, n)));
                } else {
                    me.remove_tcp_dest(addr, n);
                }
            });
        if spawned.is_err() {
            self.remove_tcp_dest(addr, n);
            return None;
        }
        Some(addr)
    }

    pub(super) fn find_tcp(&self, peer: PeerId, socket: &str) -> Option<Arc<Tcp>> {
        if !socket.starts_with(TCP_PREFIX) {
            return None;
        }
        self.st.lock().tcp.get(tcp_key(&(peer, socket))).cloned()
    }

    pub(super) fn request(&self, peer: PeerId, socket: &str) {
        if socket == UDP_SOCKET {
            self.lan.accept(peer, socket);
            return;
        }
        let port = socket
            .strip_prefix(TCP_PREFIX)
            .and_then(|r| r.split(':').next())
            .and_then(|p| p.parse::<u16>().ok());
        let Some(port) = port else {
            self.lan.close(peer, Some(socket));
            return;
        };
        let is_public = self.lan.peer_trust(peer).is_none_or(|t| t == Trust::Public);
        let (count, public_total) = {
            let st = self.st.lock();
            if st.tcp.contains_key(tcp_key(&(peer, socket)))
                || st.connecting.contains(tcp_key(&(peer, socket)))
            {
                // Asked again while it's open or connecting: the one there stands.
                return;
            }
            self.tcp_counts(&st, is_public, peer)
        };
        let target = match self.for_peer(is_public, Proto::Tcp, port) {
            Ok(t)
                if count < MAX_TCP_PER_PEER
                    && (!is_public || public_total < MAX_PUBLIC_TCP_TOTAL) =>
            {
                Ok(t)
            }
            Ok(_) => Err("too many streams from that peer"),
            Err(r) => Err(r.why()),
        };
        let (Some(me), Ok((target, strict))) = (self.arc(), target) else {
            self.log_refused(&format!(
                "ipfwd: refused a TCP stream to port {port}: {}",
                target.err().unwrap_or("shutting down")
            ));
            self.lan.close(peer, Some(socket));
            return;
        };
        let socket = socket.to_string();
        let key = (peer, socket.clone());
        {
            let mut st = self.st.lock();
            if st.tcp.contains_key(&key) || st.connecting.contains(&key) {
                // Asked again while it's open or connecting: the one there stands.
                return;
            }
            let (count, public_total) = self.tcp_counts(&st, is_public, peer);
            if count >= MAX_TCP_PER_PEER || (is_public && public_total >= MAX_PUBLIC_TCP_TOTAL) {
                drop(st);
                self.log_refused(&format!(
                    "ipfwd: refused a TCP stream to port {port}: too many streams from that peer"
                ));
                self.lan.close(peer, Some(&socket));
                return;
            }
            st.connecting.insert(key.clone());
            self.sync_incoming_tcp(&st);
        }
        let gone = key.clone();
        let spawned = thread::Builder::new()
            .name("peerparty-ipfwd-connect".into())
            .spawn(move || {
                let mut stream = Err(std::io::Error::from(std::io::ErrorKind::NotFound));
                for ip in target.connect_to(strict) {
                    stream = TcpStream::connect_timeout(
                        &SocketAddr::new(ip, port),
                        Duration::from_secs(3),
                    );
                    if stream.is_ok() {
                        break;
                    }
                }
                match stream {
                    Ok(s) => me.run_tcp(peer, socket, s, false, None),
                    Err(e) => {
                        {
                            let mut st = me.st.lock();
                            let still = st.connecting.remove(&key);
                            me.sync_incoming_tcp(&st);
                            me.tcp_cv.notify_all();
                            if !still {
                                return;
                            }
                        }
                        me.log_refused(&format!(
                            "ipfwd: couldn't reach the game on port {port}: {e}"
                        ));
                        me.lan.close(peer, Some(&socket));
                    }
                }
            });
        if spawned.is_err() {
            let mut st = self.st.lock();
            st.connecting.remove(&gone);
            self.sync_incoming_tcp(&st);
            self.tcp_cv.notify_all();
            self.lan.close(peer, Some(&gone.1));
        }
    }

    /// Runs one stream until both directions finish (on the calling thread).
    pub(super) fn run_tcp(
        &self,
        peer: PeerId,
        socket: String,
        stream: TcpStream,
        opener: bool,
        dest_key: Option<(SocketAddrV4, u64)>,
    ) {
        let _ = stream.set_nodelay(true);
        let local_addr = stream.local_addr().ok();
        let (Ok(read_half), Ok(write_half)) = (stream.try_clone(), stream.try_clone()) else {
            if !opener {
                let mut st = self.st.lock();
                st.connecting.remove(tcp_key(&(peer, socket.as_str())));
                self.sync_incoming_tcp(&st);
                self.tcp_cv.notify_all();
            }
            if let Some((addr, id)) = dest_key {
                self.remove_tcp_dest(addr, id);
            }
            self.lan.close(peer, Some(&socket));
            return;
        };
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let t = Arc::new(Tcp {
            peer,
            socket: socket.clone(),
            stream,
            opener,
            local_addr,
            out: Mutex::new(Some(tx)),
            queued: AtomicUsize::new(0),
            sent: AtomicU64::new(0),
            acked: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            flow: Mutex::new(Flow {
                acked: 0,
                state: if opener {
                    FlowState::Opening
                } else {
                    FlowState::Open
                },
                reading: true,
                writing: true,
                peer_done: false,
            }),
            cv: Condvar::new(),
        });
        {
            let mut st = self.st.lock();
            let key = (peer, socket.clone());
            // Closed, or the peer gone, while connecting: nobody wants it now.
            if !opener && !st.connecting.remove(&key) {
                self.sync_incoming_tcp(&st);
                self.tcp_cv.notify_all();
                return;
            }
            st.tcp.insert(key, t.clone());
            if opener
                && let Some((addr, id)) = dest_key
                && let Some((n, _, p)) = st.tcp_dests.get_mut(&addr)
                && *n == id
            {
                *p = None;
            }
            if !opener {
                self.sync_incoming_tcp(&st);
                self.tcp_cv.notify_all();
            }
        }
        if opener {
            self.lan
                .send(peer, &socket, CONTROL, &[OPEN], crate::SendOpts::RELIABLE);
        } else {
            self.lan.accept(peer, &socket);
        }
        // Peer → game.
        let writer = {
            let (t, lan) = (t.clone(), self.lan.clone());
            thread::Builder::new()
                .name("peerparty-ipfwd-write".into())
                .spawn(move || {
                    let mut w = write_half;
                    match run_tcp_writer(&mut w, &rx, &t.queued, |m| {
                        lan.send(
                            t.peer,
                            &t.socket,
                            CONTROL,
                            &m,
                            crate::SendOpts::RELIABLE_NO_ACCEPT,
                        );
                    }) {
                        TcpWriteOutcome::Eof => {
                            let _ = w.shutdown(Shutdown::Write);
                            lan.send(
                                t.peer,
                                &t.socket,
                                CONTROL,
                                &[DONE],
                                crate::SendOpts::RELIABLE_NO_ACCEPT,
                            );
                        }
                        TcpWriteOutcome::WriteErr => t.kill(),
                        TcpWriteOutcome::Disconnected => {}
                    }
                    t.flow.lock().writing = false;
                    t.cv.notify_all();
                })
        };
        if writer.is_err() {
            t.flow.lock().writing = false;
            t.kill();
        }
        // Game → peer.
        {
            let mut f = t.flow.lock();
            let deadline = Instant::now() + OPEN_WAIT;
            while f.state == FlowState::Opening && Instant::now() < deadline {
                f = t.cv.wait_timeout(f, Duration::from_millis(100)).0;
            }
            if f.state != FlowState::Open {
                f.state = FlowState::Closed;
                t.closed.store(true, Ordering::Release);
            }
        }
        let mut r = read_half;
        let mut buf = vec![0u8; CHUNK];
        let mut sent = 0u64;
        loop {
            if t.closed.load(Ordering::Acquire)
                || sent.saturating_sub(t.acked.load(Ordering::Acquire)) >= WINDOW
            {
                let mut f = t.flow.lock();
                while f.state != FlowState::Closed
                    && t.sent.load(Ordering::Acquire).saturating_sub(f.acked) >= WINDOW
                {
                    f = t.cv.wait_timeout(f, Duration::from_millis(500)).0;
                }
                if f.state == FlowState::Closed {
                    break;
                }
            }
            let n = match r.read(&mut buf) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(0) | Err(_) => {
                    self.lan.send(
                        peer,
                        &socket,
                        CONTROL,
                        &[EOF],
                        crate::SendOpts::RELIABLE_NO_ACCEPT,
                    );
                    break;
                }
                Ok(n) => n,
            };
            let Some(chunk) = buf.get(..n) else {
                t.kill();
                break;
            };
            match self.lan.send(
                peer,
                &socket,
                DATA,
                chunk,
                crate::SendOpts::RELIABLE_NO_ACCEPT,
            ) {
                SendResult::Sent | SendResult::Held => {
                    sent += n as u64;
                    t.sent.store(sent, Ordering::Release);
                }
                _ => {
                    t.kill();
                    break;
                }
            }
        }
        let mut closed_lan = false;
        {
            const DONE_WAIT: Duration = Duration::from_secs(10);
            let mut f = t.flow.lock();
            f.reading = false;
            let deadline = Instant::now() + DONE_WAIT;
            while f.state != FlowState::Closed && (f.writing || !f.peer_done) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                f = t.cv.wait_timeout(f, left.min(Duration::from_millis(500))).0;
            }
            if f.state != FlowState::Closed {
                drop(f);
                self.lan.close(peer, Some(&socket));
                closed_lan = true;
            }
        }
        t.kill();
        if let Ok(h) = writer {
            let _ = h.join();
        }
        if !closed_lan {
            self.lan.close(peer, Some(&socket));
        }
        let mut st = self.st.lock();
        let key = (peer, socket);
        // Only this stream's entry: a later one under the same name isn't ours to drop.
        if st.tcp.get(&key).is_some_and(|x| Arc::ptr_eq(x, &t)) {
            st.tcp.remove(&key);
            if !opener {
                self.sync_incoming_tcp(&st);
            }
        }
        if let Some((addr, id)) = dest_key
            && st.tcp_dests.get(&addr).is_some_and(|(n, _, _)| *n == id)
        {
            st.tcp_dests.remove(&addr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_counts_includes_pending_tcp_dests() {
        fn quiet(_: &str) {}
        let lan = crate::Lan::start(crate::Options {
            game: format!("fwdtest:tcp_counts:{}", std::process::id()),
            identity: crate::Identity::ephemeral("a"),
            discovery_port: crate::test_ports::claim(1),
            extra_targets: Vec::new(),
            log: quiet,
            internet: None,
            public: None,
            lan_discovery: false,
            public_voice: None,
        })
        .expect("start");
        let f = Forwarder::new(lan.clone(), None, quiet);
        let peer_a = PeerId([1; 16]);
        let peer_b = PeerId([2; 16]);
        let dest = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 1234);
        {
            let mut st = f.st.lock();
            st.connecting.insert((peer_a, "tcp:1234:1".into()));
            st.tcp_dests.insert(
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40001),
                (1, dest, Some(peer_a)),
            );
            // Already accepted entry (`None`) must not be double-counted.
            st.tcp_dests.insert(
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40002),
                (2, dest, None),
            );
            st.tcp_dests.insert(
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40003),
                (3, dest, Some(peer_b)),
            );
            assert_eq!(f.tcp_counts(&st, false, peer_a), (2, 0));
            assert_eq!(f.tcp_counts(&st, true, peer_a), (2, 3));
            assert_eq!(f.tcp_counts(&st, true, peer_b), (1, 3));
        }
        lan.shutdown();
    }
}
