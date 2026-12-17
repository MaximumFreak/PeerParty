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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::PeerId;

use crate::host::https::tls::{self, TlsConn};
use crate::log;

use super::account;
use super::trace;

/// PeerParty LAN channel socket name carrying relayed XMPP stanzas between peers.
pub const XMPP_SOCKET: &str = "shift:xmpp";

/// Default XMPP user domain advertised in Discovery's `Chat` service config.
pub const XMPP_DOMAIN: &str = "chat.services.gearboxsoftware.com";
/// Default XMPP MUC/hangouts domain advertised in Discovery's `Chat` service config.
pub const XMPP_HANGOUTS_DOMAIN: &str = "hangouts.chat.services.gearboxsoftware.com";

const MAX_CONNS: usize = 8;
const MAX_XMPP_BUF: usize = 128 * 1024;
const MAX_STANZA_LEN: usize = 64 * 1024;
const MAX_XML_DEPTH: usize = 32;
const MAX_ROOMS: usize = 16;
const READ_POLL: Duration = Duration::from_millis(80);
const PEER_SYNC_EVERY: Duration = Duration::from_secs(2);

static SERVER_PORT: OnceLock<Option<u16>> = OnceLock::new();
static STUN_PORT: OnceLock<Option<u16>> = OnceLock::new();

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
    peerparty_core::own::udp(port).forever();
    log!("shift stun: listening on {ip}:{port} (for stun.services.gearboxsoftware.com)");
    let _ = std::thread::Builder::new()
        .name("peerparty-shift-stun".into())
        .spawn(move || {
            let mut buf = [0u8; 1500];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf) else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                if let Some(resp) = stun_binding_response(&buf[..n], from) {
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
                        &buf[..n.min(8)]
                    );
                }
            }
        });
    Some(port)
}

