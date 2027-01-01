//! Local XMPP (`ejabberd` / RFC 6120) stand-in for Gearbox SHiFT / Bifrost messaging
//! (`chat.services.gearboxsoftware.com`), bridged over PeerParty's LAN engine.
//!
//! Gearbox's Bifrost SDK uses `libstrophe` over TCP + STARTTLS (advertised by Discovery's
//! `Chat` service config via `EndpointUrl` and `EndpointPort`) for:
//! - Friend presence and roster updates (`jabber:iq:roster`, `<presence/>`)
//! - MUC lobby rooms (`@hangouts.chat.services.gearboxsoftware.com`, XEP-0045)
//! - Room invites, chat messages, and WebRTC ICE / P2P signaling (`<message/>`)
//!
//! Each process binds an ephemeral port on its own loopback IP (`127.80.x.y:0`, registered
//! with `peerparty_core::own::tcp`) and advertises that exact port in Discovery so multiple
//! local copies (split-screen / multi-instance) never collide. Cross-peer stanzas travel
//! reliably over PeerParty's LAN channel (`XMPP_SOCKET`).

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::{Packet, PeerId};

use crate::host::https::tls::{self, TlsConn};
use crate::log;

use super::account;
use super::trace;

#[path = "xmpp_stanza.rs"]
mod stanza;
#[path = "xmpp_xml.rs"]
mod xml;
use stanza::{Action, format_incoming_lan_stanza, handle_stanza, sync_peer_presence};
#[cfg(test)]
use stanza::{is_hangouts_jid, push_roster_item};
use xml::MAX_STANZA_LEN;
pub use xml::{XmlEvent, extract_attr, next_xml_event, xml_escape};
#[cfg(test)]
use xml::{extract_element_text, rewrite_from_and_to, strip_attr};

/// PeerParty LAN channel socket name carrying relayed XMPP stanzas between peers.
pub const XMPP_SOCKET: &str = "shift:xmpp";

/// Default XMPP user domain advertised in Discovery's `Chat` service config.
pub const XMPP_DOMAIN: &str = "chat.services.gearboxsoftware.com";
/// Default XMPP MUC/hangouts domain advertised in Discovery's `Chat` service config.
pub const XMPP_HANGOUTS_DOMAIN: &str = "hangouts.chat.services.gearboxsoftware.com";

const MAX_CONNS: usize = 8;
const MAX_XMPP_BUF: usize = 128 * 1024;
const MAX_ROOMS: usize = 16;
const READ_POLL: Duration = Duration::from_millis(80);
const PEER_SYNC_EVERY: Duration = Duration::from_secs(2);

static SERVER_PORT: OnceLock<Option<u16>> = OnceLock::new();
static STUN_PORT: OnceLock<Option<u16>> = OnceLock::new();
static NEXT_CONN_GEN: AtomicU64 = AtomicU64::new(0);
static PRIMARY_CONN_GEN: AtomicU64 = AtomicU64::new(0);

struct PrimaryConnGuard(u64);

