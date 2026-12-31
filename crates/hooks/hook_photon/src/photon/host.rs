//! Runs [`Server`] on real UDP sockets: one socket per server role and port set,
//! a reader thread per socket and one thread that owns the server state.
//!
//! Luxon Server (BSD-3-Clause, see LICENSE-Luxon) runs each server on its own UDP
//! port with ENet; this keeps the same ports (5058 name, 5055 master, 5056 game, and
//! the 27000-27002 "alternative" set) in one process. It also echoes the 13-byte
//! region pings the client's `PingMono` sends to each region's master port.
//!
//! Photon's TCP transport (`ConnectionProtocol.Tcp`; name server 4533, master 4530,
//! game 4531) is served by turning each TCP connection into an ENet client of the
//! server's own, inside the server thread: frames from the client go out on that peer,
//! and what the server delivers to it goes back as frames. The server sees one more
//! ENet connection (from the TCP client's address, on socket index 6-8) and needs no
//! TCP code. Framing, as Photon's client puts it on the wire: the client sends
//! `0xFB, length (4, big-endian, header included), channel, delivery mode` then the
//! message, and pings as 5 bytes `0xF0, its time`; the server answers pings with 9
//! bytes `0xF0, server time, the client's time` and frames messages the same way.
//!
//! Photon's WebSocket transport (name server 9093 and 80, master 9090, game 9091) rides
//! the same adapters: each WebSocket message is a Photon message; ws.rs does the
//! handshake, makes the Init a WebSocket client doesn't send, and answers its pings.

mod transport;

use super::enet::{Peer, State};
use super::server::{
    CHAT_TCP_PORT, CHAT_UDP_PORT, CHAT_WS_PORT, Config, PORTS, STUN_UDP_PORT, Server, TCP_BASE,
    TCP_PORTS, WS_NAME_PORT_OLD, WS_PORTS, is_region_ping, is_ws, socket_role,
};
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
use transport::has_wss_header;
use transport::{
    Adapter, Allowed, Input, UdpSenders, WRITE_TIMEOUT, feed, read_tcp, read_ws, route,
    stun_binding_response,
};

/// Frames a TCP client may send before its connection to the server is up.
const QUEUED_MAX: usize = 256;
/// Maximum concurrent TCP/WebSocket reader connections accepted by the host.
const MAX_CONNS: usize = 128;
/// Maximum pending input events buffered for the Photon server thread.
const INPUT_QUEUE_CAP: usize = 4096;

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_conn(active: &Arc<AtomicUsize>) -> Option<ConnGuard> {
    active
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_CONNS).then_some(n + 1)
        })
        .ok()
        .map(|_| ConnGuard(active.clone()))
}

pub struct Host {
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
    /// The ports bound, by socket index (0 where that socket couldn't be bound).
    pub ports: [[u16; 3]; 2],
    /// The TCP ports listened on, by role (0 where none).
    pub tcp_ports: [u16; 3],
    /// The WebSocket ports listened on, by role (0 where none).
    pub ws_ports: [u16; 3],
}

pub struct Options {
    pub bind: IpAddr,
    /// Ports to bind, by socket index; 0 picks a free port (tests).
    pub ports: [[u16; 3]; 2],
    /// TCP ports to listen on, by role; 0 picks a free port (tests).
    pub tcp_ports: [u16; 3],
    /// WebSocket ports to listen on, by role; 0 picks a free port (tests).
    pub ws_ports: [u16; 3],
    pub advertise: Box<dyn Fn(std::net::SocketAddr) -> String + Send>,
    /// The PeerParty player behind a client address (server.rs `Config::player`).
    pub player: Box<dyn Fn(std::net::SocketAddr) -> Option<super::server::Player> + Send>,
    /// Whether a client at that address may talk to the servers at all: the sockets
    /// listen on every address (LAN players come straight to this PC), but only this PC
    /// and PeerParty's players get an answer, not any other device on the network.
    pub allow: Arc<dyn Fn(std::net::SocketAddr) -> bool + Send + Sync>,
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
}

