use super::handlers::parse_i64_field;
use super::lan_sync::*;
use super::*;

#[test]
fn match_party_and_chat_packet_roundtrip_and_bounds() {
    let pkt = encode_match_packet("m1.peerparty", -42, true, b"hello");
    let (mid, op, rel, data) = decode_match_packet(&pkt).expect("decode match");
    assert_eq!(
        (mid, op, rel, data),
        ("m1.peerparty", -42, true, b"hello".as_slice())
    );

    let ppkt = encode_party_packet("p1.peerparty", 7, b"ping");
    let (pid, pop, pdata) = decode_party_packet(&ppkt).expect("decode party");
    assert_eq!((pid, pop, pdata), ("p1.peerparty", 7, b"ping".as_slice()));

    let cpkt = encode_chat_packet("1.global", "msg-1", r#"{"t":"hi"}"#);
    let (cid, mid2, content) = decode_chat_packet(&cpkt).expect("decode chat");
    assert_eq!((cid, mid2, content), ("1.global", "msg-1", r#"{"t":"hi"}"#));

    // Oversized payload is rejected.
    let huge = encode_match_packet("m1", 1, true, &vec![0u8; MAX_RELAY_PAYLOAD + 1]);
    assert!(decode_match_packet(&huge).is_none());
    assert!(decode_match_packet(b"truncated").is_none());
}

#[test]
fn ping_and_rpc_envelopes_reply_with_cid() {
    let pong = handle_envelope(999, "sid-1", r#"{"cid":"7","ping":{}}"#).expect("pong");
    let j = Json::parse(&pong).unwrap();
    assert_eq!(j.get_str("cid"), Some("7"));
    assert!(!j.get("pong").is_null());

    let rpc =
        handle_envelope(999, "sid-1", r#"{"cid":"8","rpc":{"id":"my_fn"}}"#).expect("rpc err");
    let j2 = Json::parse(&rpc).unwrap();
    assert_eq!(j2.get_str("cid"), Some("8"));
    assert_eq!(j2.get("error").get("code").as_i64(), Some(6));
}

#[test]
fn protojson_int64_accepts_string_and_number() {
    let s = Json::parse(r#"{"op_code":"12345"}"#).unwrap();
    let n = Json::parse(r#"{"op_code":67890}"#).unwrap();
    assert_eq!(parse_i64_field(&s, "op_code"), 12345);
    assert_eq!(parse_i64_field(&n, "op_code"), 67890);
}

struct Duplex {
    rx: std::io::Cursor<Vec<u8>>,
    tx: Vec<u8>,
}

impl std::io::Read for Duplex {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.rx.read(buf)
    }
}

impl std::io::Write for Duplex {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tx.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn ws_req() -> Request {
    Request {
        method: "GET".into(),
        path: "/ws".into(),
        headers: vec![(
            "Sec-WebSocket-Key".into(),
            "dGhlIHNhbXBsZSBub25jZQ==".into(),
        )],
        body: Vec::new(),
    }
}

#[test]
fn ws_rejects_orphan_continuation_with_1002() {
    let mut sock = Duplex {
        rx: std::io::Cursor::new(Vec::new()),
        tx: Vec::new(),
    };
    let orphan = crate::util::ws::frame(0, b"stray");
    serve_stream(&mut sock, &ws_req(), orphan);
    let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, payload, _) = crate::util::ws::parse_frame(&sock.tx[head_end..]).expect("close");
    assert!(fin);
    assert_eq!(op, crate::util::ws::OP_CLOSE);
    assert_eq!(payload, 1002u16.to_be_bytes());
}

#[test]
fn ws_reassembles_fragmented_ping_envelope() {
    let mut pending = vec![0x01, 12]; // FIN=0, OP_TEXT, len=12
    pending.extend_from_slice(br#"{"cid":"9",""#);
    pending.extend_from_slice(&[0x80, 9]); // FIN=1, OP_CONT, len=9
    pending.extend_from_slice(br#"ping":{}}"#);

    let mut sock = Duplex {
        rx: std::io::Cursor::new(Vec::new()),
        tx: Vec::new(),
    };
    serve_stream(&mut sock, &ws_req(), pending);
    let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, payload, _) = crate::util::ws::parse_frame(&sock.tx[head_end..]).expect("pong");
    assert!(fin);
    assert_eq!(op, crate::util::ws::OP_TEXT);
    let j = Json::parse(std::str::from_utf8(&payload).unwrap()).unwrap();
    assert_eq!(j.get_str("cid"), Some("9"));
    assert!(!j.get("pong").is_null());
}

#[test]
fn matchmaker_matched_sets_only_token_oneof_arm() {
    let matched = build_matchmaker_matched(
        "ticket-1",
        "mm-abc.peerparty",
        Vec::new(),
        Json::obj(vec![]),
    );
    assert_eq!(matched.get_str("ticket"), Some("ticket-1"));
    assert_eq!(matched.get_str("token"), Some("mm-abc.peerparty"));
    assert!(matched.get("match_id").is_null());
}
