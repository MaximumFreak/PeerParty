//! Two Photon clients against the real servers over loopback UDP: name server ->
//! master -> game server, one client on GpBinary v1.6 with Diffie-Hellman payload
//! encryption, the other on v1.8 with AuthOnce (token in an HTTP-style Init, secret
//! from EncryptionData). The client side sends what Photon's client libraries send on
//! the wire (checked against Photon's own client in tests/photon).

use super::crypto::Dh;
use super::enet::{self, Peer, State};
use super::host::{Host, Options};
use super::message::Proto;
use super::server::{PORTS, err, ev, flag, key, op, prop};
use super::value::*;
use crate::util::crypto::Aes256;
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
    aes: Option<Aes256>,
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
        let challenge =
            u32::from_le_bytes(crate::util::crypto::random_bytes(4).try_into().unwrap());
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
        self.pump();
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
        self.pump();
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
        self.aes = Some(Aes256::new(&key));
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

#[test]
fn two_clients_play_through_name_master_and_game_servers() {
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // Region ping echo on the master port.
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut ping = [0x7Du8; 13];
    ping[12] = 3;
    s.send_to(&ping, SocketAddr::new(ns.ip(), host.ports[0][1]))
        .unwrap();
    let mut buf = [0u8; 32];
    let (n, _) = s.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n], &ping);

    // --- A: v1.6, DH encryption, classic Authenticate.
    let mut a = Client::connect("A", ns, Proto::V16, None);
    let regions = a.ok(
        op::GET_REGIONS,
        vec![(key::APPLICATION_ID, Value::Str(APP.into()))],
    );
    let codes = param(&regions.params, key::REGION)
        .unwrap()
        .as_strs()
        .unwrap();
    assert!(codes.contains(&"eu".to_string()));
    a.establish_encryption();
    let auth = a.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0_1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::REGION, Value::Str("eu".into())),
            (key::USER_ID, Value::Str("alice".into())),
        ],
    );
    assert_eq!(str_param(&auth, key::USER_ID), "alice");
    let master = addr(&str_param(&auth, key::ADDRESS));
    assert_eq!(master.port(), host.ports[0][1]);
    let token = str_param(&auth, key::TOKEN);
    a.leave();

    let mut a = Client::connect("A", master, Proto::V16, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    a.ok(op::JOIN_LOBBY, vec![]);
    let list = a.event(ev::GAME_LIST);
    assert_eq!(
        param(&list.params, key::GAME_LIST),
        Some(&Value::Hashtable(vec![]))
    );
    let created = a.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("room1".into()))],
    );
    let gs = addr(&str_param(&created, key::ADDRESS));
    assert_eq!(gs.port(), host.ports[0][2]);
    let token = str_param(&created, key::TOKEN);
    a.leave();

    let mut a = Client::connect("A", gs, Proto::V16, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    let room_props = vec![
        (Value::Byte(253), Value::Bool(true)),
        (Value::Byte(254), Value::Bool(true)),
        (Value::Byte(255), Value::Byte(4)),
        (Value::Byte(250), Value::Strs(vec!["map".into()])),
        (Value::Str("map".into()), Value::Str("forest".into())),
    ];
    let joined = a.ok(
        op::CREATE_GAME,
        vec![
            (key::GAME_ID, Value::Str("room1".into())),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![(Value::Byte(255), Value::Str("Alice".into()))]),
            ),
            (key::BROADCAST, Value::Bool(true)),
            (key::GAME_PROPERTIES, Value::Hashtable(room_props)),
            (key::CLEANUP_CACHE_ON_LEAVE, Value::Bool(true)),
            (key::CHECK_USER_ON_JOIN, Value::Bool(true)),
            (key::GAME_FLAGS, Value::Int(1 | 2 | 0x20)),
        ],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(1)));
    let gp = param(&joined.params, key::GAME_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    assert_eq!(
        table_get(&gp, &Value::Str("map".into())),
        Some(&Value::Str("forest".into()))
    );
    assert_eq!(table_get(&gp, &Value::Byte(255)), Some(&Value::Byte(4)));
    a.event(ev::JOIN);
    // A cached event for whoever joins later.
    a.raise(7, Value::Str("cached hello".into()), 4, true);

    // --- B: v1.8, AuthOnce with the token in an HTTP init and payload encryption.
    let mut b = Client::connect("B", ns, Proto::V18, None);
    let auth = b.ok(
        op::AUTHENTICATE_ONCE,
        vec![
            (key::APP_VERSION, Value::Str("1.0_1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::REGION, Value::Str("eu".into())),
            (195, Value::Byte(1)),
            (193, Value::Byte(0)),
        ],
    );
    let Some(Value::Dict(_, enc)) = param(&auth.params, key::ENCRYPTION_DATA) else {
        panic!("no EncryptionData: {auth:?}")
    };
    let secret: [u8; 32] = enc
        .iter()
        .find(|(k, _)| *k == Value::Byte(1))
        .unwrap()
        .1
        .as_bytes()
        .unwrap()
        .try_into()
        .unwrap();
    let master = addr(&str_param(&auth, key::ADDRESS));
    let token = str_param(&auth, key::TOKEN);
    b.leave();

    let mut b = Client::connect("B", master, Proto::V18, Some(http_init(Proto::V18, &token)));
    let Msg::Response(r) =
        b.wait(|m| matches!(m, Msg::Response(r) if r.code == op::AUTHENTICATE_ONCE))
    else {
        unreachable!()
    };
    assert_eq!(r.ret, 0, "{r:?}");
    b.aes = Some(Aes256::new(&secret));
    b.ok(op::JOIN_LOBBY, vec![]);
    let list = b.event(ev::GAME_LIST);
    let rooms = param(&list.params, key::GAME_LIST)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    let room1 = table_get(&rooms, &Value::Str("room1".into()))
        .expect("room1 listed")
        .as_table()
        .unwrap()
        .clone();
    assert_eq!(table_get(&room1, &Value::Byte(252)), Some(&Value::Byte(1)));
    assert_eq!(
        table_get(&room1, &Value::Str("map".into())),
        Some(&Value::Str("forest".into()))
    );
    let found = b.ok(
        op::JOIN_RANDOM_GAME,
        vec![(
            key::GAME_PROPERTIES,
            Value::Hashtable(vec![(
                Value::Str("map".into()),
                Value::Str("forest".into()),
            )]),
        )],
    );
    assert_eq!(str_param(&found, key::GAME_ID), "room1");
    let gs = addr(&str_param(&found, key::ADDRESS));
    let token = str_param(&found, key::TOKEN);
    b.leave();

    let mut b = Client::connect("B", gs, Proto::V18, Some(http_init(Proto::V18, &token)));
    let Msg::Response(r) =
        b.wait(|m| matches!(m, Msg::Response(r) if r.code == op::AUTHENTICATE_ONCE))
    else {
        unreachable!()
    };
    assert_eq!(r.ret, 0, "{r:?}");
    b.aes = Some(Aes256::new(&secret));
    let joined = b.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("room1".into())),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![(Value::Byte(255), Value::Str("Bob".into()))]),
            ),
            (key::BROADCAST, Value::Bool(true)),
        ],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&joined.params, key::ACTOR_LIST),
        Some(&Value::Ints(vec![1, 2]))
    );
    let others = param(&joined.params, key::PLAYER_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    let alice = table_get(&others, &Value::Int(1))
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(alice, &Value::Byte(255)),
        Some(&Value::Str("Alice".into()))
    );
    // B gets the cached event from A; A sees B join.
    let cached = b.event(7);
    assert_eq!(param(&cached.params, key::ACTOR_NR), Some(&Value::Int(1)));
    assert_eq!(
        param(&cached.params, key::DATA),
        Some(&Value::Str("cached hello".into()))
    );
    let join = a.event(ev::JOIN);
    assert_eq!(param(&join.params, key::ACTOR_NR), Some(&Value::Int(2)));

    // RaiseEvent both ways, reliable and not.
    b.raise(1, Value::Floats(vec![1.0, 2.5]), 0, true);
    let e = a.event(1);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Floats(vec![1.0, 2.5]))
    );
    a.raise(2, Value::Custom(b'V', vec![0; 12]), 0, false);
    let e = b.event(2);
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Custom(b'V', vec![0; 12]))
    );

    // Room property change reaches everyone (BroadcastPropsChangeToAll).
    a.ok(
        op::SET_PROPERTIES,
        vec![
            (
                key::PROPERTIES,
                Value::Hashtable(vec![(Value::Str("round".into()), Value::Int(2))]),
            ),
            (key::BROADCAST, Value::Bool(true)),
        ],
    );
    for c in [&mut a, &mut b] {
        let e = c.event(ev::PROPERTIES_CHANGED);
        assert_eq!(param(&e.params, key::TARGET_ACTOR), Some(&Value::Int(0)));
    }

    // A (master client) leaves: B gets Leave with the new master.
    let r = a.ok(op::LEAVE, vec![]);
    assert_eq!(r.ret, 0);
    a.leave();
    let left = b.event(ev::LEAVE);
    assert_eq!(param(&left.params, key::ACTOR_NR), Some(&Value::Int(1)));
    assert_eq!(
        param(&left.params, key::MASTER_CLIENT_ID),
        Some(&Value::Int(2))
    );
    b.leave();

    std::thread::sleep(Duration::from_millis(300));
    let logs = logs.lock().join("\n");
    assert!(logs.contains("photon: serving on 127.0.0.1"), "{logs}");
    assert!(logs.contains("created room 'room1' as actor 1"), "{logs}");
    assert!(logs.contains("joined room 'room1' as actor 2"), "{logs}");
    assert!(logs.contains("encryption established"), "{logs}");
    host.stop();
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

