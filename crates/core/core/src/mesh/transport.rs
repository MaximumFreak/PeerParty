use crate::sync::Mutex;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::conn::{Conn, pack_udp_v4};
use super::framing::{read_frame_into, read_frame_max, run_writer, write_frame};
use super::sink::Sink;
use super::types::{Config, PeerSeq, TransportHandle, WireFrame};
use crate::id::PeerId;
use crate::sync::Condvar;
use crate::sys::keepalive;
use crate::wire::{Msg, VERSION};

/// The first frame on a connection is a Hello (a game key, an id, a name): anything
/// bigger isn't one. Before the Hello nothing says who is there, so a connection doesn't
/// get to make us set aside a whole MAX_FRAME for it.
pub(super) const HELLO_MAX: usize = 64 * 1024;
/// TCP keepalive: probe a connection idle this long, then every KEEPALIVE_EVERY. Windows
/// sends 10 probes, so a peer whose PC vanished (power, Wi-Fi) is noticed in about 20 s
/// instead of never (a reader waiting on a dead TCP connection otherwise waits forever).
pub(super) const KEEPALIVE_IDLE: Duration = Duration::from_secs(10);
pub(super) const KEEPALIVE_EVERY: Duration = Duration::from_secs(1);
const PINGS: u32 = 10;
/// After those, how often UDP is tried again while it hasn't got through.
const PING_LATER: Duration = Duration::from_secs(15);

enum TransportReader {
    Tcp(TcpStream),
    Direct(crate::inet::PipeReader),
}

impl TransportReader {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(timeout),
            Self::Direct(r) => {
                r.set_read_timeout(timeout);
                Ok(())
            }
        }
    }
}

impl Read for TransportReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            Self::Direct(r) => r.read(buf),
        }
    }
}

enum TransportWriter {
    Tcp(TcpStream),
    Direct(crate::inet::DirectWriter),
}

impl TransportWriter {
    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(timeout),
            Self::Direct(w) => {
                w.set_write_timeout(timeout);
                Ok(())
            }
        }
    }
}

impl Write for TransportWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            Self::Direct(w) => w.write(buf),
        }
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write_vectored(bufs),
            Self::Direct(w) => w.write_vectored(bufs),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            Self::Direct(w) => w.flush(),
        }
    }
}

pub(super) enum Transport {
    Tcp(TcpStream),
    Direct(crate::inet::DirectTunnel),
}