impl Options {
    pub fn standard(
        bind: IpAddr,
        advertise: Box<dyn Fn(std::net::SocketAddr) -> String + Send>,
        player: Box<dyn Fn(std::net::SocketAddr) -> Option<super::server::Player> + Send>,
        allow: Arc<dyn Fn(std::net::SocketAddr) -> bool + Send + Sync>,
        log: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Self {
        Options {
            bind,
            ports: PORTS,
            tcp_ports: TCP_PORTS,
            ws_ports: WS_PORTS,
            advertise,
            player,
            allow,
            log,
        }
    }
}

impl Host {
    /// Binds the sockets and starts serving. The primary port set must bind; the
    /// alternative set is best effort.
    pub fn start(opt: Options) -> io::Result<Host> {
        let (sockets, ports) = bind_udp_sockets(&opt)?;
        let stop = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(AtomicUsize::new(0));
        // The server's clock, shared with the WebSocket readers that answer pings.
        let start = Instant::now();
        let (tx, rx) = mpsc::sync_channel::<Input>(INPUT_QUEUE_CAP);
        let active_conns = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();
        let senders = spawn_udp_readers(sockets, &opt, &tx, &stop, &mut threads)?;
        let chat_udp_sender = if opt.ports == PORTS {
            spawn_aux_udp(&opt, &tx, &stop, &mut threads)?
        } else {
            None
        };
        let udp_senders = UdpSenders {
            sockets: senders,
            chat: chat_udp_sender,
            chat_peers: HashSet::new(),
        };
        let tcp_ports = spawn_tcp_listeners(&opt, &tx, &stop, &active_conns, &mut threads)?;
        let ws_ports = spawn_ws_listeners(&opt, start, &tx, &stop, &active_conns, &mut threads)?;
        drop(tx);
        log_started(&opt, &ports, &tcp_ports, &ws_ports);
        let log = opt.log.clone();
        let server = Server::new(Config {
            ports,
            tcp_ports,
            ws_ports,
            advertise: opt.advertise,
            player: opt.player,
            log: Box::new(move |s| log(s)),
        });
        let (stop2, conns2, log) = (stop.clone(), connections.clone(), opt.log.clone());
        threads.push(
            thread::Builder::new()
                .name("pp-photon".into())
                .spawn(move || {
                    run_server_loop(server, udp_senders, rx, start, stop2, conns2, log);
                })?,
        );
        Ok(Host {
            stop,
            threads,
            ports,
            tcp_ports,
            ws_ports,
        })
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

type BoundUdpSockets = (Vec<Option<UdpSocket>>, [[u16; 3]; 2]);

fn bind_udp_sockets(opt: &Options) -> io::Result<BoundUdpSockets> {
    let mut sockets: Vec<Option<UdpSocket>> = Vec::new();
    let mut ports = [[0u16; 3]; 2];
    for (group, (want_group, out_group)) in opt.ports.iter().zip(ports.iter_mut()).enumerate() {
        for (&want, out_port) in want_group.iter().zip(out_group.iter_mut()) {
            match UdpSocket::bind(SocketAddr::new(opt.bind, want)) {
                Ok(s) => {
                    *out_port = s.local_addr()?.port();
                    sockets.push(Some(s));
                }
                Err(e) if group == 0 => {
                    return Err(io::Error::new(e.kind(), format!("UDP port {want}: {e}")));
                }
                Err(e) => {
                    (opt.log)(&format!(
                        "photon: alternative UDP port {want} unavailable ({e}); skipping it"
                    ));
                    sockets.push(None);
                }
            }
        }
    }
    Ok((sockets, ports))
}

fn mark_own_udp_socket(sender: &UdpSocket) {
    // try_clone duplicates the WinSock handle without going through bind(), so
    // mark it as PeerParty's own socket; otherwise split-screen vlan::plan_udp_send
    // would rewrite replies to a peer's 10.240/12 address to its local backing IP
    // instead of letting ipfwd route them back through the forwarder.
    #[cfg(windows)]
    if crate::net::vlan::active() {
        crate::net::vlan::note_own_socket(
            std::os::windows::io::AsRawSocket::as_raw_socket(sender) as usize
        );
    }
    #[cfg(not(windows))]
    let _ = sender;
}

/// Backoff tracker for blocking UDP `recv_from` loops with a read timeout.
/// Sleeps 1 ms on non-timeout errors (such as Windows WSAECONNRESET after ICMP
/// port-unreachable) or after consecutive immediate `WouldBlock` returns so a
/// failed timeout or non-blocking socket cannot spin at 100% CPU.
struct RecvBackoff {
    fast_would_block: u32,
}

impl RecvBackoff {
    fn new() -> Self {
        Self {
            fast_would_block: 0,
        }
    }

    fn reset(&mut self) {
        self.fast_would_block = 0;
    }

    fn on_err(&mut self, err: &io::Error, elapsed: Duration) {
        if !matches!(
            err.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ) {
            self.fast_would_block = 0;
            thread::sleep(Duration::from_millis(1));
        } else if err.kind() == io::ErrorKind::WouldBlock && elapsed < Duration::from_millis(1) {
            self.fast_would_block = self.fast_would_block.saturating_add(1);
            if self.fast_would_block >= 4 {
                thread::sleep(Duration::from_millis(1));
            }
        } else {
            self.fast_would_block = 0;
        }
    }
}

fn spawn_udp_reader_thread(
    s: UdpSocket,
    name: String,
    allow: Arc<dyn Fn(SocketAddr) -> bool + Send + Sync>,
    tx: mpsc::SyncSender<Input>,
    stop: Arc<AtomicBool>,
    threads: &mut Vec<thread::JoinHandle<()>>,
    make_input: impl Fn(SocketAddr, Vec<u8>) -> Input + Send + 'static,
) -> io::Result<()> {
    let mut allowed = Allowed::new(allow);
    threads.push(thread::Builder::new().name(name).spawn(move || {
        let mut buf = vec![0u8; 65536];
        let mut backoff = RecvBackoff::new();
        while !stop.load(Ordering::Relaxed) {
            let started = Instant::now();
            match s.recv_from(&mut buf) {
                Ok((_, from)) if !allowed.check(from) => {
                    backoff.reset();
                }
                Ok((n, from)) => {
                    backoff.reset();
                    let Some(data) = buf.get(..n) else {
                        continue;
                    };
                    if is_region_ping(data) {
                        let _ = s.send_to(data, from);
                    } else if matches!(
                        tx.try_send(make_input(from, data.to_vec())),
                        Err(mpsc::TrySendError::Disconnected(_))
                    ) {
                        break;
                    }
                }
                // Timeouts, and Windows' WSAECONNRESET after an ICMP
                // port-unreachable, are both just "nothing to read".
                Err(e) => backoff.on_err(&e, started.elapsed()),
            }
        }
    })?);
    Ok(())
}

fn spawn_udp_readers(
    sockets: Vec<Option<UdpSocket>>,
    opt: &Options,
    tx: &mpsc::SyncSender<Input>,
    stop: &Arc<AtomicBool>,
    threads: &mut Vec<thread::JoinHandle<()>>,
) -> io::Result<Vec<Option<UdpSocket>>> {
    let mut senders: Vec<Option<UdpSocket>> = Vec::new();
    for (i, s) in sockets.into_iter().enumerate() {
        let Some(s) = s else {
            senders.push(None);
            continue;
        };
        s.set_read_timeout(Some(Duration::from_millis(200)))?;
        let sender = s.try_clone()?;
        mark_own_udp_socket(&sender);
        senders.push(Some(sender));
        spawn_udp_reader_thread(
            s,
            format!("pp-photon-rx{i}"),
            opt.allow.clone(),
            tx.clone(),
            stop.clone(),
            threads,
            move |from, data| Input::Udp(i, from, data),
        )?;
    }
    Ok(senders)
}

/// Direct Chat FrontEnd UDP (5057) and Fusion STUN (3478): best effort.
fn spawn_aux_udp(
    opt: &Options,
    tx: &mpsc::SyncSender<Input>,
    stop: &Arc<AtomicBool>,
    threads: &mut Vec<thread::JoinHandle<()>>,
) -> io::Result<Option<UdpSocket>> {
    let mut chat_udp_sender = None;
    match UdpSocket::bind(SocketAddr::new(opt.bind, CHAT_UDP_PORT)) {
        Ok(s) => {
            if let Err(e) = s.set_read_timeout(Some(Duration::from_millis(200))) {
                (opt.log)(&format!(
                    "photon: Chat UDP port {CHAT_UDP_PORT} set_read_timeout failed ({e})"
                ));
            }
            if let Ok(sender) = s.try_clone() {
                mark_own_udp_socket(&sender);
                chat_udp_sender = Some(sender);
                spawn_udp_reader_thread(
                    s,
                    "pp-photon-chat-udp".into(),
                    opt.allow.clone(),
                    tx.clone(),
                    stop.clone(),
                    threads,
                    Input::ChatUdp,
                )?;
            }
        }
        Err(e) => {
            (opt.log)(&format!(
                "photon: Chat UDP port {CHAT_UDP_PORT} unavailable ({e}); skipping it"
            ));
        }
    }
    match UdpSocket::bind(SocketAddr::new(opt.bind, STUN_UDP_PORT)) {
        Ok(s) => {
            if let Err(e) = s.set_read_timeout(Some(Duration::from_millis(200))) {
                (opt.log)(&format!(
                    "photon: STUN UDP port {STUN_UDP_PORT} set_read_timeout failed ({e})"
                ));
            }
            let stop = stop.clone();
            let mut allowed = Allowed::new(opt.allow.clone());
            threads.push(thread::Builder::new().name("pp-photon-stun".into()).spawn(
                move || {
                    let mut buf = [0u8; 2048];
                    let mut backoff = RecvBackoff::new();
                    while !stop.load(Ordering::Relaxed) {
                        let started = Instant::now();
                        match s.recv_from(&mut buf) {
                            Ok((_, from)) if !allowed.check(from) => {
                                backoff.reset();
                            }
                            Ok((n, from)) => {
                                backoff.reset();
                                if let Some(pkt) = buf.get(..n)
                                    && let Some(reply) = stun_binding_response(pkt, from)
                                {
                                    let _ = s.send_to(&reply, from);
                                }
                            }
                            Err(e) => backoff.on_err(&e, started.elapsed()),
                        }
                    }
                },
            )?);
        }
        Err(e) => {
            (opt.log)(&format!(
                "photon: STUN UDP port {STUN_UDP_PORT} unavailable ({e}); skipping it"
            ));
        }
    }
    Ok(chat_udp_sender)
}

struct ListenerCtx<'a> {
    tx: &'a mpsc::SyncSender<Input>,
    stop: &'a Arc<AtomicBool>,
    active_conns: &'a Arc<AtomicUsize>,
    threads: &'a mut Vec<thread::JoinHandle<()>>,
}

fn spawn_stream_listeners<F>(
    opt: &Options,
    listen: Vec<(usize, u16)>,
    thread_prefix: &str,
    ctx: &mut ListenerCtx<'_>,
    on_err: impl Fn(u16, &io::Error) -> String,
    on_accept: F,
) -> io::Result<[u16; 3]>
where
    F: Fn(usize, SocketAddr, std::net::TcpStream, mpsc::SyncSender<Input>, ConnGuard) -> bool
        + Send
        + Sync
        + 'static,
{
    let mut ports = [0u16; 3];
    let on_accept = Arc::new(on_accept);
    for (r, want) in listen {
        let l = match TcpListener::bind(SocketAddr::new(opt.bind, want)) {
            Ok(l) => l,
            Err(e) => {
                (opt.log)(&on_err(want, &e));
                continue;
            }
        };
        if let Some(slot) = ports.get_mut(r)
            && *slot == 0
        {
            *slot = l.local_addr()?.port();
        }
        l.set_nonblocking(true)?;
        let (tx, stop, active) = (ctx.tx.clone(), ctx.stop.clone(), ctx.active_conns.clone());
        let mut allowed = Allowed::new(opt.allow.clone());
        let on_accept = on_accept.clone();
        ctx.threads.push(
            thread::Builder::new()
                .name(format!("{thread_prefix}{r}"))
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match l.accept() {
                            Ok((_, from)) if !allowed.check(from) => {}
                            Ok((s, from)) => {
                                let Some(guard) = try_acquire_conn(&active) else {
                                    drop(s);
                                    continue;
                                };
                                let _ = s.set_nonblocking(false);
                                let _ = s.set_nodelay(true);
                                let _ = s.set_write_timeout(Some(WRITE_TIMEOUT));
                                if !on_accept(r, from, s, tx.clone(), guard) {
                                    break;
                                }
                            }
                            Err(_) => thread::sleep(Duration::from_millis(50)),
                        }
                    }
                })?,
        );
    }
    Ok(ports)
}