/// Two chat clients: a channel message, a private one, and a friend's status.
#[test]
fn photon_chat_channels_and_private_messages() {
    use super::chat::{ev as cev, key as ckey, op as cop};
    let (host, logs) = start();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut a = chat_client("ann", ip, host.ports[0][0], "ann");
    let mut b = chat_client("bob", ip, host.ports[0][0], "bob");
    for c in [&mut a, &mut b] {
        c.ok(
            cop::SUBSCRIBE,
            vec![(ckey::CHANNELS, Value::Strs(vec!["global".into()]))],
        );
        let e = c.event(cev::SUBSCRIBE);
        assert_eq!(
            param(&e.params, ckey::SUBSCRIBE_RESULTS),
            Some(&Value::Bools(vec![true]))
        );
    }
    a.ok(
        cop::PUBLISH,
        vec![
            (ckey::CHANNEL, Value::Str("global".into())),
            (ckey::MESSAGE, Value::Str("hello".into())),
        ],
    );
    let e = b.event(cev::CHAT_MESSAGES);
    assert_eq!(
        param(&e.params, ckey::MESSAGES),
        Some(&Value::Objects(vec![Value::Str("hello".into())]))
    );
    assert_eq!(
        param(&e.params, ckey::SENDERS),
        Some(&Value::Strs(vec!["ann".into()]))
    );
    b.ok(
        cop::SEND_PRIVATE,
        vec![
            (ckey::USER_ID, Value::Str("ann".into())),
            (ckey::MESSAGE, Value::Str("hi ann".into())),
        ],
    );
    let e = a.event(cev::PRIVATE_MESSAGE);
    assert_eq!(
        param(&e.params, ckey::SENDER),
        Some(&Value::Str("bob".into()))
    );
    a.ok(
        cop::ADD_FRIENDS,
        vec![(ckey::FRIENDS, Value::Strs(vec!["bob".into()]))],
    );
    let e = a.event(cev::STATUS_UPDATE);
    assert_eq!(
        param(&e.params, ckey::STATUS),
        Some(&Value::Int(super::chat::ONLINE))
    );
    let logs = logs.lock().join("\n");
    assert!(logs.contains("Photon Chat"), "{logs}");
    host.stop();
}

#[test]
fn bad_tokens_are_refused_cleanly() {
    let (host, logs) = start();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    // Unknown token on the master.
    let mut d = Client::connect(
        "tok",
        SocketAddr::new(ip, host.ports[0][1]),
        Proto::V16,
        None,
    );
    let r = d.request(
        op::AUTHENTICATE,
        vec![(key::TOKEN, Value::Str("nope".into()))],
    );
    assert_eq!(r.ret, 32753);
    // Game server without an invitation.
    let mut n = Client::connect(
        "ns",
        SocketAddr::new(ip, host.ports[0][0]),
        Proto::V16,
        None,
    );
    let auth = n.ok(
        op::AUTHENTICATE,
        vec![
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::APP_VERSION, Value::Str("1".into())),
        ],
    );
    let token = str_param(&auth, key::TOKEN);
    let mut g = Client::connect(
        "gs",
        SocketAddr::new(ip, host.ports[0][2]),
        Proto::V16,
        None,
    );
    let r = g.request(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    assert_eq!(r.ret, 32761);
    // Alternative ports serve too.
    let mut alt = Client::connect(
        "alt",
        SocketAddr::new(ip, host.ports[1][0]),
        Proto::V18,
        None,
    );
    let auth = alt.ok(
        op::AUTHENTICATE,
        vec![
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::APP_VERSION, Value::Str("1".into())),
        ],
    );
    assert_eq!(
        addr(&str_param(&auth, key::ADDRESS)).port(),
        host.ports[1][1]
    );
    // Unsupported op: -2 with a message.
    let r = alt.request(199, vec![]);
    assert_eq!(r.ret, -2);
    let logs = logs.lock().join("\n");
    assert!(logs.contains("unsupported operation 199"), "{logs}");
    host.stop();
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

/// A room the master has handed its creator but that isn't made yet can't be taken by
/// another client naming it on the game server (it would make it with its own options,
/// as its master); once made, it is joined as any room.
#[test]
fn a_room_being_created_is_its_creators() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let master_of = |name: &'static str, user: &str| {
        let mut c = Client::connect(name, ns, Proto::V18, None);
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
        let mut c = Client::connect(name, master, Proto::V18, None);
        c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
        c
    };
    let to_gs = |name: &'static str, r: &Response| {
        let (gs, token) = (addr(&str_param(r, key::ADDRESS)), str_param(r, key::TOKEN));
        let mut c = Client::connect(name, gs, Proto::V18, None);
        c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
        c
    };
    let mut a = master_of("A", "alice");
    let ra = a.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("hers".into()))],
    );
    let mut b = master_of("B", "bob");
    let rb = b.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("his".into()))],
    );
    let mut b_gs = to_gs("B", &rb);
    let taken = b_gs.request(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("hers".into()))],
    );
    assert_eq!(taken.ret, err::GAME_DOES_NOT_EXIST, "a room only reserved");
    let mut a_gs = to_gs("A", &ra);
    a_gs.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("hers".into()))],
    );
    // Made now: B may name it (the usual join checks apply).
    b_gs.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("hers".into()))],
    );
    for c in [a, b, a_gs, b_gs] {
        c.leave();
    }
}

