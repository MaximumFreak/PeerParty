//! Two Photon clients against the real servers over loopback UDP: name server ->
//! master -> game server, one client on GpBinary v1.6 with Diffie-Hellman payload
//! encryption, the other on v1.8 with AuthOnce (token in an HTTP-style Init, secret
//! from EncryptionData). The client side sends what Photon's client libraries send on
//! the wire (checked against Photon's own client in tests/photon).

#![cfg(test)]

mod core;
mod features;
mod plugins;

use super::crypto::Dh;
use super::enet::{self, Peer, State};
use super::host::{Host, Options};
use super::message::Proto;
use super::server::{PORTS, err, ev, flag, key, op, prop};
use super::value::*;
use crate::util::crypto::Aes;
use peerparty_core::sync::Mutex;
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

const APP: &str = "11111111-2222-3333-4444-555555555555";

struct Client {
    name: &'static str,
    sock: UdpSocket,
    to: SocketAddr,
    peer: Peer,
    proto: Proto,
    aes: Option<Aes>,
    start: Instant,
    inbox: VecDeque<(Msg, bool)>,
}

impl Client {
    fn now(&self) -> i64 {
        self.start.elapsed().as_millis() as i64
    }

    fn connect(name: &'static str, to: SocketAddr, proto: Proto, hello: Option<Vec<u8>>) -> Client {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let mut challenge_bytes = [0u8; 4];
        peerparty_core::crypto::random(&mut challenge_bytes);
        let challenge = u32::from_le_bytes(challenge_bytes);
        let mut c = Client {
            name,
            sock,
            to,
            peer: Peer::connect(challenge, 2, 0),
            proto,
            aes: None,
            start: Instant::now(),
            inbox: VecDeque::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while c.peer.state != State::Connected {
            assert!(
                Instant::now() < deadline,
                "{name}: ENet connect to {to} timed out"
            );
            c.pump();
        }
        let init = hello.unwrap_or_else(|| {
            let (major, minor) = if proto == Proto::V16 { (1, 6) } else { (1, 8) };
            let i = Init {
                proto_major: major,
                proto_minor: minor,
                sdk: 15,
                version: [4, 1, 8, 0],
                ipv6: false,
                app_id: APP.into(),
            };
            proto.encode(&Msg::Init(i), None).unwrap()
        });
        c.peer.send(0, &init, true, false);
        let r = c.wait(|m| matches!(m, Msg::InitResponse));
        assert!(matches!(r, Msg::InitResponse));
        c
    }

    fn pump(&mut self) {
        let now = self.now();
        for d in self.peer.flush(now) {
            self.sock.send_to(&d, self.to).unwrap();
        }
        let mut buf = [0u8; 4096];
        if let Ok((n, _)) = self.sock.recv_from(&mut buf) {
            let (hdr, cmds) = enet::parse(&buf[..n]).unwrap();
            self.peer.handle(&hdr, cmds, self.now());
            while let Some(d) = self.peer.dispatch() {
                let m = self.proto.decode(&d.payload, self.aes.as_ref()).unwrap();
                self.inbox.push_back(m);
            }
        }
        let now = self.now();
        for d in self.peer.flush(now) {
            self.sock.send_to(&d, self.to).unwrap();
        }
    }

    fn wait(&mut self, want: impl Fn(&Msg) -> bool) -> Msg {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(i) = self.inbox.iter().position(|(m, _)| want(m)) {
                return self.inbox.remove(i).unwrap().0;
            }
            assert!(
                Instant::now() < deadline,
                "{}: timed out; inbox {:?}",
                self.name,
                self.inbox
            );
            self.pump();
        }
    }

    fn request(&mut self, code: u8, params: Params) -> Response {
        let bytes = self
            .proto
            .encode(&Msg::Request(Request { code, params }), self.aes.as_ref())
            .unwrap();
        self.peer.send(0, &bytes, true, false);
        match self.wait(|m| matches!(m, Msg::Response(r) if r.code == code)) {
            Msg::Response(r) => r,
            _ => unreachable!(),
        }
    }