/// TCP: best effort (a port taken by something else only loses that transport).
fn spawn_tcp_listeners(
    opt: &Options,
    tx: &mpsc::SyncSender<Input>,
    stop: &Arc<AtomicBool>,
    active_conns: &Arc<AtomicUsize>,
    threads: &mut Vec<thread::JoinHandle<()>>,
) -> io::Result<[u16; 3]> {
    let mut tcp_listen: Vec<(usize, u16)> = opt.tcp_ports.iter().copied().enumerate().collect();
    if opt.tcp_ports == TCP_PORTS {
        tcp_listen.push((1, CHAT_TCP_PORT));
    }
    let mut ctx = ListenerCtx {
        tx,
        stop,
        active_conns,
        threads,
    };
    spawn_stream_listeners(
        opt,
        tcp_listen,
        "pp-photon-tcp",
        &mut ctx,
        |want, e| {
            format!(
                "photon: TCP port {want} unavailable ({e}); Photon's TCP transport is off for that server"
            )
        },
        |r, from, s, tx, guard| {
            let Ok(w) = s.try_clone() else { return true };
            if tx.send(Input::TcpOpen(TCP_BASE + r, from, w)).is_err() {
                return false;
            }
            let tx_rx = tx.clone();
            if thread::Builder::new()
                .name("pp-photon-tcp-rx".into())
                .spawn(move || {
                    let _guard = guard;
                    read_tcp(TCP_BASE + r, from, s, tx_rx);
                })
                .is_err()
            {
                let _ = tx.send(Input::TcpClosed(TCP_BASE + r, from));
            }
            true
        },
    )
}

