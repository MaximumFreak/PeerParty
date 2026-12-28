//! A classic game against its two servers, from packets one sent.

use super::*;

const PEER: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50_001));
const PLAYER: u8 = 0x3f;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// The game's side of one server.
struct Game {
    classic: Classic,
    server: QuazalEndpoint,
}

impl Game {
    fn new(is_auth: bool) -> Self {
        Self {
            classic: Classic::default(),
            server: QuazalEndpoint::new(is_auth, Ipv4Addr::LOCALHOST, 21036),
        }
    }

    fn send(&mut self, data: &[u8]) -> Vec<PrudpPacket> {
        let said = self.classic.handle(&mut self.server, data, PEER);
        said.expect("a classic packet")
            .iter()
            .map(|d| {
                let p = PrudpPacket::parse(d).unwrap();
                assert!(p.verify_v0_checksum(d, KEY));
                p
            })
            .collect()
    }

    /// Opens user `src`'s connection, signed `sig`.
    fn connect(&mut self, src: u8, sig: [u8; 4], payload: Vec<u8>) -> Vec<PrudpPacket> {
        self.send(&packet(src, TYPE_SYN, 0, &[0; 4], Vec::new()));
        let mut p = packet_of(src, TYPE_CONNECT, 1, payload);
        p.conn_sig = sig.to_vec();
        self.send(&encode(&p))
    }

    /// A request; the acknowledgement is checked and the answer's result given.
    fn ask(&mut self, src: u8, seq: u16, request: &[u8], sig: [u8; 4]) -> Vec<u8> {
        let said = self.send(&encode(&packet_of(src, TYPE_DATA, seq, wrap(request))));
        assert_eq!((said[0].pkt_type, said[0].flags), (TYPE_DATA, FLAG_ACK));
        assert_eq!(said[0].seq_id, seq);
        assert!(
            said.iter().all(|p| p.signature == sig),
            "signed for {src:x}"
        );
        let answer = unwrap(&said[1].payload).unwrap();
        match rmc::parse_rmc_response(&answer).unwrap() {
            rmc::RmcResponse::Ok { result, .. } => result,
            rmc::RmcResponse::Err { error_code, .. } => panic!("{error_code:#x}"),
        }
    }
}

/// The checksum key of those packets.
const KEY: u8 = 0x95;

fn packet_of(src: u8, pkt_type: u8, seq: u16, payload: Vec<u8>) -> PrudpPacket {
    let seen = PrudpPacket::parse(&hex("3f31310550505542010014047b7f85")).unwrap();
    PrudpPacket {
        src: prudp::VPort::from_byte(src),
        pkt_type,
        seq_id: seq,
        payload,
        ..seen
    }
}

fn packet(src: u8, pkt_type: u8, seq: u16, sig: &[u8], payload: Vec<u8>) -> Vec<u8> {
    let mut p = packet_of(src, pkt_type, seq, payload);
    p.signature = sig.to_vec();
    encode(&p)
}

fn encode(p: &PrudpPacket) -> Vec<u8> {
    p.encode_with_csum_len(KEY, false)
}

fn login(method: u32, name: &str) -> Vec<u8> {
    let mut w = DdlWriter::new();
    w.write_string(name);
    rmc::encode_rmc_request(PROTO_TICKET_GRANTING, 7, method, &w.into_bytes())
}

/// Opens a ticket as the game does: the session key, the server and what goes to it.
fn open(ticket: &[u8], pid: u32) -> ([u8; 16], u32, Vec<u8>) {
    let (sealed, mac) = ticket.split_at(ticket.len() - 16);
    let key = user_key(pid);
    assert_eq!(prudp::hmac_md5(&key, sealed), mac, "sealed for {pid}");
    let mut plain = sealed.to_vec();
    Rc4::new(&key).apply(&mut plain);
    let mut r = DdlReader::new(&plain[16..]);
    let (server, inner) = (r.read_u32().unwrap(), r.read_buffer().unwrap());
    (plain[..16].try_into().unwrap(), server, inner)
}