/// Hello both ways, then hand the connection to the engine and start its threads.
/// `expect` is the id the beacon promised when we are the dialer.
pub(super) fn handshake(
    transport: Transport,
    cfg: &Config,
    sink: &Arc<dyn Sink>,
    data: &Arc<UdpSocket>,
    expect: Option<PeerId>,
    lan: bool,
) -> io::Result<()> {
    // A LAN dial (see `dial`) gives up once LAN discovery is off: before saying who we
    // are, and again before the connection becomes the peer's.
    let lan_off = || lan && !cfg.lan();
    let (addr, stream_handle, mut reader, mut writer, dgram_tx, is_room_tunnel) = match transport {
        Transport::Tcp(stream) => {
            let addr = stream.peer_addr()?;
            stream.set_nodelay(true)?;
            if let Err(e) = keepalive(&stream, KEEPALIVE_IDLE, KEEPALIVE_EVERY) {
                sink.log(&format!("lan: no TCP keepalive on a connection: {e}"));
            }
            let writer = stream.try_clone()?;
            let reader = stream.try_clone()?;
            (
                addr,
                TransportHandle::Tcp(stream),
                TransportReader::Tcp(reader),
                TransportWriter::Tcp(writer),
                None,
                false,
            )
        }
        Transport::Direct(tunnel) => (
            tunnel.addr,
            TransportHandle::Direct(tunnel.control),
            TransportReader::Direct(tunnel.rx),
            TransportWriter::Direct(tunnel.tx),
            Some(tunnel.dgram_tx),
            tunnel.is_room,
        ),
    };
    reader.set_read_timeout(Some(cfg.handshake_timeout))?;
    writer.set_write_timeout(Some(cfg.handshake_timeout))?;
    let nonce: [u8; 16] = crate::crypto::random_array();
    let hello = Msg::Hello {
        version: VERSION,
        game: cfg.game.clone(),
        id: cfg.me,
        name: cfg.name.clone(),
        udp: data.local_addr().map_or(0, |a| a.port()),
        key: cfg.key.public(),
        nonce,
    };
    // Whoever dialed says who it is first. The one dialed answers only a caller that
    // turns out to be a copy of this game: its Hello carries this player's name and id,
    // which aren't for whatever connects to the port and waits.
    if expect.is_some() {
        if lan_off() {
            return Err(io::Error::other("LAN discovery was turned off"));
        }
        write_frame(&mut writer, &hello.encode())?;
    }
    let frame = read_frame_max(&mut reader, HELLO_MAX)?;
    let Some(Msg::Hello {
        version,
        game,
        id,
        name,
        udp,
        key: their_key,
        nonce: their_nonce,
    }) = Msg::decode(&frame)
    else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "no hello"));
    };
    let is_room_tunnel = is_room_tunnel || sink.is_room_addr(addr);
    let game_ok = is_room_tunnel || game == cfg.game;
    if version != VERSION && game_ok && id != cfg.me {
        // A copy of this game on another PeerParty (the same PC's board, or a tunnel):
        // it dialed us, and our Hello would be of no use to it.
        sink.other_version(id, version);
    }
    if version != VERSION || !game_ok || id == cfg.me || expect.is_some_and(|e| e != id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "wrong peer or game",
        ));
    }
    if expect.is_none() {
        write_frame(&mut writer, &hello.encode())?;
    }
    // An id is only a number anyone can say; what makes this connection that player's
    // is the key the id is the hash of, shown by signing what the two of us just made
    // up. Both sides send theirs, then read the other's. Without it, whoever could
    // reach this port could come in as any player it knew the id of: as a friend, and
    // from the LAN in place of the friend's own connection from the internet.
    let proof = cfg
        .key
        .sign_hello(&cfg.game, (cfg.me, &nonce), (id, &their_nonce));
    write_frame(&mut writer, &Msg::Proof { sig: proof }.encode())?;
    // Private room tunnels allow different derived game keys (e.g. server vs client or
    // launcher exe), so each peer's proof is verified against the game it advertised in
    // its Hello. LAN and public connections strictly require `game == cfg.game`.
    let verify_game = if is_room_tunnel { &game } else { &cfg.game };
    let proved = match Msg::decode(&read_frame_max(&mut reader, HELLO_MAX)?) {
        Some(Msg::Proof { sig }) => crate::identity_key::hello_proves(
            &their_key,
            &sig,
            verify_game,
            (id, &their_nonce),
            (cfg.me, &nonce),
        ),
        _ => false,
    };
    if !proved {
        sink.log(&format!(
            "lan: a connection from {} said it was {id} and couldn't prove it: dropped",
            crate::redact::RedactedLanAddr::new(addr)
        ));
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the peer didn't prove its id",
        ));
    }
    // Clear timeouts after handshake.
    reader.set_read_timeout(None)?;
    writer.set_write_timeout(None)?;

    let (tx, rx) = mpsc::channel::<WireFrame>();
    let epoch = u32::from_le_bytes(PeerId::random().0[..4].try_into().unwrap_or_default());
    let os_udp = (dgram_tx.is_none() && udp != 0).then(|| SocketAddr::new(addr.ip(), udp));
    let conn = Arc::new(Conn {
        peer: id,
        initiator: if expect.is_some() { cfg.me } else { id },
        addr,
        key: their_key,
        game,
        nonces: (nonce, their_nonce),
        tx: Mutex::new(Some(tx)),
        stream: stream_handle,
        local: cfg.me,
        data: data.clone(),
        dgram_tx,
        udp: Mutex::new(os_udp),
        udp_v4: AtomicU64::new(pack_udp_v4(os_udp)),
        udp_said: os_udp,
        udp_ok: AtomicBool::new(false),
        ping_wake: Condvar::new(),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(false),
        dgram_drops: AtomicU64::new(0),
        last_reprobe_ms: AtomicU64::new(0),
        queued: Arc::new(AtomicUsize::new(0)),
        overflowed: AtomicBool::new(false),
        ending: Arc::new(AtomicBool::new(false)),
        scrub: std::sync::OnceLock::new(),
        is_public: AtomicBool::new(false),
    });
    if lan_off() {
        return Err(io::Error::other(
            "LAN discovery was turned off while connecting",
        ));
    }
    let keep = sink.connected(&conn, name);
    if !keep {
        conn.retire();
    }
    spawn_conn_threads(conn, sink, reader, writer, rx, keep && udp != 0)
}