/// WebSocket: best effort too. Older Realtime clients dial the name server on 80.
fn spawn_ws_listeners(
    opt: &Options,
    start: Instant,
    tx: &mpsc::SyncSender<Input>,
    stop: &Arc<AtomicBool>,
    active_conns: &Arc<AtomicUsize>,
    threads: &mut Vec<thread::JoinHandle<()>>,
) -> io::Result<[u16; 3]> {
    let mut ws_listen: Vec<(usize, u16)> = opt.ws_ports.iter().copied().enumerate().collect();
    if opt.ws_ports == WS_PORTS {
        ws_listen.push((0, WS_NAME_PORT_OLD));
        ws_listen.push((1, CHAT_WS_PORT));
    }
    let mut ctx = ListenerCtx {
        tx,
        stop,
        active_conns,
        threads,
    };
    spawn_stream_listeners(
        opt,
        ws_listen,
        "pp-photon-ws",
        &mut ctx,
        |want, e| format!("photon: WebSocket port {want} unavailable ({e})"),
        move |r, from, s, tx, guard| {
            let _ = thread::Builder::new()
                .name("pp-photon-ws-rx".into())
                .spawn(move || {
                    let _guard = guard;
                    read_ws(r, from, s, tx, start);
                });
            true
        },
    )
}