#[test]
fn lobby_updates_room_expiry_cache_removal_and_groups() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    // A watcher in the default lobby.
    let mut w = Client::connect("W", ns, Proto::V18, None);
    let auth = w.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("v".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
        ],
    );
    let (master, token) = (
        addr(&str_param(&auth, key::ADDRESS)),
        str_param(&auth, key::TOKEN),
    );
    w.leave();
    let mut w = Client::connect("W", master, Proto::V18, None);
    w.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    w.ok(op::JOIN_LOBBY, vec![]);
    w.event(ev::GAME_LIST);

    let mut a = to_game("A", ns, "a", Proto::V16, op::CREATE_GAME, "duo", None);
    let upd = w.event(ev::GAME_LIST_UPDATE);
    let list = param(&upd.params, key::GAME_LIST)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    assert!(
        table_get(&list, &Value::Str("duo".into())).is_some(),
        "{upd:?}"
    );

    // Cache two events, remove one by code, then B joins and only sees the other.
    a.raise(10, Value::Int(1), 4, true);
    a.raise(11, Value::Int(2), 4, true);
    a.raise(10, Value::Null, 6, true);
    std::thread::sleep(Duration::from_millis(100));
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "duo", None);
    let e = b.event(11);
    assert_eq!(param(&e.params, key::DATA), Some(&Value::Int(2)));
    std::thread::sleep(Duration::from_millis(200));
    b.pump();
    assert!(
        !b.inbox
            .iter()
            .any(|(m, _)| matches!(m, Msg::Event(e) if e.code == 10)),
        "{:?}",
        b.inbox
    );

    // The room is full (max 2): a third player is refused on the master.
    let mut c = Client::connect("C", ns, Proto::V16, None);
    let auth = c.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("v".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
        ],
    );
    let (master, token) = (
        addr(&str_param(&auth, key::ADDRESS)),
        str_param(&auth, key::TOKEN),
    );
    c.leave();
    let mut c = Client::connect("C", master, Proto::V16, None);
    c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    assert_eq!(
        c.request(
            op::JOIN_GAME,
            vec![(key::GAME_ID, Value::Str("duo".into()))]
        )
        .ret,
        32765
    );
    assert_eq!(c.request(op::JOIN_RANDOM_GAME, vec![]).ret, 32760);
    assert_eq!(
        c.request(
            op::CREATE_GAME,
            vec![(key::GAME_ID, Value::Str("duo".into()))]
        )
        .ret,
        32766
    );
    let friends = c.ok(
        op::FIND_FRIENDS,
        vec![(1, Value::Strs(vec!["a".into(), "zed".into()]))],
    );
    assert_eq!(
        param(&friends.params, 1),
        Some(&Value::Bools(vec![true, false]))
    );
    assert_eq!(
        param(&friends.params, 2),
        Some(&Value::Strs(vec!["duo".into(), String::new()]))
    );

    // Interest groups: B listens to group 5 only; A sends to group 5 and group 6.
    b.ok(op::CHANGE_GROUPS, vec![(key::ADD, Value::Bytes(vec![5]))]);
    for (g, v) in [(6u8, 60), (5, 50)] {
        let p = vec![
            (key::CODE, Value::Byte(20)),
            (key::DATA, Value::Int(v)),
            (key::GROUP, Value::Byte(g)),
        ];
        let bytes = a
            .proto
            .encode(
                &Msg::Request(Request {
                    code: op::RAISE_EVENT,
                    params: p,
                }),
                None,
            )
            .unwrap();
        a.peer.send(0, &bytes, true, false);
        a.pump();
    }
    let e = b.event(20);
    assert_eq!(param(&e.params, key::DATA), Some(&Value::Int(50)));

    // Both leave by disconnecting: the room empties (EmptyRoomTtl 0) and the watcher
    // gets it removed from the list.
    a.leave();
    b.leave();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < deadline,
            "room removal never reached the lobby"
        );
        let upd = w.event(ev::GAME_LIST_UPDATE);
        let list = param(&upd.params, key::GAME_LIST)
            .unwrap()
            .as_table()
            .unwrap()
            .clone();
        if let Some(Value::Hashtable(v)) = table_get(&list, &Value::Str("duo".into()))
            && table_get(v, &Value::Byte(251)) == Some(&Value::Bool(true))
        {
            break;
        }
    }
    host.stop();
}

/// Photon Bolt over Photon (udpkit.platform.photon, as in Clone Drone): the joiner says
/// hello to the master client (event 82, a string), punch info goes as event 80, and
/// with punching failed (no STUN on a LAN without internet) all Bolt traffic is relayed
/// as unreliable event 150 carrying a byte[] to one target actor, the receiver reading
/// the sender from parameter 254. Nobody else in the room may see it.
#[test]
fn bolt_relay_events_reach_only_their_target() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let mut a = to_game("A", ns, "a", Proto::V18, op::CREATE_GAME, "bolt", None);
    a.event(ev::JOIN);
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "bolt", None);
    a.event(ev::JOIN);
    let mut c = to_game("C", ns, "c", Proto::V18, op::JOIN_GAME, "bolt", None);
    a.event(ev::JOIN);
    b.event(ev::JOIN);
    b.raise_to(82, Value::Str(String::new()), &[1], true);
    let hello = a.event(82);
    assert_eq!(param(&hello.params, key::ACTOR_NR), Some(&Value::Int(2)));
    b.raise_to(80, Value::Str("punch info".into()), &[1], true);
    assert_eq!(
        param(&a.event(80).params, key::DATA),
        Some(&Value::Str("punch info".into()))
    );
    // Bolt packets both ways, unreliable.
    let packet: Vec<u8> = (0..=255u8).cycle().take(1100).collect();
    for i in 0..20u8 {
        let mut p = packet.clone();
        p[0] = i;
        a.raise_to(150, Value::Bytes(p), &[2], false);
    }
    let e = b.event(150);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(1)));
    assert_eq!(
        param(&e.params, key::DATA)
            .and_then(Value::as_bytes)
            .map(|d| d.len()),
        Some(1100)
    );
    b.raise_to(150, Value::Bytes(vec![9; 40]), &[1], false);
    let e = a.event(150);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Bytes(vec![9; 40]))
    );
    // C saw none of it.
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        c.pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !c.inbox
            .iter()
            .any(|(m, _)| matches!(m, Msg::Event(e) if e.code == 150 || e.code == 82)),
        "C got another player's Bolt traffic"
    );
    host.stop();
}

/// Photon Fusion in Host mode: the room asks for the Fusion plugin, and PeerParty's
/// answers as actor 0 (fusion.rs): Join confirmations, Start naming the host, the
/// client's and host's addresses passed across; then game data relays as event 101.
#[test]
fn fusion_host_and_client_meet_through_the_plugin() {
    use super::fusion::{self, Body, Message, Version};
    let v = Version {
        protocol: 6,
        fusion: (2, 0, 6),
    };
    let send = |c: &mut Client, body: Body| {
        c.raise_to(
            100,
            Value::Bytes(fusion::encode(&Message::new(v, body))),
            &[0],
            true,
        )
    };
    let recv = |c: &mut Client| -> Vec<Body> {
        let e = c.event(100);
        assert_eq!(
            param(&e.params, key::ACTOR_NR),
            None,
            "plugin events have no sender"
        );
        fusion::decode(
            param(&e.params, key::DATA)
                .and_then(Value::as_bytes)
                .unwrap(),
        )
        .into_iter()
        .map(|m| m.body)
        .collect()
    };
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let mut a = to_game("A", ns, "a", Proto::V18, op::CREATE_GAME, "fusion", None);
    send(
        &mut a,
        Body::Join {
            kind: 1,
            game_mode: fusion::CLIENT_SERVER,
            peer_mode: fusion::PEER_SERVER,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    );
    assert!(matches!(recv(&mut a)[..], [Body::Join { kind: 2, .. }]));
    assert!(matches!(
        recv(&mut a)[..],
        [Body::Start {
            remote_server: 1,
            ..
        }]
    ));
    send(
        &mut a,
        Body::ReflexiveInfo {
            actor: 1,
            public: [0; 3],
            private: [7, 0, 0],
            nat: 2,
            unique_id: None,
        },
    );
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "fusion", None);
    send(
        &mut b,
        Body::Join {
            kind: 1,
            game_mode: fusion::CLIENT_SERVER,
            peer_mode: fusion::PEER_CLIENT,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    );
    assert!(matches!(recv(&mut b)[..], [Body::Join { kind: 2, .. }]));
    assert!(matches!(
        recv(&mut b)[..],
        [Body::Start {
            remote_server: 1,
            ..
        }]
    ));
    send(
        &mut b,
        Body::ReflexiveInfo {
            actor: 2,
            public: [0; 3],
            private: [8, 0, 0],
            nat: 2,
            unique_id: None,
        },
    );
    assert!(matches!(
        recv(&mut a)[..],
        [Body::ReflexiveInfo {
            actor: 2,
            private: [8, 0, 0],
            ..
        }]
    ));
    assert!(matches!(
        recv(&mut b)[..],
        [Body::ReflexiveInfo {
            actor: 1,
            private: [7, 0, 0],
            ..
        }]
    ));
    // Relayed game data.
    b.raise_to(101, Value::Bytes(vec![1, 2, 3]), &[1], false);
    let e = a.event(101);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Bytes(vec![1, 2, 3]))
    );
    let logs = logs.lock().join(
        "
",
    );
    assert!(logs.contains("Fusion host joined as actor 1"), "{logs}");
    host.stop();
}