impl Drop for PrimaryConnGuard {
    fn drop(&mut self) {
        let _ = PRIMARY_CONN_GEN.compare_exchange(self.0, 0, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// Starts the local XMPP server (once) on this process's loopback address and returns its
/// bound port so Discovery can advertise it in `Chat.EndpointPort`.
pub fn port() -> Option<u16> {
    *SERVER_PORT.get_or_init(|| {
        let ip = crate::host::https::server()?;
        start_on(ip)
    })
}

/// Starts a lightweight local RFC 5389 STUN Binding responder (once) on this process's
/// loopback address and returns its UDP port for `Crossroad.GlobalXirsysPort`.
pub fn stun_port() -> Option<u16> {
    *STUN_PORT.get_or_init(|| {
        let ip = crate::host::https::server()?;
        start_stun_on(ip)
    })
}

fn start_stun_on(ip: Ipv4Addr) -> Option<u16> {
    let sock = match UdpSocket::bind(SocketAddrV4::new(ip, 0)) {
        Ok(s) => s,
        Err(e) => {
            log!("shift stun: could not bind {ip}:0: {e}");
            return None;
        }
    };
    let port = sock.local_addr().ok()?.port();
    if let Err(err) = std::thread::Builder::new()
        .name("peerparty-shift-stun".into())
        .spawn(move || {
            let mut buf = [0u8; 1500];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf) else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                let packet = buf.get(..n).unwrap_or(&[]);
                if let Some(resp) = stun_binding_response(packet, from) {
                    let sent = sock.send_to(&resp, from);
                    if trace::enabled() {
                        log!(
                            "shift stun: binding request ({n}B) from port {} -> reply {:?}",
                            from.port(),
                            sent
                        );
                    }
                } else if trace::enabled() {
                    log!(
                        "shift stun: ignored udp packet ({n}B) from port {} head={:02x?}",
                        from.port(),
                        buf.get(..n.min(8)).unwrap_or(&[])
                    );
                }
            }
        })
    {
        log!("shift stun: failed to spawn peerparty-shift-stun thread: {err}");
        return None;
    }
    peerparty_core::own::udp(port).forever();
    log!("shift stun: listening on {ip}:{port} (for stun.services.gearboxsoftware.com)");
    Some(port)
}

/// Builds an RFC 5389 Binding Success Response (`0x0101`) with `XOR-MAPPED-ADDRESS` and
/// `MAPPED-ADDRESS` for an IPv4 STUN Binding Request (`0x0001`).
pub fn stun_binding_response(req: &[u8], from: SocketAddr) -> Option<Vec<u8>> {
    const MAGIC: u32 = 0x2112_A442;
    let hdr = req.first_chunk::<20>()?;
    let &[t0, t1, _, _, m0, m1, m2, m3, ..] = hdr;
    if t0 != 0x00 || t1 != 0x01 || u32::from_be_bytes([m0, m1, m2, m3]) != MAGIC {
        return None;
    }
    let magic_and_tx = req.get(4..20)?;
    let SocketAddr::V4(v4) = from else {
        return None;
    };
    let port = v4.port();
    let ip_bytes = v4.ip().octets();
    let xport = port ^ ((MAGIC >> 16) as u16);
    let magic_bytes = MAGIC.to_be_bytes();
    let xip = [
        ip_bytes[0] ^ magic_bytes[0],
        ip_bytes[1] ^ magic_bytes[1],
        ip_bytes[2] ^ magic_bytes[2],
        ip_bytes[3] ^ magic_bytes[3],
    ];
    // 20-byte header + 12-byte XOR-MAPPED-ADDRESS + 12-byte MAPPED-ADDRESS = 44 bytes.
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(&[0x01, 0x01]); // Binding Success Response
    out.extend_from_slice(&24u16.to_be_bytes()); // payload length
    out.extend_from_slice(magic_and_tx); // magic cookie + 12-byte transaction ID
    // XOR-MAPPED-ADDRESS (0x0020)
    out.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01]);
    out.extend_from_slice(&xport.to_be_bytes());
    out.extend_from_slice(&xip);
    // MAPPED-ADDRESS (0x0001)
    out.extend_from_slice(&[0x00, 0x01, 0x00, 0x08, 0x00, 0x01]);
    out.extend_from_slice(&port.to_be_bytes());
    out.extend_from_slice(&ip_bytes);
    Some(out)
}