#[test]
fn the_real_first_packets_are_answered_with_the_games_signature() {
    let mut game = Game::new(true);
    let syn = game.send(&hex("3f3120000000000000000000000025"));
    assert_eq!(
        syn[0].conn_sig,
        hex("50505542"),
        "which the CONNECT carries"
    );
    let ack = game.send(&hex("3f31310550505542010014047b7f85"));
    assert_eq!((ack[0].pkt_type, ack[0].flags), (TYPE_CONNECT, FLAG_ACK));
    assert_eq!((ack[0].session_id, ack[0].seq_id), (5, 1));
    assert_eq!(ack[0].signature, hex("14047b7f"));
    assert_eq!(ack[0].conn_sig, [0; 4]);
    let ping = game.send(&hex("3f31240150505542010062"));
    assert_eq!(ping[0].signature, hex("14047b7f"));
}

/// The request the game sent at this point, as far as its trace went.
#[test]
fn a_request_is_wrapped_as_the_game_wraps_it() {
    let sent = hex("0f9344db13752b5005a260fd2a16fbb1ab248796fc");
    assert!(wrap(&login(1, TRACKING)).starts_with(&sent));
    // A compressed one.
    let mut packed = vec![2];
    let body = login(2, &"name".repeat(40));
    packed.extend(miniz_oxide::deflate::compress_to_vec_zlib(&body, 6));
    Rc4::new(DEFAULT_RC4_KEY).apply(&mut packed);
    assert_eq!(unwrap(&packed).unwrap(), body);
    assert_eq!(unwrap(&[]), None);
}

/// Both users log in over one socket with the same numbers, then the player takes its ticket
/// to the Secure server and asks for a session there.
#[test]
fn a_player_logs_in_and_reaches_the_secure_server() {
    let _alone = matches::tests::ALONE.lock();
    let mut auth = Game::new(true);
    let (mine, stats) = ([1, 2, 3, 4], [5, 6, 7, 8]);
    auth.connect(PLAYER, mine, Vec::new());
    auth.connect(0x3e, stats, Vec::new());
    for (src, sig, request, pid) in [
        (0x3e, stats, login(1, TRACKING), TRACKING_PID),
        (PLAYER, mine, login(2, "someone"), local_pid()),
    ] {
        let said = auth.ask(src, 2, &request, sig);
        let mut r = DdlReader::new(&said);
        assert_eq!((r.read_u32(), r.read_u32()), (Some(RESULT_OK), Some(pid)));
        open(&r.read_buffer().unwrap(), pid);
        let url = r.read_string().unwrap();
        assert!(
            url.starts_with("prudps:/address=127.0.0.1;port=21036;"),
            "{url}"
        );
        assert!(url.contains("PID=2;") && url.contains("stream=3;"), "{url}");
    }

    let mut w = DdlWriter::new();
    w.write_u32(local_pid());
    w.write_u32(SECURE_SERVER_PID);
    let request = rmc::encode_rmc_request(PROTO_TICKET_GRANTING, 8, 3, &w.into_bytes());
    let said = auth.ask(PLAYER, 3, &request, mine);
    let mut r = DdlReader::new(&said);
    r.read_u32();
    let (key, server, inner) = open(&r.read_buffer().unwrap(), local_pid());
    assert_eq!(server, SECURE_SERVER_PID);

    // Its proof that it opened the ticket.
    let connect = |key: &[u8; 16], inner: &[u8]| {
        let mut proof = [local_pid(), 1, 0xffff_ffff].map(u32::to_le_bytes).concat();
        Rc4::new(key).apply(&mut proof);
        proof.extend(prudp::hmac_md5(key, &proof));
        let mut w = DdlWriter::new();
        w.write_buffer(inner);
        w.write_buffer(&proof);
        wrap(&w.into_bytes())
    };
    let mut secure = Game::new(false);
    assert!(
        secure
            .connect(PLAYER, mine, connect(&key, &[9; 36]))
            .is_empty()
    );
    let ack = secure.connect(PLAYER, mine, connect(&key, &inner));
    assert_eq!(ack[0].signature, mine);
    assert_eq!(unwrap(&ack[0].payload).unwrap(), [4, 0, 0, 0, 0, 0, 0, 0]);

    // RegisterEx, then a protocol of the common handlers.
    let register = rmc::encode_rmc_request(PROTO_SECURE_CONNECTION, 1, 4, &[0; 4]);
    let said = secure.ask(PLAYER, 2, &register, mine);
    let mut r = DdlReader::new(&said);
    assert_eq!(r.read_u32(), Some(RESULT_OK));
    r.read_u32();
    let url = r.read_string().unwrap();
    assert!(
        url.starts_with("prudps:/address=") && url.ends_with(";port=50001;sid=15;type=3"),
        "{url}"
    );
    let friends = rmc::encode_rmc_request(PROTO_FRIENDS, 2, 1, &[]);
    secure.ask(PLAYER, 3, &friends, mine);
}