/// Delay after sending UDP probe `attempt` (0-indexed) before retrying during the initial
/// ramp (`100 ms -> 200 ms -> 500 ms` up to `PINGS`), or `None` once the slow backoff begins.
fn initial_ping_delay(attempt: u32) -> Option<Duration> {
    match attempt {
        0 => Some(Duration::from_millis(100)),
        1 => Some(Duration::from_millis(200)),
        2..PINGS => Some(Duration::from_millis(500)),
        _ => None,
    }
}

/// Starts the optional UDP ping probe thread plus the send/recv threads for `conn`.
fn spawn_conn_threads(
    conn: Arc<Conn>,
    sink: &Arc<dyn Sink>,
    reader: TransportReader,
    mut writer: TransportWriter,
    rx: mpsc::Receiver<WireFrame>,
    start_ping: bool,
) -> io::Result<()> {
    let queued = conn.queued.clone();
    let ending = conn.ending.clone();
    // Find out whether datagrams get through: a few times over the first seconds, then
    // now and then for as long as the connection lasts (a firewall prompt answered late,
    // a network that wasn't ready), until one gets through.
    if start_ping {
        let conn_ping = conn.clone();
        if let Err(e) = thread::Builder::new()
            .name("peerparty-ping".into())
            .spawn(move || {
                let mut wait = Duration::from_millis(500);
                loop {
                    if conn_ping.udp_ok.load(Ordering::Relaxed) || conn_ping.tx.lock().is_none() {
                        break;
                    }
                    let attempt = conn_ping.pings.fetch_add(1, Ordering::Relaxed);
                    conn_ping.ping();
                    let sleep_for = initial_ping_delay(attempt).unwrap_or_else(|| {
                        let cur = wait;
                        wait = match wait.as_secs() {
                            0 => Duration::from_secs(1),
                            1 => Duration::from_secs(2),
                            2 => Duration::from_secs(5),
                            _ => PING_LATER,
                        };
                        cur
                    });
                    let guard = conn_ping.tx.lock();
                    if conn_ping.udp_ok.load(Ordering::Acquire) || guard.is_none() {
                        break;
                    }
                    let _guard = conn_ping.ping_wake.wait_timeout(guard, sleep_for);
                }
            })
        {
            sink.log(&format!(
                "lan: couldn't start udp ping thread for {}: {e}",
                conn.peer
            ));
        }
    }

    let conn_send = conn.clone();
    if let Err(e) = thread::Builder::new()
        .name("peerparty-send".into())
        .spawn(move || {
            let clean = run_writer(&mut writer, rx, &queued);
            // The queue closed: a retired connection has sent everything queued and only
            // stops writing (no end sent: see `Conn::retire`), so its reader still gets
            // what the peer sends; a closed one is already shut both ways; one that said
            // goodbye is shut now that the goodbye went out.
            if !clean || ending.load(Ordering::Acquire) {
                conn_send.stream.shutdown();
            }
        })
    {
        conn.close();
        sink.disconnected(&conn);
        return Err(e);
    }
    let sink_recv = sink.clone();
    let conn_recv = conn.clone();
    if let Err(e) = thread::Builder::new()
        .name("peerparty-recv".into())
        .spawn(move || {
            let mut malformed: u64 = 0;
            // Set before this thread starts (`Sink::connected`), and fixed for the
            // connection: a better path is a new connection.
            let max = conn_recv.frame_max();
            let mut reader = io::BufReader::with_capacity(64 * 1024, reader);
            let mut frame = Vec::new();
            while read_frame_into(&mut reader, max, &mut frame).is_ok() {
                match Msg::decode(&frame) {
                    Some(msg) => sink_recv.message(&conn_recv, msg, true),
                    None => {
                        // Throttled: a peer on another wire format would flood the log.
                        malformed += 1;
                        if malformed <= 3 || malformed.is_power_of_two() {
                            sink_recv.log(&format!(
                                "lan dropped a malformed frame from {} ({} bytes, first byte {:#04x}; {malformed} so far)",
                                conn_recv.peer,
                                frame.len(),
                                frame.first().copied().unwrap_or(0)
                            ));
                        }
                    }
                }
            }
            // A retired connection's writer may still be draining its queue: leave it to
            // finish (RETIRE_GRACE cuts it in the end).
            if !conn_recv.retired() {
                conn_recv.close();
            }
            if conn_recv.overflowed.load(Ordering::Relaxed) {
                sink_recv.log(&format!(
                    "lan cut {}: it stopped taking data ({} MiB queued)",
                    conn_recv.peer,
                    conn_recv.send_queue_max() >> 20
                ));
            }
            sink_recv.disconnected(&conn_recv);
        })
    {
        conn.close();
        sink.disconnected(&conn);
        return Err(e);
    }
    Ok(())
}