fn start_on(ip: Ipv4Addr) -> Option<u16> {
    let listener = match TcpListener::bind(SocketAddrV4::new(ip, 0)) {
        Ok(l) => l,
        Err(e) => {
            log!("shift xmpp: failed to bind on {ip}:0: {e}");
            return None;
        }
    };
    let bound_port = listener.local_addr().ok()?.port();
    peerparty_core::own::tcp(bound_port).forever();
    log!("shift xmpp: listening on {ip}:{bound_port} (for {XMPP_DOMAIN})");

    let spawned = std::thread::Builder::new()
        .name("peerparty-shift-xmpp".into())
        .spawn(move || {
            static OPEN: AtomicUsize = AtomicUsize::new(0);
            for conn in listener.incoming() {
                let Ok(sock) = conn else { continue };
                if OPEN
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                        (n < MAX_CONNS).then_some(n + 1)
                    })
                    .is_err()
                {
                    log!("shift xmpp: connection limit ({MAX_CONNS}) reached; dropping");
                    continue;
                }
                struct Guard;
                impl Drop for Guard {
                    fn drop(&mut self) {
                        OPEN.fetch_sub(1, Ordering::Release);
                    }
                }
                let guard = Guard;
                let res = std::thread::Builder::new()
                    .name("peerparty-shift-xmpp-conn".into())
                    .spawn(move || {
                        let _g = guard;
                        serve_tcp(sock);
                    });
                if res.is_err() {
                    log!("shift xmpp: failed to spawn connection thread");
                }
            }
        });
    if spawned.is_err() {
        log!("shift xmpp: failed to spawn accept thread");
        return None;
    }
    Some(bound_port)
}

enum XmppTransport {
    Plain(TcpStream),
    Tls(Box<dyn TlsConn>),
}

impl XmppTransport {
    fn set_read_timeout(&self, dur: Option<Duration>) {
        match self {
            Self::Plain(s) => {
                let _ = s.set_read_timeout(dur);
            }
            Self::Tls(t) => {
                let _ = t.set_read_timeout(dur);
            }
        }
    }

    fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }

    fn upgrade_tls(self) -> io::Result<Self> {
        match self {
            Self::Plain(sock) => {
                let _ = sock.set_read_timeout(Some(Duration::from_secs(15)));
                let tls = tls::accept(sock)?;
                let _ = tls.set_read_timeout(Some(READ_POLL));
                Ok(Self::Tls(tls))
            }
            Self::Tls(t) => Ok(Self::Tls(t)),
        }
    }
}

impl Read for XmppTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(t) => t.read(buf),
        }
    }
}

impl Write for XmppTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(t) => t.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(t) => t.flush(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Init,
    Authed,
    Bound,
}

struct SessionState {
    stage: Stage,
    tls_active: bool,
    authed_user: String,
    full_jid: String,
    bare_jid: String,
    rooms: HashMap<String, String>,
    known_online: HashSet<PeerId>,
    initial_presence_sent: bool,
    last_presence: Option<String>,
}

impl SessionState {
    fn new() -> Self {
        let (me, _) = account::current_identity();
        let user = format!("shift_{}", account::shift_id_str(me));
        let bare = format!("{user}@{XMPP_DOMAIN}");
        let mut full = String::with_capacity(bare.len() + "/peerparty".len());
        full.push_str(&bare);
        full.push_str("/peerparty");
        Self {
            stage: Stage::Init,
            tls_active: false,
            authed_user: user,
            full_jid: full,
            bare_jid: bare,
            rooms: HashMap::new(),
            known_online: HashSet::new(),
            initial_presence_sent: false,
            last_presence: None,
        }
    }
}