    fn ok(&mut self, code: u8, params: Params) -> Response {
        let r = self.request(code, params);
        assert_eq!(r.ret, 0, "{}: op {code} failed: {:?}", self.name, r.debug);
        r
    }

    fn event(&mut self, code: u8) -> EventMsg {
        match self.wait(|m| matches!(m, Msg::Event(e) if e.code == code)) {
            Msg::Event(e) => e,
            _ => unreachable!(),
        }
    }

    fn raise(&mut self, code: u8, data: Value, cache: u8, reliable: bool) {
        let mut p = vec![(key::CODE, Value::Byte(code)), (key::DATA, data)];
        if cache != 0 {
            p.push((key::CACHE, Value::Byte(cache)));
        }
        self.raise_params(p, reliable);
    }

    /// Pumps until every queued reliable command has been acknowledged by the server
    /// (guaranteeing the server has already dispatched `on_message` for each of them).
    fn flush_reliable(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.peer.has_pending_reliable() {
            assert!(
                Instant::now() < deadline,
                "{}: timed out waiting for reliable ACK",
                self.name
            );
            self.pump();
        }
    }

    fn raise_params(&mut self, params: Params, reliable: bool) {
        let bytes = self
            .proto
            .encode(
                &Msg::Request(Request {
                    code: op::RAISE_EVENT,
                    params,
                }),
                self.aes.as_ref(),
            )
            .unwrap();
        self.peer.send(0, &bytes, reliable, false);
        if reliable {
            self.flush_reliable();
        } else {
            self.pump();
        }
    }

    /// RaiseEvent to chosen actors only (RaiseEventOptions.TargetActors).
    fn raise_to(&mut self, code: u8, data: Value, targets: &[i32], reliable: bool) {
        let p = vec![
            (key::CODE, Value::Byte(code)),
            (key::DATA, data),
            (key::ACTOR_LIST, Value::Ints(targets.to_vec())),
        ];
        let bytes = self
            .proto
            .encode(
                &Msg::Request(Request {
                    code: op::RAISE_EVENT,
                    params: p,
                }),
                None,
            )
            .unwrap();
        self.peer.send(0, &bytes, reliable, false);
        if reliable {
            self.flush_reliable();
        } else {
            self.pump();
        }
    }

    fn leave(mut self) {
        let now = self.now();
        for d in self.peer.disconnect(now) {
            self.sock.send_to(&d, self.to).unwrap();
        }
    }

    /// Diffie-Hellman key exchange (internal operation 0), as `EstablishEncryption`.
    fn establish_encryption(&mut self) {
        let dh = Dh::new();
        let req = Request {
            code: 0,
            params: vec![(1, Value::Bytes(dh.public.clone()))],
        };
        let bytes = self.proto.encode(&Msg::InternalRequest(req), None).unwrap();
        self.peer.send(0, &bytes, true, false);
        let Msg::InternalResponse(r) =
            self.wait(|m| matches!(m, Msg::InternalResponse(r) if r.code == 0))
        else {
            unreachable!()
        };
        assert_eq!(r.ret, 0);
        let key = dh
            .derive(param(&r.params, 1).unwrap().as_bytes().unwrap())
            .unwrap();
        self.aes = Aes::new(&key);
    }
}

fn str_param(r: &Response, k: u8) -> String {
    param(&r.params, k)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing {k} in {r:?}"))
        .to_owned()
}

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn http_init(proto: Proto, token: &str) -> Vec<u8> {
    let p = if proto == Proto::V16 {
        "GpBinaryV16"
    } else {
        "GpBinaryV18"
    };
    let mut v = format!("POST /?init&app={APP}&clientversion=4.1.8.0&protocol={p}&sid=1 HTTP/1.1\r\nContent-Length: 0\r\n\r\n").into_bytes();
    proto
        .write_value(&mut v, &Value::Str(token.into()))
        .unwrap();
    v
}