fn run_server_loop(
    mut server: Server,
    mut udp_senders: UdpSenders,
    rx: mpsc::Receiver<Input>,
    start: Instant,
    stop: Arc<AtomicBool>,
    connections: Arc<AtomicUsize>,
    log: Arc<dyn Fn(&str) + Send + Sync>,
) {
    let now = || start.elapsed().as_millis() as i64;
    let mut adapters: HashMap<(usize, SocketAddr), Adapter> = HashMap::new();
    let mut adapter_keys: Vec<(usize, SocketAddr)> = Vec::new();
    let mut next = 0i64;
    let mut failures = 0u32;
    while !stop.load(Ordering::Relaxed) {
        let wait = (next - now()).clamp(1, 200) as u64;
        let input = match rx.recv_timeout(Duration::from_millis(wait)) {
            Ok(i) => Some(i),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let t = now();
        // What clients send is checked, and a mistake in that checking must not
        // be the end of the server for everyone: a panic costs the one message.
        let step = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(input) = input {
                handle_input(&mut server, &mut adapters, &mut udp_senders, input, t);
            }
            let t = now();
            if t >= next {
                let outs = server.tick(t);
                route(&mut server, &mut adapters, &udp_senders, outs, t);
                udp_senders.prune_chat_peers(|addr| server.has_conn(1, addr));
                // The adapters' own acks and pings.
                adapter_keys.clear();
                adapter_keys.extend(adapters.keys().copied());
                for &k in &adapter_keys {
                    let (dgs, dead) = adapters
                        .get_mut(&k)
                        .map(|a| {
                            (
                                a.peer.flush(t),
                                matches!(a.peer.state, State::Disconnected | State::TimedOut),
                            )
                        })
                        .unwrap_or_default();
                    if dead {
                        adapters.remove(&k);
                    }
                    feed(&mut server, &mut adapters, &udp_senders, k, dgs, t);
                }
                next = server.next_tick(t);
            }
        }));
        if step.is_err() {
            failures += 1;
            if failures <= 3 {
                log(
                    "photon: the server failed on a message and dropped it (the error is above, in the game's own output if it shows one)",
                );
            }
        }
        connections.store(server.connection_count(), Ordering::Relaxed);
    }
    log("photon: servers stopped");
}