fn serve_tcp(sock: TcpStream) {
    let conn_gen = NEXT_CONN_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let _primary_guard = PrimaryConnGuard(conn_gen);
    let mut claimed_primary = false;
    let _ = sock.set_nodelay(true);
    let _ = sock.set_read_timeout(Some(READ_POLL));
    let mut transport = XmppTransport::Plain(sock);
    let mut state = SessionState::new();
    let mut buf = Vec::with_capacity(4096);
    let mut rx_batch: Vec<Packet> = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut last_peer_sync = Instant::now();

    log!("shift xmpp: client connected");

    loop {
        while let Some(ev) = next_xml_event(&mut buf) {
            match ev {
                XmlEvent::StreamOpen => {
                    let reply = stream_open_reply(&state);
                    if write_xml(&mut transport, &reply).is_err() {
                        return;
                    }
                }
                XmlEvent::StreamClose => {
                    let _ = write_xml(&mut transport, "</stream:stream>");
                    log!("shift xmpp: stream closed by client jid={}", state.full_jid);
                    return;
                }
                XmlEvent::Stanza(xml) => {
                    if xml.len() > MAX_STANZA_LEN {
                        log!("shift xmpp: closing oversized stanza ({} bytes)", xml.len());
                        let _ = write_xml(&mut transport, "</stream:stream>");
                        return;
                    }
                    if trace::enabled() {
                        log!(
                            "shift xmpp rx: {}",
                            trace::redact_body(xml.as_bytes(), trace::GAP_BODY_MAX)
                        );
                    }
                    match handle_stanza(&mut state, &xml) {
                        Action::Reply(out) => {
                            if !out.is_empty() && write_xml(&mut transport, &out).is_err() {
                                return;
                            }
                        }
                        Action::StartTls => {
                            if transport.is_tls() {
                                continue;
                            }
                            if write_xml(
                                &mut transport,
                                "<proceed xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>",
                            )
                            .is_err()
                            {
                                return;
                            }
                            match transport.upgrade_tls() {
                                Ok(tls) => {
                                    transport = tls;
                                    state.tls_active = true;
                                    buf.clear();
                                    log!("shift xmpp: STARTTLS handshake succeeded");
                                }
                                Err(e) => {
                                    log!("shift xmpp: STARTTLS handshake failed: {e}");
                                    return;
                                }
                            }
                        }
                        Action::Close => {
                            let _ = write_xml(&mut transport, "</stream:stream>");
                            return;
                        }
                    }
                }
                XmlEvent::Invalid => {
                    log!("shift xmpp: malformed or deeply nested XML; closing");
                    let _ = write_xml(&mut transport, "</stream:stream>");
                    return;
                }
            }
        }

        if buf.len() > MAX_XMPP_BUF {
            log!("shift xmpp: buffer limit exceeded; closing");
            let _ = write_xml(&mut transport, "</stream:stream>");
            return;
        }

        // Drain relayed XMPP stanzas arriving from PeerParty LAN peers only on the
        // newest active bound connection so unbound probes or failed reconnects cannot
        // steal stanzas or permanently stall an existing bound session.
        if state.stage == Stage::Bound {
            if !claimed_primary {
                claimed_primary = true;
                PRIMARY_CONN_GEN.store(conn_gen, Ordering::Relaxed);
                crate::host::net::subscribe(crate::host::net::Front::Shift);
            } else {
                let _ = PRIMARY_CONN_GEN.compare_exchange(
                    0,
                    conn_gen,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
            }
        }
        if state.stage == Stage::Bound
            && PRIMARY_CONN_GEN.load(Ordering::Relaxed) == conn_gen
            && let Some(lan) = crate::host::net::lan()
        {
            const PUMP_BATCH: usize = 64;
            drain_chan_requests(lan);
            while lan.receive_batch_where_channel(
                PUMP_BATCH,
                |_, s| s == XMPP_SOCKET,
                &mut rx_batch,
            ) > 0
            {
                for pkt in rx_batch.drain(..) {
                    if !lan.knows(pkt.peer) || pkt.data.len() > MAX_STANZA_LEN {
                        continue;
                    }
                    if let Some(stanza) = format_incoming_lan_stanza(&state, pkt.peer, &pkt.data)
                        && write_xml(&mut transport, &stanza).is_err()
                    {
                        return;
                    }
                }
            }
            if state.initial_presence_sent && last_peer_sync.elapsed() >= PEER_SYNC_EVERY {
                last_peer_sync = Instant::now();
                let delta = sync_peer_presence(&mut state, lan);
                if !delta.is_empty() && write_xml(&mut transport, &delta).is_err() {
                    return;
                }
            }
        }

        transport.set_read_timeout(Some(READ_POLL));
        match transport.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                if let Some(data) = chunk.get(..n) {
                    buf.extend_from_slice(data);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return,
        }
    }
}

/// Returns whether `ev` is an incoming LAN channel request for [`XMPP_SOCKET`].
pub(super) fn is_xmpp_chan_request(ev: &peerparty_core::Event) -> bool {
    matches!(ev, peerparty_core::Event::ChanRequest { socket, .. } if socket == XMPP_SOCKET)
}

/// Returns the `(peer, socket)` to accept when `ev` is an [`XMPP_SOCKET`] request
/// for a peer known to the LAN.
pub(super) fn chan_request_to_accept(
    ev: &peerparty_core::Event,
    knows_peer: impl FnOnce(PeerId) -> bool,
) -> Option<(PeerId, &str)> {
    if let peerparty_core::Event::ChanRequest { peer, socket } = ev
        && socket == XMPP_SOCKET
        && knows_peer(*peer)
    {
        Some((*peer, socket.as_str()))
    } else {
        None
    }
}

/// Drains pending [`XMPP_SOCKET`] channel requests from `Front::Shift` and accepts
/// them for known peers, leaving lobby search/join events queued for `session.rs`.
fn drain_chan_requests(lan: &peerparty_core::Lan) {
    while let Some(ev) =
        crate::host::net::take_one(crate::host::net::Front::Shift, is_xmpp_chan_request, |e| {
            matches!(
                e,
                peerparty_core::Event::SearchDone { .. } | peerparty_core::Event::JoinDone { .. }
            )
        })
    {
        if let Some((peer, socket)) = chan_request_to_accept(&ev, |p| lan.knows(p)) {
            lan.accept(peer, socket);
        }
    }
}

fn write_xml<W: Write>(w: &mut W, xml: &str) -> io::Result<()> {
    if trace::enabled() {
        log!(
            "shift xmpp tx: {}",
            trace::redact_body(xml.as_bytes(), trace::GAP_BODY_MAX)
        );
    }
    w.write_all(xml.as_bytes())?;
    w.flush()
}

fn stream_open_reply(state: &SessionState) -> String {
    let features = match state.stage {
        Stage::Init => {
            if !state.tls_active {
                "<stream:features>\
                 <starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>\
                 <mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'>\
                 <mechanism>PLAIN</mechanism>\
                 </mechanisms>\
                 </stream:features>"
            } else {
                "<stream:features>\
                 <mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'>\
                 <mechanism>PLAIN</mechanism>\
                 </mechanisms>\
                 </stream:features>"
            }
        }
        Stage::Authed | Stage::Bound => {
            "<stream:features>\
             <bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/>\
             <session xmlns='urn:ietf:params:xml:ns:xmpp-session'/>\
             </stream:features>"
        }
    };
    format!(
        "<?xml version='1.0'?>\
         <stream:stream from='{XMPP_DOMAIN}' id='pp-xmpp-1' version='1.0' xml:lang='en' \
         xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams'>{features}"
    )
}

/// Returns the bare XMPP JID (`shift_<id>@<domain>`) for a peer.
pub fn peer_bare_jid(peer: PeerId) -> String {
    format!("shift_{}@{XMPP_DOMAIN}", account::shift_id_str(peer))
}

/// Returns the full XMPP JID (`shift_<id>@<domain>/peerparty`) for a peer.
pub fn peer_full_jid(peer: PeerId) -> String {
    format!(
        "shift_{}@{XMPP_DOMAIN}/peerparty",
        account::shift_id_str(peer)
    )
}

#[cfg(test)]
#[path = "xmpp_tests.rs"]
mod tests;