/// Fusion Shared mode end to end: two peers join, connect to the plugin's server through
/// the room (event 101 to actor 0) and get its state packets every tick.
#[test]
fn fusion_shared_peers_connect_to_the_plugin_server() {
    use super::fusion::{self, Body, Message, Version};
    let v = Version {
        protocol: 6,
        fusion: (2, 0, 6),
    };
    let send = |c: &mut Client, body: Body| {
        c.raise_to(
            100,
            Value::Bytes(fusion::encode(&Message::new(v, body))),
            &[0],
            true,
        )
    };
    let recv = |c: &mut Client| -> Vec<Body> {
        let e = c.event(100);
        fusion::decode(
            param(&e.params, key::DATA)
                .and_then(Value::as_bytes)
                .unwrap(),
        )
        .into_iter()
        .map(|m| m.body)
        .collect()
    };
    let relay = |c: &mut Client| -> Vec<u8> {
        let e = c.event(101);
        assert_eq!(
            param(&e.params, key::ACTOR_NR),
            Some(&Value::Int(0)),
            "the server's packets come from actor 0"
        );
        param(&e.params, key::DATA)
            .and_then(Value::as_bytes)
            .unwrap()
            .to_vec()
    };
    let connect = |id: u8| {
        let mut b = vec![0u8; 152];
        b[0] = 1;
        b[1] = 1;
        b[8] = id;
        Value::Bytes(b)
    };
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let mut a = to_game("A", ns, "a", Proto::V18, op::CREATE_GAME, "fusion", None);
    send(
        &mut a,
        Body::Join {
            kind: 1,
            game_mode: fusion::SHARED,
            peer_mode: fusion::PEER_CLIENT,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    );
    assert!(matches!(recv(&mut a)[..], [Body::Join { kind: 2, .. }]));
    assert!(matches!(
        recv(&mut a)[..],
        [Body::Start {
            requests: fusion::start_requests::CONNECT_TO_SHARED,
            ..
        }]
    ));
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "fusion", None);
    send(
        &mut b,
        Body::Join {
            kind: 1,
            game_mode: fusion::SHARED,
            peer_mode: fusion::PEER_CLIENT,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    );
    assert!(matches!(recv(&mut b)[..], [Body::Join { kind: 2, .. }]));
    assert!(matches!(recv(&mut b)[..], [Body::Start { .. }]));
    a.raise_to(101, connect(0xa1), &[0], false);
    let accepted = relay(&mut a);
    assert_eq!((accepted[0], accepted[1], accepted[16]), (1, 2, 0xa1));
    b.raise_to(101, connect(0xb2), &[0], false);
    let accepted = relay(&mut b);
    assert_eq!((accepted[0], accepted[1], accepted[16]), (1, 2, 0xb2));
    assert_ne!(accepted[24], 0);
    // State packets (notify data) follow on the server's own clock.
    let state = relay(&mut a);
    assert_eq!(state[0], 3, "a notify data packet");
    let logs = logs.lock().join(
        "
",
    );
    assert!(logs.contains("Fusion Shared server up"), "{logs}");
    assert!(logs.contains("Fusion Shared player 1 is actor 2"), "{logs}");
    // Fusion's client sizes its player list from the room's MaxPlayers, sent as an int:
    // a room left at "any" made a Fusion client throw IndexOutOfRange on the Accepted and
    // shut down.
    assert!(
        logs.contains("created room 'fusion' as actor 1 (1/2 players)"),
        "{logs}"
    );
    host.stop();
}

/// Fusion 2.1 Shared mode: a peer's request to make another the master client
/// (`NetworkRunner.SetMasterClient`, ChangeMasterClient to the plugin) makes it the
/// room's master client, which every peer sees as a room property change.
#[test]
fn fusion_2_1_master_client_requests_change_the_rooms_master_client() {
    use super::fusion::{self, Body, Message, Version};
    let v = Version {
        protocol: 12,
        fusion: (2, 1, 1),
    };
    let send = |c: &mut Client, body: Body| {
        c.raise_to(
            100,
            Value::Bytes(fusion::encode(&Message::new(v, body))),
            &[0],
            true,
        )
    };
    let join = || Body::Join {
        kind: 1,
        game_mode: fusion::SHARED,
        peer_mode: fusion::PEER_CLIENT,
        requests: 0,
        unique_id: None,
        player_ref: 0,
        player_counter: 0,
    };
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let mut a = to_game("A", ns, "a", Proto::V18, op::CREATE_GAME, "fusion", None);
    send(&mut a, join());
    a.event(100);
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "fusion", None);
    send(&mut b, join());
    b.event(100);
    send(&mut a, Body::ChangeMasterClient { candidate: 2 });
    for c in [&mut a, &mut b] {
        let e = c.event(ev::PROPERTIES_CHANGED);
        let props = param(&e.params, key::PROPERTIES)
            .and_then(Value::as_table)
            .unwrap()
            .clone();
        assert_eq!(table_get(&props, &Value::Byte(248)), Some(&Value::Int(2)));
    }
    let logs = logs.lock().join("\n");
    assert!(
        logs.contains("actor 2 is the master client of room 'fusion' now"),
        "{logs}"
    );
    host.stop();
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

#[test]
fn tcp_clients_sign_in_and_are_redirected_over_tcp() {
    use std::io::{Read, Write};
    let (host, logs) = start();
    assert!(host.tcp_ports.iter().all(|p| *p != 0));
    let mut n = TcpClient::connect(host.tcp_ports[0], Proto::V18);
    // Ping: 5 bytes out, 9 back with our time in the last four.
    n.s.write_all(&[0xF0, 0, 0, 0x30, 0x39]).unwrap();
    let mut pong = [0u8; 9];
    n.s.read_exact(&mut pong).unwrap();
    assert_eq!((pong[0], &pong[5..]), (0xF0, &[0u8, 0, 0x30, 0x39][..]));
    let auth = n.request(
        op::AUTHENTICATE,
        vec![
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::APP_VERSION, Value::Str("1".into())),
        ],
    );
    assert_eq!(auth.ret, 0, "{:?}", auth.debug);
    let master = addr(&str_param(&auth, key::ADDRESS));
    assert_eq!(
        master.port(),
        host.tcp_ports[1],
        "a TCP client is sent to the master's TCP port"
    );
    let token = str_param(&auth, key::TOKEN);
    let mut m = TcpClient::connect(master.port(), Proto::V18);
    let r = m.request(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    assert_eq!(r.ret, 0);
    let r = m.request(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("tcproom".into()))],
    );
    assert_eq!(r.ret, 0, "{:?}", r.debug);
    assert_eq!(addr(&str_param(&r, key::ADDRESS)).port(), host.tcp_ports[2]);
    let logs = logs.lock().join("\n");
    assert!(logs.contains("TCP"), "{logs}");
    host.stop();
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