#[test]
fn a_repeated_request_gets_the_same_answer_and_a_cut_one_is_joined() {
    let _alone = matches::tests::ALONE.lock();
    let mut auth = Game::new(true);
    auth.connect(PLAYER, [1; 4], Vec::new());
    let request = login(2, "someone");
    let sent = encode(&packet_of(PLAYER, TYPE_DATA, 2, wrap(&request)));
    let first = auth.classic.handle(&mut auth.server, &sent, PEER).unwrap();
    assert_eq!(
        auth.classic.handle(&mut auth.server, &sent, PEER).unwrap(),
        first
    );

    let (a, b) = request.split_at(9);
    let mut part = packet_of(PLAYER, TYPE_DATA, 3, wrap(a));
    part.fragment_id = 1;
    assert_eq!(auth.send(&encode(&part)).len(), 1, "only acknowledged");
    let said = auth.send(&encode(&packet_of(PLAYER, TYPE_DATA, 4, wrap(b))));
    assert_eq!(said.len(), 2);
}

/// The later games' streams are left to `handle_datagram`.
#[test]
fn other_streams_are_not_taken() {
    let mut game = Game::new(true);
    let later = packet(0xaf, TYPE_SYN, 0, &[0; 4], Vec::new());
    assert!(
        game.classic
            .handle(&mut game.server, &later, PEER)
            .is_none()
    );
}

/// The four requests such a game makes once the player is on the Secure server, and the
/// Tracking user's: none may get an error.
#[test]
fn what_the_game_asks_after_the_login_is_answered() {
    let mut secure = Game::new(false);
    secure.connect(PLAYER, [1; 4], Vec::new());
    let mut ask = |seq, proto, method, params: &str| {
        let request = rmc::encode_rmc_request(proto, 33, method, &hex(params));
        secure.ask(PLAYER, seq, &request, [1; 4])
    };
    let account = ask(3, 0x1d, 3, "");
    let mut r = DdlReader::new(&account);
    assert_eq!(r.read_string(), Some(local_profile_uuid()));
    assert_eq!(r.read_string(), Some(local_player_name()));
    assert_eq!(account.last(), Some(&1), "there is one");

    let privileges = ask(4, 0x23, 1, "0600656e2d465200");
    let mut r = DdlReader::new(&privileges);
    let ids = [r.read_u32(), r.read_u32(), r.read_u32()];
    assert_eq!(ids, [Some(1); 3], "one, to play online");
    assert_eq!(r.read_string().unwrap(), "Allow to play online");

    assert!(ask(5, 0x27, 2, "0600656e2d465200").is_empty());
    let friends = ask(6, PROTO_FRIENDS, 13, "00000000fa000000");
    assert!(friends.len() >= 8, "a total and a list");
    assert_eq!(friends[..4], friends[4..8]);
    assert_eq!(ask(7, 0x24, 4, ""), [0; 4]);
}