fn handle_input(
    server: &mut Server,
    adapters: &mut HashMap<(usize, SocketAddr), Adapter>,
    udp_senders: &mut UdpSenders,
    input: Input,
    t: i64,
) {
    match input {
        Input::Udp(sock, from, data) => {
            if sock == 1 {
                udp_senders.chat_peers.remove(&from);
            }
            let outs = server.on_datagram(sock, from, &data, t);
            route(server, adapters, udp_senders, outs, t);
        }
        Input::ChatUdp(from, data) => {
            if udp_senders.chat_peers.len() >= 1024 {
                udp_senders.prune_chat_peers(|addr| server.has_conn(1, addr));
            }
            let outs = server.on_datagram(1, from, &data, t);
            if server.has_conn(1, from) {
                udp_senders.chat_peers.insert(from);
            }
            route(server, adapters, udp_senders, outs, t);
        }
        Input::TcpOpen(sock, from, stream) => {
            if let Some(mut old) = adapters.remove(&(sock, from)) {
                let old_dgs = old.peer.disconnect(t);
                feed(server, adapters, udp_senders, (sock, from), old_dgs, t);
            }
            let challenge = random_u32();
            let mut a = Adapter::new(Peer::connect(challenge, 255, t), stream, false, false);
            let dgs = a.peer.flush(t);
            adapters.insert((sock, from), a);
            feed(server, adapters, udp_senders, (sock, from), dgs, t);
        }
        Input::WsOpen(sock, from, stream, made_init) => {
            if let Some(mut old) = adapters.remove(&(sock, from)) {
                let old_dgs = old.peer.disconnect(t);
                feed(server, adapters, udp_senders, (sock, from), old_dgs, t);
            }
            let challenge = random_u32();
            let mut a = Adapter::new(
                Peer::connect(challenge, 255, t),
                stream,
                is_ws(sock),
                made_init,
            );
            let dgs = a.peer.flush(t);
            adapters.insert((sock, from), a);
            feed(server, adapters, udp_senders, (sock, from), dgs, t);
        }
        Input::Write(sock, from, bytes) => {
            if let Some(a) = adapters.get_mut(&(sock, from)) {
                a.put(&bytes);
            }
        }
        Input::TcpFrame(sock, from, channel, reliable, msg) => {
            // A client the server has let go of is hung up on: what it sends
            // goes nowhere, and kept for later it would pile up unbounded.
            let dgs = match adapters.get_mut(&(sock, from)) {
                Some(a) if matches!(a.peer.state, State::Disconnected | State::TimedOut) => {
                    let _ = a.stream.shutdown(std::net::Shutdown::Both);
                    adapters.remove(&(sock, from));
                    Vec::new()
                }
                Some(a) => {
                    if a.peer.state == State::Connected {
                        a.peer.send(channel, &msg, reliable, false);
                    } else if a.queued.len() < QUEUED_MAX {
                        a.queued.push((channel, reliable, msg));
                    }
                    a.peer.flush(t)
                }
                None => Vec::new(),
            };
            feed(server, adapters, udp_senders, (sock, from), dgs, t);
        }
        Input::TcpPing(sock, from, client_time) => {
            if let Some(a) = adapters.get_mut(&(sock, from)) {
                let mut r = [0u8; 9];
                r[0] = 0xF0;
                r[1..5].copy_from_slice(&(t as i32).to_be_bytes());
                r[5..9].copy_from_slice(&client_time);
                a.put(&r);
            }
        }
        Input::TcpClosed(sock, from) => {
            if let Some(mut a) = adapters.remove(&(sock, from)) {
                let _ = a.stream.shutdown(std::net::Shutdown::Both);
                let dgs = a.peer.disconnect(t);
                feed(server, adapters, udp_senders, (sock, from), dgs, t);
            }
        }
    }
}