#[test]
fn a_websocket_sign_in_is_sent_on_with_the_protocol_it_expects() {
    let (host, _logs) = start();
    assert!(host.ws_ports[0] != 0);
    let once = |expected: u8| {
        vec![
            (key::APP_VERSION, Value::Str("1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::REGION, Value::Str("eu".into())),
            (key::EXPECTED_PROTOCOL, Value::Byte(expected)),
            (193, Value::Byte(0)),
        ]
    };
    // AuthOnceWss with UDP next (Realtime v5's default): the master's UDP address.
    let mut n = WsClient::connect(host.ws_ports[0]);
    let auth = n.request(op::AUTHENTICATE_ONCE, once(0));
    assert_eq!(auth.ret, 0, "{:?}", auth.debug);
    let master = addr(&str_param(&auth, key::ADDRESS));
    assert_eq!(
        master.port(),
        host.ports[0][1],
        "a UDP client is sent to the master's UDP port"
    );
    let Some(Value::Dict(_, enc)) = param(&auth.params, key::ENCRYPTION_DATA) else {
        panic!("no EncryptionData: {auth:?}")
    };
    let secret: [u8; 32] = enc
        .iter()
        .find(|(k, _)| *k == Value::Byte(1))
        .unwrap()
        .1
        .as_bytes()
        .unwrap()
        .try_into()
        .unwrap();
    let token = str_param(&auth, key::TOKEN);
    // ... where its token signs it in over UDP.
    let mut m = Client::connect(
        "v5",
        master,
        Proto::V18,
        Some(http_init(Proto::V18, &token)),
    );
    let Msg::Response(r) =
        m.wait(|m| matches!(m, Msg::Response(r) if r.code == op::AUTHENTICATE_ONCE))
    else {
        unreachable!()
    };
    assert_eq!(r.ret, 0, "{r:?}");
    m.aes = Some(Aes256::new(&secret));
    m.ok(op::JOIN_LOBBY, vec![]);
    // TCP next: the master's TCP port; WebSocket next (or none said): its ws:// address.
    let mut n = WsClient::connect(host.ws_ports[0]);
    let auth = n.request(op::AUTHENTICATE_ONCE, once(1));
    assert_eq!(
        addr(&str_param(&auth, key::ADDRESS)).port(),
        host.tcp_ports[1]
    );
    for expected in [4, 5] {
        let mut n = WsClient::connect(host.ws_ports[0]);
        let auth = n.request(op::AUTHENTICATE_ONCE, once(expected));
        assert_eq!(
            str_param(&auth, key::ADDRESS),
            format!("ws://127.0.0.1:{}", host.ws_ports[1])
        );
    }
    host.stop();
}

#[test]
fn join_game_and_join_random_match_same_app_id_across_app_versions() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // Host signs in with app_version "1.0.0_2.27" and creates room "CODE42".
    let mut a = Client::connect("A", ns, Proto::V18, None);
    let r = a.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0.0_2.27".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str("host-user".into())),
        ],
    );
    let master_a = addr(&str_param(&r, key::ADDRESS));
    let tok_a = str_param(&r, key::TOKEN);
    let mut ma = Client::connect("MA", master_a, Proto::V18, None);
    ma.ok(
        op::AUTHENTICATE,
        vec![(key::TOKEN, Value::Str(tok_a.clone()))],
    );
    ma.ok(op::JOIN_LOBBY, vec![]);
    let cr = ma.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    let gs_a = addr(&str_param(&cr, key::ADDRESS));
    let mut ga = Client::connect("GA", gs_a, Proto::V18, None);
    ga.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    ga.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );

    // Joiner signs in with the SAME app_id but a different app_version string:
    // creating a duplicate room with the same code is rejected, and joining "CODE42" succeeds.
    let mut b = Client::connect("B", ns, Proto::V18, None);
    let r = b.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.2.0-alt_2.27".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str("join-user".into())),
        ],
    );
    let master_b = addr(&str_param(&r, key::ADDRESS));
    let tok_b = str_param(&r, key::TOKEN);
    let mut mb = Client::connect("MB", master_b, Proto::V18, None);
    mb.ok(
        op::AUTHENTICATE,
        vec![(key::TOKEN, Value::Str(tok_b.clone()))],
    );
    mb.ok(op::JOIN_LOBBY, vec![]);
    let dup = mb.request(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    assert_eq!(dup.ret, err::GAME_ID_ALREADY_EXISTS);
    let jr = mb.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    let gs_b = addr(&str_param(&jr, key::ADDRESS));
    let mut gb = Client::connect("GB", gs_b, Proto::V18, None);
    gb.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    let joined = gb.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(2)));

    // A third client with another app_version under the same app_id finds and joins "CODE42" via JOIN_RANDOM_GAME.
    let mut c = Client::connect("C", ns, Proto::V18, None);
    let r = c.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("other-ver".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str("rand-user".into())),
        ],
    );
    let master_c = addr(&str_param(&r, key::ADDRESS));
    let tok_c = str_param(&r, key::TOKEN);
    let mut mc = Client::connect("MC", master_c, Proto::V18, None);
    mc.ok(
        op::AUTHENTICATE,
        vec![(key::TOKEN, Value::Str(tok_c.clone()))],
    );
    mc.ok(op::JOIN_LOBBY, vec![]);
    let rr = mc.ok(op::JOIN_RANDOM_GAME, vec![]);
    assert_eq!(str_param(&rr, key::GAME_ID), "CODE42");
    let gs_c = addr(&str_param(&rr, key::ADDRESS));
    let mut gc = Client::connect("GC", gs_c, Proto::V18, None);
    gc.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_c))]);
    let joined_c = gc.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    assert_eq!(param(&joined_c.params, key::ACTOR_NR), Some(&Value::Int(3)));

    // A client under a DIFFERENT app_id must NOT see or join "CODE42".
    let mut d = Client::connect("D", ns, Proto::V18, None);
    let r = d.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0.0_2.27".into())),
            (key::APPLICATION_ID, Value::Str("other-app-id".into())),
            (key::USER_ID, Value::Str("other-app-user".into())),
        ],
    );
    let master_d = addr(&str_param(&r, key::ADDRESS));
    let tok_d = str_param(&r, key::TOKEN);
    let mut md = Client::connect("MD", master_d, Proto::V18, None);
    md.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_d))]);
    md.ok(op::JOIN_LOBBY, vec![]);
    let miss_join = md.request(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    assert_eq!(miss_join.ret, err::GAME_DOES_NOT_EXIST);
    let miss_rand = md.request(op::JOIN_RANDOM_GAME, vec![]);
    assert_eq!(miss_rand.ret, err::NO_RANDOM_MATCH);

    host.stop();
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

/// Alternative UDP ports (`PORTS[1]` = 27000–27002): full Name -> Master -> Game flow
/// stays on the alternative port set end-to-end.
#[test]
fn alternative_udp_ports_full_flow() {
    assert_eq!(PORTS[1], [27000, 27001, 27002]);
    let (host, _logs) = start();
    let alt_ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[1][0]);

    // Client A: Name -> Master -> Game on alternative ports.
    let mut a_ns = Client::connect("A-ns", alt_ns, Proto::V18, None);
    let auth_a = a_ns.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str("alt-a".into())),
        ],
    );
    let master_a = addr(&str_param(&auth_a, key::ADDRESS));
    assert_eq!(master_a.port(), host.ports[1][1]);
    let tok_a = str_param(&auth_a, key::TOKEN);
    a_ns.leave();

    let mut a_m = Client::connect("A-m", master_a, Proto::V18, None);
    a_m.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    let cr = a_m.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("alt-room".into()))],
    );
    let gs_a = addr(&str_param(&cr, key::ADDRESS));
    assert_eq!(gs_a.port(), host.ports[1][2]);
    let tok_a = str_param(&cr, key::TOKEN);
    a_m.leave();

    let mut a_gs = Client::connect("A-gs", gs_a, Proto::V18, None);
    a_gs.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    let joined_a = a_gs.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("alt-room".into()))],
    );
    assert_eq!(param(&joined_a.params, key::ACTOR_NR), Some(&Value::Int(1)));
    a_gs.event(ev::JOIN);

    // Client B joins the room through the alternative ports too.
    let mut b_m = auth_to_master("B", alt_ns, "alt-b", Proto::V18);
    let jr = b_m.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("alt-room".into()))],
    );
    let gs_b = addr(&str_param(&jr, key::ADDRESS));
    assert_eq!(gs_b.port(), host.ports[1][2]);
    let tok_b = str_param(&jr, key::TOKEN);
    b_m.leave();

    let mut b_gs = Client::connect("B-gs", gs_b, Proto::V18, None);
    b_gs.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    let joined_b = b_gs.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("alt-room".into()))],
    );
    assert_eq!(param(&joined_b.params, key::ACTOR_NR), Some(&Value::Int(2)));

    a_gs.raise(5, Value::Str("alt-ping".into()), 0, true);
    let e = b_gs.event(5);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(1)));
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Str("alt-ping".into()))
    );

    a_gs.leave();
    b_gs.leave();
    host.stop();
}

/// `JoinMode::JoinOrRejoin (2)`: joins fresh when no inactive actor exists, and reclaims
/// the same actor number and properties after leaving inactive with `PlayerTTL > 0`.
#[test]
fn join_or_rejoin_fresh_join_and_rejoin_after_disconnect() {
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // A creates a room with PlayerTTL = 60s.
    let mut a_m = auth_to_master("A", ns, "alice", Proto::V18);
    let cr = a_m.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("rejoin-room".into()))],
    );
    let (gs_a, tok_a) = (
        addr(&str_param(&cr, key::ADDRESS)),
        str_param(&cr, key::TOKEN),
    );
    a_m.leave();
    let mut a = Client::connect("A-gs", gs_a, Proto::V18, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    a.ok(
        op::CREATE_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::PLAYER_TTL, Value::Int(60_000)),
            (key::EMPTY_ROOM_TTL, Value::Int(60_000)),
        ],
    );
    a.event(ev::JOIN);

    // B joins with JoinMode = 2 (JoinOrRejoin) when no inactive actor exists -> fresh join as actor 2.
    let mut b_m = auth_to_master("B1", ns, "bob", Proto::V18);
    let jr = b_m.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::JOIN_MODE, Value::Byte(2)),
        ],
    );
    let (gs_b, tok_b) = (
        addr(&str_param(&jr, key::ADDRESS)),
        str_param(&jr, key::TOKEN),
    );
    b_m.leave();
    let mut b = Client::connect("B1-gs", gs_b, Proto::V18, None);
    b.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    let joined = b.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::JOIN_MODE, Value::Byte(2)),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![(Value::Str("hp".into()), Value::Int(100))]),
            ),
        ],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(2)));
    a.event(ev::JOIN);

    // B leaves inactive and disconnects.
    b.ok(op::LEAVE, vec![(key::IS_INACTIVE, Value::Bool(true))]);
    b.leave();
    let left = a.event(ev::LEAVE);
    assert_eq!(param(&left.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&left.params, key::IS_INACTIVE),
        Some(&Value::Bool(true))
    );

    // B reconnects with JoinMode = 2 (JoinOrRejoin): reclaims actor 2 with old + new props.
    let mut b2_m = auth_to_master("B2", ns, "bob", Proto::V18);
    let jr2 = b2_m.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::JOIN_MODE, Value::Byte(2)),
        ],
    );
    let (gs_b2, tok_b2) = (
        addr(&str_param(&jr2, key::ADDRESS)),
        str_param(&jr2, key::TOKEN),
    );
    b2_m.leave();
    let mut b2 = Client::connect("B2-gs", gs_b2, Proto::V18, None);
    b2.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b2))]);
    let rejoined = b2.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::JOIN_MODE, Value::Byte(2)),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![(Value::Str("rejoined".into()), Value::Bool(true))]),
            ),
        ],
    );
    assert_eq!(param(&rejoined.params, key::ACTOR_NR), Some(&Value::Int(2)));

    let ev_join = a.event(ev::JOIN);
    assert_eq!(param(&ev_join.params, key::ACTOR_NR), Some(&Value::Int(2)));
    let p = param(&ev_join.params, key::PLAYER_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(p, &Value::Str("hp".into())),
        Some(&Value::Int(100))
    );
    assert_eq!(
        table_get(p, &Value::Str("rejoined".into())),
        Some(&Value::Bool(true))
    );
    assert_eq!(table_get(p, &Value::Byte(prop::ACTOR_INACTIVE)), None);

    a.leave();
    b2.leave();
    let logs = logs.lock().join("\n");
    assert!(
        logs.contains("rejoined room 'rejoin-room' as actor 2"),
        "{logs}"
    );
    host.stop();
}