/// Overlord's settings name the live stage, as a 64-bit integer: a game that finds another one
/// logs out.
#[test]
fn the_overlord_settings_name_the_live_stage() {
    let mut secure = Game::new(false);
    secure.connect(PLAYER, [1; 4], Vec::new());
    let request = rmc::encode_rmc_request(5003, 21, 1, &[]);
    let answer = secure.ask(PLAYER, 2, &request, [1; 4]);
    let mut wanted = vec![1, 0, 0, 0, 17, 0];
    wanted.extend(b"VER_SERVER_STAGE\0");
    wanted.extend([1, 10, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(answer, wanted);
}

/// Nothing published, no news and no challenge: empty lists, not errors.
#[test]
fn what_was_published_is_an_empty_list() {
    let mut secure = Game::new(false);
    secure.connect(PLAYER, [1; 4], Vec::new());
    for (seq, protocol) in [(2, 0x35), (3, 5002), (4, 5007)] {
        let request = rmc::encode_rmc_request(protocol, u32::from(seq), 1, &[]);
        let answer = secure.ask(PLAYER, seq, &request, [1; 4]);
        assert_eq!(answer, [0; 4], "{protocol:#x}");
    }
}

/// A number of a game's own is refused, never answered as what another game calls so: here a
/// ladder's 0x6B, the common handlers' data store.
#[test]
fn a_games_own_protocol_is_not_taken_for_another() {
    let mut secure = Game::new(false);
    secure.connect(PLAYER, [1; 4], Vec::new());
    let conn = secure.classic.conns.values_mut().next().expect("signed in");
    let mut server = QuazalEndpoint::new(false, Ipv4Addr::LOCALHOST, 21036);
    for protocol in [PROTO_DATA_STORE, PROTO_GAME_SESSION] {
        let request = rmc::encode_rmc_request(protocol, 33, 2, &[]);
        let request = rmc::parse_rmc_request(&request).expect("a request");
        assert_eq!(
            conn.answer(&mut server, &request, PEER),
            rmc::encode_rmc_error(protocol, 33, ERR_UNIMPLEMENTED)
        );
    }
}

/// The servers' time, four bytes: a game asks for it again and again when refused.
#[test]
fn the_ladders_time_is_given() {
    let mut secure = Game::new(false);
    secure.connect(PLAYER, [1; 4], Vec::new());
    let request = rmc::encode_rmc_request(0x6b, 33, 1, &[]);
    let said = secure.ask(PLAYER, 2, &request, [1; 4]);
    let time = u32::from_le_bytes(said.try_into().expect("four bytes"));
    assert!(time > 1_700_000_000, "{time}");
}

/// An invite reaches the game as a request on the player's connection, once the player has made
/// one of its own.
#[test]
fn an_invite_is_handed_to_the_signed_in_player() {
    use super::super::super::invites;
    let _alone = matches::tests::ALONE.lock();
    let pid = local_pid();
    let (key, _server, inner) = open(&ticket(pid, SECURE_SERVER_PID), pid);
    let mut proof = [pid, 1, 0xffff_ffff].map(u32::to_le_bytes).concat();
    Rc4::new(&key).apply(&mut proof);
    proof.extend(prudp::hmac_md5(&key, &proof));
    let mut w = DdlWriter::new();
    w.write_buffer(&inner);
    w.write_buffer(&proof);

    let mut secure = Game::new(false);
    secure.connect(PLAYER, [1; 4], wrap(&w.into_bytes()));
    invites::tests::leave(1234);
    assert!(secure.classic.message().is_none(), "not signed in yet");
    let request = rmc::encode_rmc_request(0x24, 1, 4, &[]);
    secure.ask(PLAYER, 2, &request, [1; 4]);
    let (_, packets) = secure.classic.message().expect("the message");
    let packet = PrudpPacket::parse(&packets[0]).expect("a packet");
    assert_eq!((packet.pkt_type, packet.signature), (TYPE_DATA, vec![1; 4]));
    let said = rmc::parse_rmc_request(&unwrap(&packet.payload).unwrap()).expect("a request");
    assert_eq!(
        (said.protocol_id, said.method_id),
        (invites::PROTO_MESSAGE_DELIVERY, invites::DELIVER_MESSAGE)
    );
    assert!(secure.classic.message().is_none(), "once");
}

/// A number that went through a float, as a game's menus send a friend's back.
#[test]
fn a_players_number_survives_a_float() {
    for first in [[0x0c, 0x39, 0x8a, 0xa9], [0xff; 4], [0; 4]] {
        let mut id = [7; 16];
        id[..4].copy_from_slice(&first);
        let pid = pid_from_peer(PeerId(id));
        assert_eq!(pid as f32 as u32, pid);
        assert!(pid >= 1000, "not one of the servers' own");
    }
}