/// Builds an RFC 5389 Binding Success Response (`0x0101`) with `XOR-MAPPED-ADDRESS` and
/// `MAPPED-ADDRESS` for an IPv4 STUN Binding Request (`0x0001`).
pub fn stun_binding_response(req: &[u8], from: SocketAddr) -> Option<Vec<u8>> {
    const MAGIC: u32 = 0x2112_A442;
    if req.len() < 20 || req[0] != 0x00 || req[1] != 0x01 {
        return None;
    }
    if u32::from_be_bytes([req[4], req[5], req[6], req[7]]) != MAGIC {
        return None;
    }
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
    out.extend_from_slice(&req[4..20]); // magic cookie + 12-byte transaction ID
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
                if OPEN.load(Ordering::SeqCst) >= MAX_CONNS {
                    log!("shift xmpp: connection limit ({MAX_CONNS}) reached; dropping");
                    continue;
                }
                OPEN.fetch_add(1, Ordering::SeqCst);
                let res = std::thread::Builder::new()
                    .name("peerparty-shift-xmpp-conn".into())
                    .spawn(move || {
                        struct Guard;
                        impl Drop for Guard {
                            fn drop(&mut self) {
                                OPEN.fetch_sub(1, Ordering::SeqCst);
                            }
                        }
                        let _g = Guard;
                        serve_tcp(sock);
                    });
                if res.is_err() {
                    OPEN.fetch_sub(1, Ordering::SeqCst);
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
        let full = format!("{bare}/peerparty");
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
    let _ = sock.set_nodelay(true);
    let _ = sock.set_read_timeout(Some(READ_POLL));
    let mut transport = XmppTransport::Plain(sock);
    let mut state = SessionState::new();
    let mut buf = Vec::with_capacity(4096);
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

        // Drain relayed XMPP stanzas arriving from PeerParty LAN peers.
        if state.stage == Stage::Bound
            && let Some(lan) = crate::host::net::lan()
        {
            while let Some(pkt) = lan.receive_where(None, |s| s == XMPP_SOCKET) {
                if !lan.knows(pkt.peer) || pkt.data.len() > MAX_STANZA_LEN {
                    continue;
                }
                if let Some(stanza) = format_incoming_lan_stanza(&state, pkt.peer, &pkt.data)
                    && write_xml(&mut transport, &stanza).is_err()
                {
                    return;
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
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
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
    let head = format!(
        "<?xml version='1.0'?>\
         <stream:stream from='{XMPP_DOMAIN}' id='pp-xmpp-1' version='1.0' xml:lang='en' \
         xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams'>"
    );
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
    format!("{head}{features}")
}

enum Action {
    Reply(String),
    StartTls,
    Close,
}

fn handle_stanza(state: &mut SessionState, xml: &str) -> Action {
    let tag = root_tag_name(xml);
    match tag {
        "starttls" => Action::StartTls,
        "auth" => {
            if let Some(user) = parse_sasl_plain_user(xml)
                && !user.is_empty()
                && user.len() <= 128
            {
                let sanitized = sanitize_jid_node(&user);
                if !sanitized.is_empty() {
                    state.authed_user = sanitized;
                    state.bare_jid = format!("{}@{XMPP_DOMAIN}", state.authed_user);
                    state.full_jid = format!("{}/peerparty", state.bare_jid);
                }
            }
            state.stage = Stage::Authed;
            log!(
                "shift xmpp: SASL PLAIN authenticated user={}",
                state.authed_user
            );
            Action::Reply("<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>".into())
        }
        "iq" => Action::Reply(handle_iq(state, xml)),
        "presence" => Action::Reply(handle_presence(state, xml)),
        "message" => Action::Reply(handle_message(state, xml)),
        "close" => Action::Close,
        _ => Action::Reply(String::new()),
    }
}

fn handle_iq(state: &mut SessionState, xml: &str) -> String {
    let id = xml_escape(&extract_attr(xml, "id").unwrap_or_else(|| "pp-iq".into()));
    let iq_type = extract_attr(xml, "type").unwrap_or_default();

    if iq_type.eq_ignore_ascii_case("result") || iq_type.eq_ignore_ascii_case("error") {
        return String::new();
    }

    if xml.contains("urn:ietf:params:xml:ns:xmpp-bind") {
        let resource = extract_element_text(xml, "resource")
            .map(|r| sanitize_jid_resource(&r))
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "peerparty".into());
        state.full_jid = format!("{}/{resource}", state.bare_jid);
        state.stage = Stage::Bound;
        log!("shift xmpp: bound jid={}", state.full_jid);
        return format!(
            "<iq type='result' id='{id}'>\
             <bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'>\
             <jid>{}</jid>\
             </bind></iq>",
            xml_escape(&state.full_jid)
        );
    }

    if xml.contains("urn:ietf:params:xml:ns:xmpp-session") {
        return format!("<iq type='result' id='{id}'/>");
    }

    if xml.contains("urn:xmpp:ping") {
        return format!(
            "<iq type='result' id='{id}' from='{XMPP_DOMAIN}' to='{}'/>",
            xml_escape(&state.full_jid)
        );
    }

    if xml.contains("jabber:iq:roster") {
        let mut items = String::new();
        if let Some(lan) = crate::host::net::lan() {
            for (peer, name) in lan.peers().into_iter().take(64) {
                if !lan.knows(peer) {
                    continue;
                }
                let jid = peer_bare_jid(peer);
                items.push_str(&format!(
                    "<item jid='{}' name='{}' subscription='both'/>",
                    xml_escape(&jid),
                    xml_escape(&name)
                ));
            }
        }
        return format!(
            "<iq type='result' id='{id}' to='{}'>\
             <query xmlns='jabber:iq:roster'>{items}</query></iq>",
            xml_escape(&state.full_jid)
        );
    }

    // Acknowledge MUC owner / disco / pubsub / custom IQ queries so the client never stalls.
    let from_attr = extract_attr(xml, "to")
        .map(|t| format!(" from='{}'", xml_escape(&t)))
        .unwrap_or_else(|| format!(" from='{XMPP_DOMAIN}'"));
    format!(
        "<iq type='result' id='{id}'{from_attr} to='{}'/>",
        xml_escape(&state.full_jid)
    )
}

fn handle_presence(state: &mut SessionState, xml: &str) -> String {
    let to = extract_attr(xml, "to").unwrap_or_default();
    let ptype = extract_attr(xml, "type").unwrap_or_default();

    // MUC / hangout room presence (`room@hangouts.chat.services.gearboxsoftware.com/nick`).
    if to
        .to_ascii_lowercase()
        .contains(&format!("@{XMPP_HANGOUTS_DOMAIN}"))
    {
        return handle_muc_presence(state, &to, &ptype, xml);
    }

    // General user presence update.
    if ptype.eq_ignore_ascii_case("probe") {
        // Answer presence probes for known LAN peers immediately.
        if let Some(peer) = resolve_peer_by_jid(&to) {
            return format!(
                "<presence from='{}' to='{}'/>",
                xml_escape(&peer_full_jid(peer)),
                xml_escape(&state.full_jid)
            );
        }
        return String::new();
    }

    // Relay our presence stanza to all known LAN peers and remember it for peers who join later.
    let outgoing = stamp_from(xml, &state.full_jid);
    if ptype.eq_ignore_ascii_case("unavailable") {
        state.last_presence = None;
    } else {
        state.last_presence = Some(outgoing.clone());
    }
    broadcast_to_lan(outgoing.as_bytes());

    // Echo available presence back to the sender preserving `id="..."` and stamping the
    // bare JID in `from` so Bifrost's presence-response matcher recognises the ACK and
    // marks messaging as initialized.
    let mut reply = String::new();
    if !ptype.eq_ignore_ascii_case("unavailable") {
        reply.push_str(&rewrite_from_and_to(xml, &state.bare_jid, &state.full_jid));
    }
    if !state.initial_presence_sent {
        state.initial_presence_sent = true;
        if let Some(lan) = crate::host::net::lan() {
            reply.push_str(&sync_peer_presence(state, lan));
        }
    }
    reply
}

fn handle_muc_presence(state: &mut SessionState, to: &str, ptype: &str, xml: &str) -> String {
    let (room_jid, nick) = match to.split_once('/') {
        Some((r, n)) if !n.is_empty() => (r.to_string(), n.to_string()),
        _ => (to.to_string(), state.authed_user.clone()),
    };
    let room_key = room_jid.to_ascii_lowercase();

    if ptype.eq_ignore_ascii_case("unavailable") {
        state.rooms.remove(&room_key);
        let leave = format!(
            "<presence type='unavailable' from='{}/{}' to='{}'>\
             <x xmlns='http://jabber.org/protocol/muc#user'>\
             <item affiliation='none' role='none' jid='{}'/>\
             <status code='110'/>\
             </x></presence>",
            xml_escape(&room_jid),
            xml_escape(&nick),
            xml_escape(&state.full_jid),
            xml_escape(&state.full_jid)
        );
        broadcast_to_lan(stamp_from(xml, &state.full_jid).as_bytes());
        return leave;
    }

    if state.rooms.len() < MAX_ROOMS || state.rooms.contains_key(&room_key) {
        state.rooms.insert(room_key, nick.clone());
    }

    // Notify peers over LAN about our room join.
    broadcast_to_lan(stamp_from(xml, &state.full_jid).as_bytes());

    // Build occupant list (peers in matching LAN lobby if any, plus self with status 110).
    let mut out = String::new();
    let room_node = room_jid.split('@').next().unwrap_or_default();
    if let Some(lan) = crate::host::net::lan()
        && let Some(lobby) = lan.lobby(room_node)
    {
        for m in lobby.members.iter().take(16) {
            if m.id == lan.me() {
                continue;
            }
            let peer_nick = format!("shift_{}", account::shift_id_str(m.id));
            let pjid = peer_full_jid(m.id);
            out.push_str(&format!(
                "<presence from='{}/{}' to='{}'>\
                 <x xmlns='http://jabber.org/protocol/muc#user'>\
                 <item affiliation='member' role='participant' jid='{}'/>\
                 </x></presence>",
                xml_escape(&room_jid),
                xml_escape(&peer_nick),
                xml_escape(&state.full_jid),
                xml_escape(&pjid)
            ));
        }
    }
    out.push_str(&format!(
        "<presence from='{}/{}' to='{}'>\
         <x xmlns='http://jabber.org/protocol/muc#user'>\
         <item affiliation='owner' role='moderator' jid='{}'/>\
         <status code='110'/>\
         </x></presence>",
        xml_escape(&room_jid),
        xml_escape(&nick),
        xml_escape(&state.full_jid),
        xml_escape(&state.full_jid)
    ));
    out
}

fn handle_message(state: &mut SessionState, xml: &str) -> String {
    let to = extract_attr(xml, "to").unwrap_or_default();
    let mtype = extract_attr(xml, "type").unwrap_or_default();
    let outgoing = stamp_from(xml, &state.full_jid);

    // MUC room groupchat message -> broadcast to LAN peers and echo back to sender.
    if to
        .to_ascii_lowercase()
        .contains(&format!("@{XMPP_HANGOUTS_DOMAIN}"))
    {
        broadcast_to_lan(outgoing.as_bytes());
        if mtype.eq_ignore_ascii_case("groupchat") {
            let room_bare = to.split('/').next().unwrap_or(&to);
            let room_key = room_bare.to_ascii_lowercase();
            let nick = state
                .rooms
                .get(&room_key)
                .map(String::as_str)
                .unwrap_or(&state.authed_user);
            let from_room = format!("{room_bare}/{nick}");
            return rewrite_from_and_to(xml, &from_room, &state.full_jid);
        }
        return String::new();
    }

    // Direct message / invite / WebRTC ICE signaling (`icedata`, `p2pevent`) to a peer JID.
    if let Some(peer) = resolve_peer_by_jid(&to) {
        if let Some(lan) = crate::host::net::lan() {
            lan.accept(peer, XMPP_SOCKET);
            let _ = lan.send(peer, XMPP_SOCKET, 0, outgoing.as_bytes(), true, true, true);
        }
    } else if !to.is_empty() {
        // Fallback: broadcast when the peer JID format differs (e.g., session resource alias).
        broadcast_to_lan(outgoing.as_bytes());
    }
    String::new()
}

fn broadcast_to_lan(payload: &[u8]) {
    if payload.len() > MAX_STANZA_LEN {
        return;
    }
    let Some(lan) = crate::host::net::lan() else {
        return;
    };
    for (peer, _) in lan.peers().into_iter().take(64) {
        if lan.knows(peer) {
            lan.accept(peer, XMPP_SOCKET);
            let _ = lan.send(peer, XMPP_SOCKET, 0, payload, true, true, true);
        }
    }
}

fn format_incoming_lan_stanza(state: &SessionState, sender: PeerId, data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?.trim();
    let tag = root_tag_name(text);
    if tag != "message" && tag != "presence" {
        return None;
    }
    // Check that the stanza is structurally well-formed and bounded in depth.
    if !is_valid_single_stanza(text) {
        return None;
    }
    let sender_jid = peer_full_jid(sender);
    let to = extract_attr(text, "to").unwrap_or_default();

    // MUC presence/groupchat from a peer in a room we've joined: rewrite `from` to `room/peer_nick`.
    if to
        .to_ascii_lowercase()
        .contains(&format!("@{XMPP_HANGOUTS_DOMAIN}"))
    {
        let room_bare = to.split('/').next().unwrap_or(&to);
        if !state.rooms.contains_key(&room_bare.to_ascii_lowercase()) {
            return None;
        }
        let peer_nick = format!("shift_{}", account::shift_id_str(sender));
        let room_from = format!("{room_bare}/{peer_nick}");
        if tag == "presence" {
            let ptype = extract_attr(text, "type").unwrap_or_default();
            if ptype.eq_ignore_ascii_case("unavailable") {
                return Some(format!(
                    "<presence type='unavailable' from='{}' to='{}'>\
                     <x xmlns='http://jabber.org/protocol/muc#user'>\
                     <item affiliation='none' role='none' jid='{}'/>\
                     </x></presence>",
                    xml_escape(&room_from),
                    xml_escape(&state.full_jid),
                    xml_escape(&sender_jid)
                ));
            }
            return Some(format!(
                "<presence from='{}' to='{}'>\
                 <x xmlns='http://jabber.org/protocol/muc#user'>\
                 <item affiliation='member' role='participant' jid='{}'/>\
                 </x></presence>",
                xml_escape(&room_from),
                xml_escape(&state.full_jid),
                xml_escape(&sender_jid)
            ));
        }
        return Some(rewrite_from_and_to(text, &room_from, &state.full_jid));
    }

    // Direct stanza: deliver only if addressed to us (or general presence without `to`).
    if !to.is_empty() {
        let to_bare = to.split('/').next().unwrap_or(&to);
        if !to_bare.eq_ignore_ascii_case(&state.bare_jid) {
            return None;
        }
    }
    Some(rewrite_from_and_to(text, &sender_jid, &state.full_jid))
}

fn sync_peer_presence(state: &mut SessionState, lan: &peerparty_core::Lan) -> String {
    let mut current = HashSet::new();
    for (peer, _) in lan.peers().into_iter().take(64) {
        if lan.knows(peer) {
            current.insert(peer);
        }
    }
    let mut out = String::new();
    for &peer in &current {
        if !state.known_online.contains(&peer) {
            // Open the `shift:xmpp` LAN channel proactively so incoming and outgoing
            // stanzas (presence, invites, MUC, ICE signaling) flow immediately.
            lan.accept(peer, XMPP_SOCKET);
            out.push_str(&format!(
                "<presence from='{}' to='{}'/>",
                xml_escape(&peer_full_jid(peer)),
                xml_escape(&state.full_jid)
            ));
            if let Some(ref own) = state.last_presence {
                let _ = lan.send(peer, XMPP_SOCKET, 0, own.as_bytes(), true, true, true);
            }
        }
    }
    for &peer in &state.known_online {
        if !current.contains(&peer) {
            out.push_str(&format!(
                "<presence type='unavailable' from='{}' to='{}'/>",
                xml_escape(&peer_full_jid(peer)),
                xml_escape(&state.full_jid)
            ));
        }
    }
    state.known_online = current;
    out
}

pub fn peer_bare_jid(peer: PeerId) -> String {
    format!("shift_{}@{XMPP_DOMAIN}", account::shift_id_str(peer))
}

pub fn peer_full_jid(peer: PeerId) -> String {
    format!("{}/peerparty", peer_bare_jid(peer))
}

fn resolve_peer_by_jid(jid: &str) -> Option<PeerId> {
    let node = jid.split('@').next()?.trim();
    let shift_id = node.strip_prefix("shift_").unwrap_or(node);
    let lan = crate::host::net::lan()?;
    lan.peers()
        .into_iter()
        .find(|(p, _)| lan.knows(*p) && account::shift_id_str(*p) == shift_id)
        .map(|(p, _)| p)
}

// ---- bounded XML stanza framing & helpers ----

#[derive(Debug, PartialEq, Eq)]
pub enum XmlEvent {
    StreamOpen,
    StreamClose,
    Stanza(String),
    Invalid,
}

/// Pops the next XMPP stream event or complete top-level XML stanza from `buf`.
/// Returns `None` when more bytes are needed. Enforces `MAX_XML_DEPTH` and `MAX_STANZA_LEN`.
pub fn next_xml_event(buf: &mut Vec<u8>) -> Option<XmlEvent> {
    loop {
        // Strip leading whitespace / keepalive spaces.
        let lead = buf
            .iter()
            .position(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            .unwrap_or(buf.len());
        if lead > 0 {
            buf.drain(..lead);
        }
        if buf.is_empty() {
            return None;
        }
        if buf[0] != b'<' {
            return Some(XmlEvent::Invalid);
        }

        // Processing instruction `<?xml ... ?>` or comment `<!-- ... -->`.
        if buf.starts_with(b"<?") {
            let end = find_bytes(buf, b"?>")?;
            buf.drain(..end + 2);
            continue;
        }
        if buf.starts_with(b"<!--") {
            let end = find_bytes(buf, b"-->")?;
            buf.drain(..end + 3);
            continue;
        }

        // Stream closing tag `</stream:stream>`.
        if buf.starts_with(b"</stream:stream") {
            let end = find_tag_end(buf, 0)?;
            buf.drain(..end + 1);
            return Some(XmlEvent::StreamClose);
        }
        // Stream opening tag `<stream:stream ...>`.
        if buf.starts_with(b"<stream:stream") {
            let end = find_tag_end(buf, 0)?;
            buf.drain(..end + 1);
            return Some(XmlEvent::StreamOpen);
        }

        // Scan one complete top-level XML element with bounded nesting depth.
        let mut pos = 0usize;
        let mut depth = 0usize;
        while pos < buf.len() {
            if pos > MAX_STANZA_LEN {
                return Some(XmlEvent::Invalid);
            }
            if buf[pos] != b'<' {
                let rel = buf[pos..].iter().position(|&b| b == b'<')?;
                pos += rel;
                continue;
            }
            if buf[pos..].starts_with(b"<![CDATA[") {
                let end = find_bytes(&buf[pos..], b"]]>")?;
                pos += end + 3;
                continue;
            }
            if buf[pos..].starts_with(b"<!--") {
                let end = find_bytes(&buf[pos..], b"-->")?;
                pos += end + 3;
                continue;
            }
            if buf[pos..].starts_with(b"<?") {
                let end = find_bytes(&buf[pos..], b"?>")?;
                pos += end + 2;
                continue;
            }
            let tag_end = find_tag_end(buf, pos)?;
            let is_close = buf.get(pos + 1) == Some(&b'/');
            let is_self_close = tag_end > pos + 1 && buf[tag_end - 1] == b'/';
            if is_close {
                if depth == 0 {
                    return Some(XmlEvent::Invalid);
                }
                depth -= 1;
            } else if !is_self_close {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Some(XmlEvent::Invalid);
                }
            }
            pos = tag_end + 1;
            if depth == 0 {
                let raw: Vec<u8> = buf.drain(..pos).collect();
                let Ok(s) = String::from_utf8(raw) else {
                    return Some(XmlEvent::Invalid);
                };
                return Some(XmlEvent::Stanza(s));
            }
        }
        return None;
    }
}

fn is_valid_single_stanza(xml: &str) -> bool {
    let mut b = xml.as_bytes().to_vec();
    matches!(next_xml_event(&mut b), Some(XmlEvent::Stanza(_)))
        && b.iter().all(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_tag_end(buf: &[u8], start: usize) -> Option<usize> {
    let mut quote: u8 = 0;
    let mut i = start + 1;
    while i < buf.len() {
        let b = buf[i];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'\'' || b == b'"' {
            quote = b;
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn root_tag_name(xml: &str) -> &str {
    let s = xml.trim_start();
    let rest = s.strip_prefix('<').unwrap_or(s);
    let end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
        .unwrap_or(rest.len());
    let name = &rest[..end];
    name.rsplit(':').next().unwrap_or(name)
}

pub fn extract_attr(xml: &str, name: &str) -> Option<String> {
    let open_end = find_tag_end(xml.as_bytes(), 0)?;
    let head = &xml[..open_end];
    let bytes = head.as_bytes();
    let mut i = 1;
    // Skip the opening tag name first so `<presence/>` exits cleanly at `/`.
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'/' {
            break;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == key_start {
            // Malformed byte (e.g. stray `=`): advance to guarantee termination.
            i += 1;
            continue;
        }
        let key = &head[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'\'' && bytes[i] != b'"' {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                i += 1;
            }
            continue;
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let val = &head[val_start..i];
        i += 1;
        if key.eq_ignore_ascii_case(name) {
            return Some(xml_unescape(val));
        }
    }
    None
}

fn extract_element_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let bytes = xml.as_bytes();
    let mut offset = 0;
    while let Some(rel) = xml[offset..].find(&open) {
        let start = offset + rel;
        let after_name = start + open.len();
        if bytes
            .get(after_name)
            .is_some_and(|b| *b == b'>' || *b == b'/' || b.is_ascii_whitespace())
        {
            let tag_end = find_tag_end(bytes, start)?;
            if tag_end > start + 1 && bytes[tag_end - 1] == b'/' {
                return Some(String::new());
            }
            let after_open = tag_end + 1;
            let close = format!("</{tag}>");
            let end = xml[after_open..].find(&close)?;
            return Some(xml_unescape(xml[after_open..after_open + end].trim()));
        }
        offset = after_name;
    }
    None
}

fn parse_sasl_plain_user(xml: &str) -> Option<String> {
    let start = find_tag_end(xml.as_bytes(), 0)? + 1;
    let end = xml.rfind("</")?;
    if end <= start {
        return None;
    }
    let b64: String = xml[start..end]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let decoded = decode_base64(&b64)?;
    // SASL PLAIN format: [authzid] NUL authcid NUL passwd
    let mut parts = decoded.split(|&b| b == 0);
    let _authzid = parts.next()?;
    let authcid = parts.next()?;
    let user = std::str::from_utf8(authcid).ok()?.trim();
    (!user.is_empty()).then(|| user.to_string())
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    if input.len() > 4096 {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn stamp_from(xml: &str, from: &str) -> String {
    let Some(open_end) = find_tag_end(xml.as_bytes(), 0) else {
        return xml.to_string();
    };
    let head = &xml[..open_end];
    let tail = &xml[open_end..];
    let stripped = strip_attr(head, "from");
    let insert_at = stripped
        .strip_suffix('/')
        .map_or(stripped.len(), |s| s.len());
    format!(
        "{} from='{}'{}{tail}",
        &stripped[..insert_at],
        xml_escape(from),
        &stripped[insert_at..]
    )
}

fn rewrite_from_and_to(xml: &str, from: &str, to: &str) -> String {
    let Some(open_end) = find_tag_end(xml.as_bytes(), 0) else {
        return xml.to_string();
    };
    let head = &xml[..open_end];
    let tail = &xml[open_end..];
    let stripped = strip_attr(&strip_attr(head, "from"), "to");
    let insert_at = stripped
        .strip_suffix('/')
        .map_or(stripped.len(), |s| s.len());
    format!(
        "{} from='{}' to='{}'{}{tail}",
        &stripped[..insert_at],
        xml_escape(from),
        xml_escape(to),
        &stripped[insert_at..]
    )
}

fn strip_attr(head: &str, name: &str) -> String {
    let bytes = head.as_bytes();
    let mut out = String::with_capacity(head.len());
    let mut i = 0;
    // Copy `<tagname`
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
        i += 1;
    }
    out.push_str(&head[..i]);
    while i < bytes.len() {
        let ws_start = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'/' {
            out.push('/');
            break;
        }
        let attr_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == attr_start {
            i += 1;
            continue;
        }
        let key = &head[attr_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'\'' || bytes[i] == b'"') {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                    i += 1;
                }
            }
        }
        if !key.eq_ignore_ascii_case(name) {
            out.push_str(&head[ws_start..i]);
        }
    }
    out
}

fn sanitize_jid_node(s: &str) -> String {
    s.chars()
        .take(64)
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .collect()
}

fn sanitize_jid_resource(s: &str) -> String {
    s.chars()
        .take(64)
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '&' | '\'' | '"'))
        .collect()
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stream_open_stanzas_and_close() {
        let mut buf = b"<?xml version='1.0'?>\
            <stream:stream to='chat.services.gearboxsoftware.com' version='1.0'>\
            <starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>\
            <iq type='get' id='p1'><ping xmlns='urn:xmpp:ping'/></iq>\
            </stream:stream>"
            .to_vec();
        assert_eq!(next_xml_event(&mut buf), Some(XmlEvent::StreamOpen));
        assert_eq!(
            next_xml_event(&mut buf),
            Some(XmlEvent::Stanza(
                "<starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>".into()
            ))
        );
        assert_eq!(
            next_xml_event(&mut buf),
            Some(XmlEvent::Stanza(
                "<iq type='get' id='p1'><ping xmlns='urn:xmpp:ping'/></iq>".into()
            ))
        );
        assert_eq!(next_xml_event(&mut buf), Some(XmlEvent::StreamClose));
        assert_eq!(next_xml_event(&mut buf), None);
    }

    #[test]
    fn rejects_excessive_xml_nesting_depth() {
        let mut deep = String::new();
        for _ in 0..40 {
            deep.push_str("<a>");
        }
        for _ in 0..40 {
            deep.push_str("</a>");
        }
        let mut buf = deep.into_bytes();
        assert_eq!(next_xml_event(&mut buf), Some(XmlEvent::Invalid));
    }

    #[test]
    fn sasl_bind_ping_and_muc_flow() {
        let mut state = SessionState::new();
        // base64("\0shift_42\0secret") = "AHNoaWZ0XzQyAHNlY3JldA=="
        let auth = "<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>AHNoaWZ0XzQyAHNlY3JldA==</auth>";
        let Action::Reply(ok) = handle_stanza(&mut state, auth) else {
            panic!("expected reply");
        };
        assert!(ok.contains("<success"));
        assert_eq!(state.authed_user, "shift_42");

        let bind = "<iq type='set' id='b1'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><resource>res1</resource></bind></iq>";
        let Action::Reply(bound) = handle_stanza(&mut state, bind) else {
            panic!("expected reply");
        };
        assert!(bound.contains("shift_42@chat.services.gearboxsoftware.com/res1"));
        assert_eq!(state.stage, Stage::Bound);

        let ping = "<iq type='get' id='p9'><ping xmlns='urn:xmpp:ping'/></iq>";
        let Action::Reply(pong) = handle_stanza(&mut state, ping) else {
            panic!("expected reply");
        };
        assert!(pong.contains("type='result'") && pong.contains("id='p9'"));

        let join = "<presence to='lobby1@hangouts.chat.services.gearboxsoftware.com/shift_42'><x xmlns='http://jabber.org/protocol/muc'/></presence>";
        let Action::Reply(joined) = handle_stanza(&mut state, join) else {
            panic!("expected reply");
        };
        assert!(joined.contains("status code='110'"));
        assert!(
            state
                .rooms
                .contains_key("lobby1@hangouts.chat.services.gearboxsoftware.com")
        );
    }

    #[test]
    fn rewrites_from_and_to_without_duplicating_attributes() {
        let raw = "<message from='old@x' to='target@y' type='chat'><body>hi</body></message>";
        let out = rewrite_from_and_to(
            raw,
            "a@chat.services.gearboxsoftware.com/r",
            "b@chat.services.gearboxsoftware.com/r",
        );
        assert!(out.contains("from='a@chat.services.gearboxsoftware.com/r'"));
        assert!(out.contains("to='b@chat.services.gearboxsoftware.com/r'"));
        assert!(!out.contains("old@x"));
        assert!(!out.contains("target@y"));
        assert!(out.contains("<body>hi</body>"));
    }

    #[test]
    fn handles_self_closing_presence_and_malformed_attrs() {
        assert_eq!(extract_attr("<presence/>", "to"), None);
        assert_eq!(extract_attr("<presence/>", "type"), None);
        assert_eq!(extract_attr("<a ==/>", "x"), None);
        assert_eq!(
            extract_attr("<a b=unquoted id='ok'/>", "id"),
            Some("ok".into())
        );
        let mut state = SessionState::new();
        let Action::Reply(_) = handle_stanza(&mut state, "<presence/>") else {
            panic!("expected reply");
        };
        assert!(state.initial_presence_sent);
        assert!(
            state
                .last_presence
                .as_deref()
                .is_some_and(|p| p.contains("from='"))
        );
    }

    #[test]
    fn self_presence_echo_uses_bare_jid_from_and_preserves_id() {
        let mut state = SessionState::new();
        let req = "<presence id=\"ack-42\"><show>chat</show><status>ok</status></presence>";
        let Action::Reply(reply) = handle_stanza(&mut state, req) else {
            panic!("expected reply");
        };
        assert!(reply.contains("id=\"ack-42\""), "reply={reply}");
        assert!(
            reply.contains(&format!("from='{}'", state.bare_jid)),
            "expected bare JID in from, got: {reply}"
        );
        assert!(
            reply.contains(&format!("to='{}'", state.full_jid)),
            "expected full JID in to, got: {reply}"
        );
    }

    #[test]
    fn stun_binding_response_encodes_xor_mapped_and_rejects_invalid() {
        let mut req = vec![0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xA4, 0x42];
        req.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        let from: SocketAddr = "127.80.1.2:43210".parse().unwrap();
        let resp = stun_binding_response(&req, from).expect("valid stun response");
        assert_eq!(resp.len(), 44);
        assert_eq!(&resp[0..4], &[0x01, 0x01, 0x00, 0x18]);
        assert_eq!(&resp[4..20], &req[4..20]);
        // XOR-MAPPED-ADDRESS port & IP decode back to `from`.
        let xport = u16::from_be_bytes([resp[26], resp[27]]) ^ 0x2112;
        assert_eq!(xport, 43210);
        assert_eq!(
            [
                resp[28] ^ 0x21,
                resp[29] ^ 0x12,
                resp[30] ^ 0xA4,
                resp[31] ^ 0x42
            ],
            [127, 80, 1, 2]
        );
        // Rejects short packet, wrong magic, wrong type, and IPv6.
        assert!(stun_binding_response(&req[..19], from).is_none());
        let mut bad_magic = req.clone();
        bad_magic[4] = 0x00;
        assert!(stun_binding_response(&bad_magic, from).is_none());
        let mut bad_type = req.clone();
        bad_type[1] = 0x02;
        assert!(stun_binding_response(&bad_type, from).is_none());
        let v6: SocketAddr = "[::1]:1234".parse().unwrap();
        assert!(stun_binding_response(&req, v6).is_none());
    }

    #[test]
    fn sasl_empty_sanitized_user_preserves_default_jid_and_unavailable_clears_presence() {
        let mut state = SessionState::new();
        let default_user = state.authed_user.clone();
        // base64("\0!!!\0pw") = "ACEhIQBwdw=="
        let auth =
            "<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>ACEhIQBwdw==</auth>";
        let _ = handle_stanza(&mut state, auth);
        assert_eq!(state.authed_user, default_user);
        assert!(!state.bare_jid.starts_with('@'));

        let _ = handle_stanza(&mut state, "<presence><show>chat</show></presence>");
        assert!(state.last_presence.is_some());
        let _ = handle_stanza(&mut state, "<presence type='unavailable'/>");
        assert!(state.last_presence.is_none());
    }

    #[test]
    fn muc_room_lookup_is_case_insensitive_and_xml_helpers_handle_edge_cases() {
        let mut state = SessionState::new();
        let join = "<presence to='RoomOne@hangouts.chat.services.gearboxsoftware.com/me'><x xmlns='http://jabber.org/protocol/muc'/></presence>";
        let _ = handle_stanza(&mut state, join);
        let peer = PeerId([9; 16]);
        let msg = "<message type='groupchat' to='roomone@hangouts.chat.services.gearboxsoftware.com'><body>hi</body></message>";
        let delivered = format_incoming_lan_stanza(&state, peer, msg.as_bytes());
        assert!(delivered.is_some(), "case-insensitive room match expected");

        assert_eq!(
            extract_element_text(
                "<iq><resources>wrong</resources><resource>ok</resource></iq>",
                "resource"
            )
            .as_deref(),
            Some("ok")
        );
        let stripped = strip_attr("<message from=unquoted to='b' id='1'", "from");
        assert_eq!(stripped, "<message to='b' id='1'");
    }
}