/// Event cache slices (`10..=13`) and legacy PUN Classic cache ops (`1` MergeCache,
/// `2` ReplaceCache, `3` RemoveCache) replay accurately to late joiners.
#[test]
fn event_cache_slices_and_legacy_ops_replayed_to_late_joiners() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // A creates room with DELETE_NULL_PROPS enabled so MergeCache null-key deletion is exercised.
    let mut a_m = auth_to_master("A", ns, "alice", Proto::V18);
    let cr = a_m.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("cache-room".into()))],
    );
    let (gs_a, tok_a) = (
        addr(&str_param(&cr, key::ADDRESS)),
        str_param(&cr, key::TOKEN),
    );
    a_m.leave();
    let mut a = Client::connect("A-gs", gs_a, Proto::V18, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    a.ok(
        op::CREATE_GAME,
        vec![
            (key::GAME_ID, Value::Str("cache-room".into())),
            (
                key::GAME_FLAGS,
                Value::Int(
                    (flag::CHECK_USER_ON_JOIN
                        | flag::DELETE_CACHE_ON_LEAVE
                        | flag::DELETE_NULL_PROPS) as i32,
                ),
            ),
        ],
    );
    a.event(ev::JOIN);

    // B joins early to observe live broadcasts.
    let mut b = to_game(
        "B",
        ns,
        "bob",
        Proto::V18,
        op::JOIN_GAME,
        "cache-room",
        None,
    );
    b.event(ev::JOIN);
    a.event(ev::JOIN);

    // --- Cache slices (10..=13) ---
    // Slice 0: event 20
    a.raise(20, Value::Str("s0".into()), 4, true);
    b.event(20);
    // Op 10: SliceIncreaseIndex -> slice 1, event 21
    a.raise_params(vec![(key::CACHE, Value::Byte(10))], true);
    a.raise(21, Value::Str("s1".into()), 4, true);
    b.event(21);
    // Op 11: SliceSetIndex(5) -> event 22
    a.raise_params(
        vec![
            (key::CACHE, Value::Byte(11)),
            (key::CACHE_SLICE_INDEX, Value::Int(5)),
        ],
        true,
    );
    a.raise(22, Value::Str("s5".into()), 4, true);
    b.event(22);
    // Op 11: SliceSetIndex(7) -> event 23
    a.raise_params(
        vec![
            (key::CACHE, Value::Byte(11)),
            (key::CACHE_SLICE_INDEX, Value::Int(7)),
        ],
        true,
    );
    a.raise(23, Value::Str("s7".into()), 4, true);
    b.event(23);
    // Op 12: SlicePurgeIndex(5) -> purges event 22
    a.raise_params(
        vec![
            (key::CACHE, Value::Byte(12)),
            (key::CACHE_SLICE_INDEX, Value::Int(5)),
        ],
        true,
    );
    // Op 13: SlicePurgeUpToIndex(1) -> purges slices <= 1 (events 20 and 21)
    a.raise_params(
        vec![
            (key::CACHE, Value::Byte(13)),
            (key::CACHE_SLICE_INDEX, Value::Int(1)),
        ],
        true,
    );

    // --- Legacy op 1: MergeCache ---
    a.raise(
        30,
        Value::Hashtable(vec![
            (Value::Str("a".into()), Value::Int(1)),
            (Value::Str("b".into()), Value::Int(2)),
            (Value::Str("drop".into()), Value::Int(9)),
        ]),
        1,
        true,
    );
    assert_eq!(
        param(&b.event(30).params, key::ACTOR_NR),
        Some(&Value::Int(1))
    );
    a.raise(
        30,
        Value::Hashtable(vec![
            (Value::Str("b".into()), Value::Int(20)),
            (Value::Str("c".into()), Value::Int(30)),
            (Value::Str("drop".into()), Value::Null),
        ]),
        1,
        true,
    );
    assert_eq!(
        param(&b.event(30).params, key::ACTOR_NR),
        Some(&Value::Int(1))
    );

    // --- Legacy op 2: ReplaceCache ---
    a.raise(31, Value::Str("old".into()), 4, true);
    assert_eq!(
        param(&b.event(31).params, key::DATA),
        Some(&Value::Str("old".into()))
    );
    a.raise(31, Value::Str("new".into()), 2, true);
    assert_eq!(
        param(&b.event(31).params, key::DATA),
        Some(&Value::Str("new".into()))
    );

    // --- Legacy op 3: RemoveCache ---
    a.raise(32, Value::Str("gone".into()), 4, true);
    b.event(32);
    a.raise(33, Value::Str("kept".into()), 4, true);
    b.event(33);
    // Remove code 32 from A's cache (must NOT broadcast).
    a.raise_params(
        vec![(key::CODE, Value::Byte(32)), (key::CACHE, Value::Byte(3))],
        true,
    );
    // B caches two events (40, 41) then removes all its own cached events with code = 0.
    b.raise(40, Value::Str("b0".into()), 4, true);
    a.event(40);
    b.raise(41, Value::Str("b1".into()), 4, true);
    a.event(41);
    b.raise_params(
        vec![(key::CODE, Value::Byte(0)), (key::CACHE, Value::Byte(3))],
        true,
    );

    std::thread::sleep(Duration::from_millis(120));
    a.pump();
    b.pump();
    // Verify RemoveCache did not broadcast event 32 to B or event 0 to A.
    assert!(
        !b.inbox
            .iter()
            .any(|(m, _)| matches!(m, Msg::Event(e) if e.code == 32)),
        "RemoveCache must not broadcast: {:?}",
        b.inbox
    );

    // Late joiner C joins and receives only the surviving cached events.
    let mut c = to_game(
        "C",
        ns,
        "carol",
        Proto::V18,
        op::JOIN_GAME,
        "cache-room",
        None,
    );
    assert_eq!(
        param(&c.event(23).params, key::DATA),
        Some(&Value::Str("s7".into()))
    );
    let ev30 = c.event(30);
    let merged = param(&ev30.params, key::DATA).unwrap().as_table().unwrap();
    assert_eq!(
        table_get(merged, &Value::Str("a".into())),
        Some(&Value::Int(1))
    );
    assert_eq!(
        table_get(merged, &Value::Str("b".into())),
        Some(&Value::Int(20))
    );
    assert_eq!(
        table_get(merged, &Value::Str("c".into())),
        Some(&Value::Int(30))
    );
    assert_eq!(table_get(merged, &Value::Str("drop".into())), None);
    assert_eq!(
        param(&c.event(31).params, key::DATA),
        Some(&Value::Str("new".into()))
    );
    assert_eq!(
        param(&c.event(33).params, key::DATA),
        Some(&Value::Str("kept".into()))
    );

    std::thread::sleep(Duration::from_millis(150));
    c.pump();
    for removed in [20u8, 21, 22, 32, 40, 41] {
        assert!(
            !c.inbox
                .iter()
                .any(|(m, _)| matches!(m, Msg::Event(e) if e.code == removed)),
            "late joiner should not receive purged/removed event {removed}: {:?}",
            c.inbox
        );
    }

    a.leave();
    b.leave();
    c.leave();
    host.stop();
}