fn start() -> (Host, Arc<Mutex<Vec<String>>>) {
    let logs = Arc::new(Mutex::new(Vec::new()));
    let l2 = logs.clone();
    let host = Host::start(Options {
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ports: [[0; 3]; 2],
        tcp_ports: [0; 3],
        ws_ports: [0; 3],
        advertise: Box::new(|_| "127.0.0.1".into()),
        player: Box::new(|_| None),
        allow: Arc::new(|_| true),
        log: Arc::new(move |s: &str| l2.lock().push(s.to_owned())),
    })
    .unwrap();
    (host, logs)
}

/// A Photon Chat client the way ChatClient connects: name server sign-in, then the
/// front end it names (Init app "chat") with the token.
fn chat_client(name: &'static str, ip: IpAddr, ns_port: u16, user: &str) -> Client {
    let mut n = Client::connect(name, SocketAddr::new(ip, ns_port), Proto::V18, None);
    let auth = n.ok(
        op::AUTHENTICATE,
        vec![
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::APP_VERSION, Value::Str("1".into())),
            (key::USER_ID, Value::Str(user.into())),
        ],
    );
    let (front, token) = (
        addr(&str_param(&auth, key::ADDRESS)),
        str_param(&auth, key::TOKEN),
    );
    n.leave();
    let init = Init {
        proto_major: 1,
        proto_minor: 8,
        sdk: 15,
        version: [4, 1, 8, 0],
        ipv6: false,
        app_id: "chat".into(),
    };
    let hello = Proto::V18.encode(&Msg::Init(init), None).unwrap();
    let mut c = Client::connect(name, front, Proto::V18, Some(hello));
    c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    c
}

fn to_game(
    name: &'static str,
    ns: SocketAddr,
    user: &str,
    proto: Proto,
    op_code: u8,
    room: &str,
    watcher: Option<&mut Option<Client>>,
) -> Client {
    let mut c = Client::connect(name, ns, proto, None);
    let auth = c.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("v".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str(user.into())),
        ],
    );
    let (master, token) = (
        addr(&str_param(&auth, key::ADDRESS)),
        str_param(&auth, key::TOKEN),
    );
    c.leave();
    let mut c = Client::connect(name, master, proto, None);
    c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    let r = c.ok(op_code, vec![(key::GAME_ID, Value::Str(room.into()))]);
    let (gs, token) = (
        addr(&str_param(&r, key::ADDRESS)),
        str_param(&r, key::TOKEN),
    );
    if let Some(w) = watcher {
        *w = Some(c);
    } else {
        c.leave();
    }
    let mut c = Client::connect(name, gs, proto, None);
    c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    let mut p = vec![(key::GAME_ID, Value::Str(room.into()))];
    if op_code == op::CREATE_GAME {
        // Two players, except the Bolt room (three, to check a bystander).
        let max = if room == "bolt" { 3 } else { 2 };
        // Photon Realtime 4.1.6 (Fusion's) sends MaxPlayers as an int, older PUN a byte.
        let max = if room.starts_with("fusion") {
            Value::Int(max)
        } else {
            Value::Byte(max as u8)
        };
        p.push((
            key::GAME_PROPERTIES,
            Value::Hashtable(vec![(Value::Byte(255), max)]),
        ));
        p.push((key::EMPTY_ROOM_TTL, Value::Int(0)));
        if room == "fusion" {
            p.push((key::PLUGINS, Value::Strs(vec!["FusionPlugin".into()])));
        }
    }
    c.ok(op_code, p);
    c
}

/// Photon's TCP transport, framed as Photon's client frames it.
struct TcpClient {
    s: std::net::TcpStream,
    proto: Proto,
}