fn log_started(opt: &Options, ports: &[[u16; 3]; 2], tcp_ports: &[u16; 3], ws_ports: &[u16; 3]) {
    let mut roles: Vec<String> = ports
        .iter()
        .flatten()
        .copied()
        .enumerate()
        .filter(|&(_, p)| p != 0)
        .map(|(i, p)| format!("{} {p}", socket_role(i).0.label()))
        .collect();
    roles.extend(
        tcp_ports
            .iter()
            .copied()
            .enumerate()
            .filter(|&(_, p)| p != 0)
            .map(|(r, p)| format!("{} TCP {p}", socket_role(r).0.label())),
    );
    roles.extend(
        ws_ports
            .iter()
            .copied()
            .enumerate()
            .filter(|&(_, p)| p != 0)
            .map(|(r, p)| format!("{} WebSocket {p}", socket_role(r).0.label())),
    );
    (opt.log)(&format!(
        "photon: serving on {} ({})",
        opt.bind,
        roles.join(", ")
    ));
}

fn random_u32() -> u32 {
    let mut buf = [0u8; 4];
    let rand = crate::util::crypto::random_bytes(4);
    let n = rand.len().min(buf.len());
    if let (Some(dst), Some(src)) = (buf.get_mut(..n), rand.get(..n)) {
        dst.copy_from_slice(src);
    }
    u32::from_le_bytes(buf)
}

#[cfg(test)]
mod tests;