/// `GetProperties` (op 251) filters room properties, actor properties, and actor lists.
#[test]
fn get_properties_filters_room_and_actor_properties() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    let mut a_m = auth_to_master("A", ns, "alice", Proto::V18);
    let cr = a_m.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("props-room".into()))],
    );
    let (gs_a, tok_a) = (
        addr(&str_param(&cr, key::ADDRESS)),
        str_param(&cr, key::TOKEN),
    );
    a_m.leave();
    let mut a = Client::connect("A-gs", gs_a, Proto::V18, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    a.ok(
        op::CREATE_GAME,
        vec![
            (key::GAME_ID, Value::Str("props-room".into())),
            (
                key::GAME_PROPERTIES,
                Value::Hashtable(vec![
                    (Value::Str("mode".into()), Value::Str("coop".into())),
                    (Value::Str("map".into()), Value::Str("desert".into())),
                    (Value::Str("secret".into()), Value::Int(42)),
                ]),
            ),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![
                    (Value::Byte(prop::ACTOR_NAME), Value::Str("Alice".into())),
                    (Value::Str("role".into()), Value::Str("tank".into())),
                    (Value::Str("ready".into()), Value::Bool(true)),
                ]),
            ),
        ],
    );
    a.event(ev::JOIN);

    let mut b_m = auth_to_master("B", ns, "bob", Proto::V18);
    let jr = b_m.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("props-room".into()))],
    );
    let (gs_b, tok_b) = (
        addr(&str_param(&jr, key::ADDRESS)),
        str_param(&jr, key::TOKEN),
    );
    b_m.leave();
    let mut b = Client::connect("B-gs", gs_b, Proto::V18, None);
    b.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    b.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("props-room".into())),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![
                    (Value::Byte(prop::ACTOR_NAME), Value::Str("Bob".into())),
                    (Value::Str("role".into()), Value::Str("healer".into())),
                    (Value::Str("ready".into()), Value::Bool(false)),
                ]),
            ),
        ],
    );
    b.event(ev::JOIN);

    // 1) Room properties only, filtered by key list.
    let r1 = b.ok(
        op::GET_PROPERTIES,
        vec![
            (key::PROPERTIES, Value::Byte(1)),
            (
                key::GAME_PROPERTIES,
                Value::Strs(vec!["mode".into(), "map".into()]),
            ),
        ],
    );
    let gp = param(&r1.params, key::GAME_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(gp, &Value::Str("mode".into())),
        Some(&Value::Str("coop".into()))
    );
    assert_eq!(
        table_get(gp, &Value::Str("map".into())),
        Some(&Value::Str("desert".into()))
    );
    assert_eq!(table_get(gp, &Value::Str("secret".into())), None);
    assert_eq!(param(&r1.params, key::PLAYER_PROPERTIES), None);

    // 2) Actor properties only, filtered by actor list and key list.
    let r2 = a.ok(
        op::GET_PROPERTIES,
        vec![
            (key::PROPERTIES, Value::Byte(2)),
            (key::ACTOR_LIST, Value::Ints(vec![2])),
            (key::PLAYER_PROPERTIES, Value::Strs(vec!["role".into()])),
        ],
    );
    assert_eq!(param(&r2.params, key::GAME_PROPERTIES), None);
    let actors = param(&r2.params, key::PLAYER_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(table_get(actors, &Value::Int(1)), None);
    let bob_props = table_get(actors, &Value::Int(2))
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(bob_props, &Value::Str("role".into())),
        Some(&Value::Str("healer".into()))
    );
    assert_eq!(table_get(bob_props, &Value::Str("ready".into())), None);

    // 3) Unfiltered both room and actor properties (prop_type = 3).
    let r3 = a.ok(op::GET_PROPERTIES, vec![(key::PROPERTIES, Value::Byte(3))]);
    let gp3 = param(&r3.params, key::GAME_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(gp3, &Value::Str("secret".into())),
        Some(&Value::Int(42))
    );
    let actors3 = param(&r3.params, key::PLAYER_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert!(table_get(actors3, &Value::Int(1)).is_some());
    assert!(table_get(actors3, &Value::Int(2)).is_some());

    a.leave();
    b.leave();
    host.stop();
}

/// Unnamed SQL lobby (`LOBBY_NAME` omitted, `LOBBY_TYPE = 2`) supports `GetGameList` and
/// `JoinRandomGame` with `COALESCE`, `IS TRUE`, and `||` SQL expressions.
#[test]
fn unnamed_sql_lobby_get_game_list_and_join_random() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    let create_sql_room =
        |name: &'static str, user: &str, room: &str, c0: i32, c1: &str, c2: bool| {
            let mut m = auth_to_master(name, ns, user, Proto::V18);
            let cr = m.ok(
                op::CREATE_GAME,
                vec![
                    (key::GAME_ID, Value::Str(room.into())),
                    (key::LOBBY_TYPE, Value::Byte(2)),
                ],
            );
            let (gs, tok) = (
                addr(&str_param(&cr, key::ADDRESS)),
                str_param(&cr, key::TOKEN),
            );
            m.leave();
            let mut g = Client::connect(name, gs, Proto::V18, None);
            g.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok))]);
            g.ok(
                op::CREATE_GAME,
                vec![
                    (key::GAME_ID, Value::Str(room.into())),
                    (
                        key::GAME_PROPERTIES,
                        Value::Hashtable(vec![
                            (Value::Byte(prop::IS_VISIBLE), Value::Bool(true)),
                            (Value::Byte(prop::IS_OPEN), Value::Bool(true)),
                            (Value::Byte(prop::MAX_PLAYERS), Value::Byte(4)),
                            (
                                Value::Byte(prop::LOBBY_PROPERTIES),
                                Value::Strs(vec!["C0".into(), "C1".into(), "C2".into()]),
                            ),
                            (Value::Str("C0".into()), Value::Int(c0)),
                            (Value::Str("C1".into()), Value::Str(c1.into())),
                            (Value::Str("C2".into()), Value::Bool(c2)),
                        ]),
                    ),
                ],
            );
            g.event(ev::JOIN);
            g
        };

    let r_match = create_sql_room("A1", "host1", "sql-match", 5, "arena", true);
    let r_miss = create_sql_room("A2", "host2", "sql-miss", 1, "other", false);

    let filter = "COALESCE(C5, C0) >= 5 AND C2 IS TRUE AND C1 || '_v1' = 'arena_v1'";
    let mut b_m = auth_to_master("B", ns, "seeker", Proto::V18);
    let list_resp = b_m.ok(
        op::GET_GAME_LIST,
        vec![
            (key::LOBBY_TYPE, Value::Byte(2)),
            (key::SQL_FILTER, Value::Str(filter.into())),
        ],
    );
    let games = param(&list_resp.params, key::GAME_LIST)
        .unwrap()
        .as_table()
        .unwrap();
    assert!(table_get(games, &Value::Str("sql-match".into())).is_some());
    assert!(table_get(games, &Value::Str("sql-miss".into())).is_none());

    let rand_resp = b_m.ok(
        op::JOIN_RANDOM_GAME,
        vec![
            (key::LOBBY_TYPE, Value::Byte(2)),
            (key::SQL_FILTER, Value::Str(filter.into())),
        ],
    );
    assert_eq!(str_param(&rand_resp, key::GAME_ID), "sql-match");
    let (gs_b, tok_b) = (
        addr(&str_param(&rand_resp, key::ADDRESS)),
        str_param(&rand_resp, key::TOKEN),
    );
    b_m.leave();

    let mut b_gs = Client::connect("B-gs", gs_b, Proto::V18, None);
    b_gs.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    let joined = b_gs.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("sql-match".into()))],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(2)));

    r_match.leave();
    r_miss.leave();
    b_gs.leave();
    host.stop();
}