impl TcpClient {
    fn connect(port: u16, proto: Proto) -> TcpClient {
        let s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut c = TcpClient { s, proto };
        let i = Init {
            proto_major: 1,
            proto_minor: 8,
            sdk: 15,
            version: [4, 1, 8, 0],
            ipv6: false,
            app_id: APP.into(),
        };
        let init = proto.encode(&Msg::Init(i), None).unwrap();
        c.frame(&init);
        assert!(matches!(c.read(), Msg::InitResponse));
        c
    }

    fn frame(&mut self, msg: &[u8]) {
        use std::io::Write;
        let mut f = vec![0xFB];
        f.extend_from_slice(&((msg.len() + 7) as u32).to_be_bytes());
        f.extend_from_slice(&[0, 1]);
        f.extend_from_slice(msg);
        self.s.write_all(&f).unwrap();
    }

    fn read(&mut self) -> Msg {
        use std::io::Read;
        let mut h = [0u8; 7];
        self.s.read_exact(&mut h).unwrap();
        assert_eq!(h[0], 0xFB);
        let len = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
        let mut m = vec![0u8; len - 7];
        self.s.read_exact(&mut m).unwrap();
        self.proto.decode(&m, None).unwrap().0
    }

    fn request(&mut self, code: u8, params: Params) -> Response {
        let bytes = self
            .proto
            .encode(&Msg::Request(Request { code, params }), None)
            .unwrap();
        self.frame(&bytes);
        loop {
            if let Msg::Response(r) = self.read()
                && r.code == code
            {
                return r;
            }
        }
    }
}

/// A Realtime v5 client's name server connection: a WebSocket (as wss.rs passes it
/// on), with the v5 URL and no Init of its own.
struct WsClient {
    s: std::net::TcpStream,
}

impl WsClient {
    fn connect(port: u16) -> WsClient {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let req = format!(
            "GET /?libversion=5.1.16.0&sid=30&peerId=7_0&app={} HTTP/1.1\r\nHost: ns.photonengine.io\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: GpBinaryV18\r\n\r\n",
            &APP[..8]
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut b).unwrap();
            head.push(b[0]);
        }
        assert!(head.starts_with(b"HTTP/1.1 101"));
        WsClient { s }
    }

    fn request(&mut self, code: u8, params: Params) -> Response {
        use std::io::Write;
        let msg = Proto::V18
            .encode(&Msg::Request(Request { code, params }), None)
            .unwrap();
        let mask = [9u8, 8, 7, 6];
        let mut f = vec![0x82];
        if msg.len() < 126 {
            f.push(0x80 | msg.len() as u8);
        } else {
            f.push(0x80 | 126);
            f.extend_from_slice(&(msg.len() as u16).to_be_bytes());
        }
        f.extend_from_slice(&mask);
        f.extend(msg.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.s.write_all(&f).unwrap();
        loop {
            let (_, _, data) = crate::util::ws::read_frame(&mut self.s, 1 << 20).unwrap();
            if let Ok((Msg::Response(r), _)) = Proto::V18.decode(&data, None)
                && r.code == code
            {
                return r;
            }
        }
    }
}

/// Helper: authenticate on NameServer and MasterServer, returning the Master client.
fn auth_to_master(name: &'static str, ns: SocketAddr, user: &str, proto: Proto) -> Client {
    let mut c = Client::connect(name, ns, proto, None);
    let auth = c.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str(user.into())),
        ],
    );
    let (master, token) = (
        addr(&str_param(&auth, key::ADDRESS)),
        str_param(&auth, key::TOKEN),
    );
    c.leave();
    let mut m = Client::connect(name, master, proto, None);
    m.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    m
}

fn echo_region_ping(ip: IpAddr, port: u16) {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut ping = [0x7Du8; 13];
    ping[12] = 3;
    s.send_to(&ping, SocketAddr::new(ip, port)).unwrap();
    let mut buf = [0u8; 32];
    let (n, _) = s.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n], &ping);
}