/// Photon Chat `SET_PROPERTIES` (op 8 -> ev 7) and multi-channel `SUBSCRIBE`.
#[test]
fn photon_chat_set_properties_and_multi_channel_subscribe() {
    use super::chat::{ev as cev, key as ckey, op as cop};
    let (host, _logs) = start();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut ann = chat_client("ann", ip, host.ports[0][0], "ann");
    let mut bob = chat_client("bob", ip, host.ports[0][0], "bob");

    ann.ok(
        cop::SUBSCRIBE,
        vec![(
            ckey::CHANNELS,
            Value::Strs(vec!["lobby".into(), "trade".into(), "guild".into()]),
        )],
    );
    let sub_a = ann.event(cev::SUBSCRIBE);
    assert_eq!(
        param(&sub_a.params, ckey::SUBSCRIBE_RESULTS),
        Some(&Value::Bools(vec![true, true, true]))
    );
    assert_eq!(
        param(&sub_a.params, ckey::CHANNELS),
        Some(&Value::Strs(vec![
            "lobby".into(),
            "trade".into(),
            "guild".into()
        ]))
    );

    bob.ok(
        cop::SUBSCRIBE,
        vec![(
            ckey::CHANNELS,
            Value::Strs(vec!["lobby".into(), "guild".into()]),
        )],
    );
    let sub_b = bob.event(cev::SUBSCRIBE);
    assert_eq!(
        param(&sub_b.params, ckey::SUBSCRIBE_RESULTS),
        Some(&Value::Bools(vec![true, true]))
    );

    ann.ok(
        cop::SET_PROPERTIES,
        vec![
            (ckey::CHANNEL, Value::Str("lobby".into())),
            (
                ckey::PROPERTIES,
                Value::Hashtable(vec![
                    (Value::Str("topic".into()), Value::Str("welcome".into())),
                    (Value::Str("locked".into()), Value::Bool(false)),
                ]),
            ),
        ],
    );
    for c in [&mut ann, &mut bob] {
        let e = c.event(cev::PROPERTIES_CHANGED);
        assert_eq!(
            param(&e.params, ckey::CHANNEL),
            Some(&Value::Str("lobby".into()))
        );
        assert_eq!(
            param(&e.params, ckey::SENDER),
            Some(&Value::Str("ann".into()))
        );
        let props = match param(&e.params, ckey::PROPERTIES) {
            Some(Value::Dict(_, t) | Value::Hashtable(t)) => t,
            other => panic!("expected Dict/Hashtable properties, got {other:?}"),
        };
        assert_eq!(
            table_get(props, &Value::Str("topic".into())),
            Some(&Value::Str("welcome".into()))
        );
        assert_eq!(
            table_get(props, &Value::Str("locked".into())),
            Some(&Value::Bool(false))
        );
    }

    ann.ok(
        cop::PUBLISH,
        vec![
            (ckey::CHANNEL, Value::Str("guild".into())),
            (ckey::MESSAGE, Value::Str("raid ready".into())),
        ],
    );
    let msg = bob.event(cev::CHAT_MESSAGES);
    assert_eq!(
        param(&msg.params, ckey::CHANNEL),
        Some(&Value::Str("guild".into()))
    );
    assert_eq!(
        param(&msg.params, ckey::MESSAGES),
        Some(&Value::Objects(vec![Value::Str("raid ready".into())]))
    );

    ann.leave();
    bob.leave();
    host.stop();
}

/// Requesting a Quantum/Deterministic plugin attaches the Quantum deterministic plugin
/// and completes the Join -> Joined + config request handshake over event 100.
#[test]
fn quantum_plugin_attaches_and_completes_join_handshake() {
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // Captured Quantum 1.2.2.0 Join packet (event 100, TargetActors = [0]).
    let join_v122: Vec<u8> = vec![
        0x01, 0x48, 0x00, 0xca, 0x60, 0x70, 0x64, 0x72, 0x70, 0x6e, 0x70, 0x5a, 0x72, 0x66, 0x72,
        0xca, 0x5a, 0x68, 0x68, 0x62, 0xc6, 0x5a, 0xc4, 0x60, 0x6a, 0xc4, 0x5a, 0x62, 0x6c, 0xc2,
        0xc2, 0x6a, 0xcc, 0xc4, 0x68, 0x64, 0x6a, 0x72, 0x68, 0x1c, 0x00, 0xc4, 0xb8, 0xc8, 0xb8,
        0xc8, 0xb8, 0xc0, 0x04, 0x00, 0x00, 0x00, 0x00,
    ];

    for (room, plugin) in [("q-det", "DeterministicPlugin"), ("q-plg", "QuantumPlugin")] {
        let mut m = auth_to_master("Q", ns, room, Proto::V18);
        let cr = m.ok(
            op::CREATE_GAME,
            vec![(key::GAME_ID, Value::Str(room.into()))],
        );
        let (gs, tok) = (
            addr(&str_param(&cr, key::ADDRESS)),
            str_param(&cr, key::TOKEN),
        );
        m.leave();
        let mut g = Client::connect("Q-gs", gs, Proto::V18, None);
        g.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok))]);
        g.ok(
            op::CREATE_GAME,
            vec![
                (key::GAME_ID, Value::Str(room.into())),
                (key::PLUGINS, Value::Strs(vec![plugin.into()])),
            ],
        );
        g.raise_to(100, Value::Bytes(join_v122.clone()), &[0], true);
        let mut got_joined = false;
        let mut got_session_req = false;
        let mut got_runtime_req = false;
        for _ in 0..3 {
            let ev = g.event(100);
            if let Some(Value::Bytes(b)) = param(&ev.params, key::DATA)
                && let Some(&msg_id) = b.first()
            {
                match msg_id {
                    2 => got_joined = true,
                    3 => got_session_req = true,
                    4 => got_runtime_req = true,
                    _ => {}
                }
            }
        }
        assert!(
            got_joined && got_session_req && got_runtime_req,
            "expected Joined + SessionConfig(req) + RuntimeConfig(req) for {plugin}"
        );
        g.leave();
    }

    std::thread::sleep(Duration::from_millis(100));
    let logs = logs.lock().join("\n");
    assert!(
        logs.contains("attaching Quantum deterministic plugin")
            && logs.contains("DeterministicPlugin")
            && logs.contains("QuantumPlugin"),
        "{logs}"
    );
    host.stop();
}

/// WebRpc (op 219) succeeds cleanly on both Master and Game servers over v16 and v18.
#[test]
fn web_rpc_succeeds_on_master_and_game_over_v16_and_v18() {
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    for (proto, tag) in [(Proto::V16, "v16"), (Proto::V18, "v18")] {
        let mut m = auth_to_master("W", ns, &format!("user-{tag}"), proto);
        let r_master = m.ok(
            op::WEB_RPC,
            vec![(key::URI_PATH, Value::Str(format!("MasterRpc/{tag}")))],
        );
        assert_eq!(
            param(&r_master.params, key::URI_PATH),
            Some(&Value::Str(format!("MasterRpc/{tag}")))
        );
        assert_eq!(
            param(&r_master.params, key::WEB_RPC_RETURN_CODE),
            Some(&Value::Byte(0))
        );
        assert_eq!(
            param(&r_master.params, key::WEB_RPC_RETURN_MESSAGE),
            Some(&Value::Str(String::new()))
        );
        assert_eq!(
            param(&r_master.params, key::WEB_RPC_PARAMETERS),
            Some(&Value::Dict(
                DictTy {
                    key: Ty::Str,
                    val: Ty::Any,
                },
                vec![],
            ))
        );

        let room = format!("webrpc-{tag}");
        let cr = m.ok(
            op::CREATE_GAME,
            vec![(key::GAME_ID, Value::Str(room.clone()))],
        );
        let (gs, tok) = (
            addr(&str_param(&cr, key::ADDRESS)),
            str_param(&cr, key::TOKEN),
        );
        m.leave();

        let mut g = Client::connect("W-gs", gs, proto, None);
        g.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok))]);
        g.ok(op::CREATE_GAME, vec![(key::GAME_ID, Value::Str(room))]);

        let r_game = g.ok(
            op::WEB_RPC,
            vec![(key::URI_PATH, Value::Str(format!("GameRpc/{tag}")))],
        );
        assert_eq!(
            param(&r_game.params, key::URI_PATH),
            Some(&Value::Str(format!("GameRpc/{tag}")))
        );
        assert_eq!(
            param(&r_game.params, key::WEB_RPC_RETURN_CODE),
            Some(&Value::Byte(0))
        );
        assert_eq!(
            param(&r_game.params, key::WEB_RPC_RETURN_MESSAGE),
            Some(&Value::Str(String::new()))
        );
        assert_eq!(
            param(&r_game.params, key::WEB_RPC_PARAMETERS),
            Some(&Value::Dict(
                DictTy {
                    key: Ty::Str,
                    val: Ty::Any,
                },
                vec![],
            ))
        );
        g.leave();
    }

    std::thread::sleep(Duration::from_millis(50));
    let logs = logs.lock().join("\n");
    assert!(
        logs.contains("photon: WebRpc 'MasterRpc/v16' from")
            && logs.contains("photon: WebRpc 'GameRpc/v18' from"),
        "{logs}"
    );
    host.stop();
}
