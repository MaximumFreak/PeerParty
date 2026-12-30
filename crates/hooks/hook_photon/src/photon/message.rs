//! Message framing: `[0xF3][kind | 0x80 if encrypted][payload]`, the Init handshake
//! (classic 41-byte form and the HTTP-style form clients send when they carry a
//! token), and the per-protocol encoding of each kind.
//!
//! Port of the `Serialize`/`Deserialize` halves of Luxon's `ser_gp_binary_v16.cpp`,
//! `ser_gp_binary_v18.cpp` and `ser_interface.cpp` (BSD-3-Clause, see LICENSE-Luxon).
//! Two client behaviours Luxon doesn't cover are handled here: clients also accept
//! magic 0xFD, and the "AuthOnce" connection modes
//! open with `POST /?init&app=..&protocol=GpBinaryV18 HTTP/1.1` whose body is the
//! serialized token.

use super::value::*;
use super::{gp16, gp18};
use crate::util::crypto::Aes;

pub const MAGIC: u8 = 0xF3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Proto {
    V16,
    V18,
}

impl Proto {
    pub fn from_version(major: u8, minor: u8) -> Option<Proto> {
        match (major, minor) {
            (1, 6) => Some(Proto::V16),
            (1, 8) => Some(Proto::V18),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Proto::V16 => "GpBinaryV16",
            Proto::V18 => "GpBinaryV18",
        }
    }

    #[cfg_attr(
        all(not(test), not(feature = "test-util")),
        expect(dead_code, reason = "test helper")
    )]
    pub fn write_value(self, w: &mut Vec<u8>, v: &Value) -> R<()> {
        match self {
            Proto::V16 => gp16::write_value(w, v),
            Proto::V18 => gp18::write_value(w, v),
        }
    }

    pub fn read_value(self, r: &mut Rd) -> R<Value> {
        match self {
            Proto::V16 => gp16::read_value(r),
            Proto::V18 => gp18::read_value(r),
        }
    }

    fn write_params(self, w: &mut Vec<u8>, p: &Params) -> R<()> {
        match self {
            Proto::V16 => gp16::write_params(w, p),
            Proto::V18 => gp18::write_params(w, p),
        }
    }

    fn read_params(self, r: &mut Rd) -> R<Params> {
        match self {
            Proto::V16 => gp16::read_params(r),
            Proto::V18 => gp18::read_params(r),
        }
    }

    fn write_response(self, w: &mut Vec<u8>, resp: &Response) -> R<()> {
        match self {
            Proto::V16 => gp16::write_response_body(w, resp),
            Proto::V18 => gp18::write_response_body(w, resp),
        }
    }

    fn read_response(self, r: &mut Rd) -> R<Response> {
        match self {
            Proto::V16 => gp16::read_response_body(r),
            Proto::V18 => gp18::read_response_body(r),
        }
    }

    /// Encodes one message; `key` encrypts its payload (never Init, InitResponse or
    /// Disconnect, as in Luxon).
    pub fn encode(self, msg: &Msg, key: Option<&Aes>) -> R<Vec<u8>> {
        let mut p = Vec::new();
        let k = match msg {
            Msg::Init(i) => {
                write_init(&mut p, i);
                kind::INIT
            }
            Msg::InitResponse => {
                if self == Proto::V18 {
                    p.push(0);
                }
                kind::INIT_RESPONSE
            }
            Msg::Request(q) => {
                p.push(q.code);
                self.write_params(&mut p, &q.params)?;
                kind::OPERATION
            }
            Msg::Response(r) => {
                self.write_response(&mut p, r)?;
                kind::OPERATION_RESPONSE
            }
            Msg::Event(e) => {
                p.push(e.code);
                self.write_params(&mut p, &e.params)?;
                kind::EVENT
            }
            Msg::InternalRequest(q) => {
                p.push(q.code);
                self.write_params(&mut p, &q.params)?;
                kind::INTERNAL_REQUEST
            }
            Msg::InternalResponse(r) => {
                self.write_response(&mut p, r)?;
                kind::INTERNAL_RESPONSE
            }
            Msg::Disconnect(d) => {
                match self {
                    Proto::V16 => gp16::write_disconnect_body(&mut p, d)?,
                    Proto::V18 => gp18::write_disconnect_body(&mut p, d)?,
                }
                kind::DISCONNECT
            }
            Msg::Other(k, bytes) => {
                p.extend_from_slice(bytes);
                *k & 0x7F
            }
        };
        let encrypt =
            key.filter(|_| !matches!(k, kind::INIT | kind::INIT_RESPONSE | kind::DISCONNECT));
        let out = match encrypt {
            Some(aes) => {
                let payload = aes.encrypt_cbc(&p);
                let mut out = Vec::with_capacity(2 + payload.len());
                out.push(MAGIC);
                out.push(k | 0x80);
                out.extend_from_slice(&payload);
                out
            }
            None => {
                let mut out = Vec::with_capacity(2 + p.len());
                out.push(MAGIC);
                out.push(k);
                out.extend_from_slice(&p);
                out
            }
        };
        Ok(out)
    }

    /// Decodes one message. Returns the message and whether it arrived encrypted.
    pub fn decode(self, data: &[u8], key: Option<&Aes>) -> R<(Msg, bool)> {
        let (Some(&magic), Some(&kind_byte), Some(rest)) =
            (data.first(), data.get(1), data.get(2..))
        else {
            return Err("message too short");
        };
        if magic != MAGIC && magic != 0xFD {
            return Err("bad message magic");
        }
        let encrypted = kind_byte & 0x80 != 0;
        let k = kind_byte & 0x7F;
        let plain;
        let body: &[u8] = if encrypted && k != kind::INIT && k != kind::INIT_RESPONSE {
            let aes = key.ok_or("encrypted message before the key exchange")?;
            plain = aes.decrypt_cbc(rest).ok_or("message didn't decrypt")?;
            &plain
        } else if encrypted {
            return Err("init marked encrypted");
        } else {
            rest
        };
        let mut r = Rd::new(body);
        let msg = match k {
            kind::INIT => return Ok((Msg::Init(parse_init(body)?), false)),
            kind::INIT_RESPONSE => Msg::InitResponse,
            kind::OPERATION => {
                let code = r.u8()?;
                Msg::Request(Request {
                    code,
                    params: self.read_params(&mut r)?,
                })
            }
            kind::OPERATION_RESPONSE => Msg::Response(self.read_response(&mut r)?),
            kind::EVENT => {
                let code = r.u8()?;
                Msg::Event(EventMsg {
                    code,
                    params: self.read_params(&mut r)?,
                })
            }
            kind::INTERNAL_REQUEST => {
                let code = r.u8()?;
                Msg::InternalRequest(Request {
                    code,
                    params: self.read_params(&mut r)?,
                })
            }
            kind::INTERNAL_RESPONSE => Msg::InternalResponse(self.read_response(&mut r)?),
            kind::DISCONNECT => Msg::Disconnect(match self {
                Proto::V16 => gp16::read_disconnect_body(&mut r)?,
                Proto::V18 => gp18::read_disconnect_body(&mut r)?,
            }),
            other => return Ok((Msg::Other(other, body.to_vec()), encrypted)),
        };
        if k != kind::INIT_RESPONSE && r.left() != 0 {
            return Err("trailing bytes after message");
        }
        Ok((msg, encrypted))
    }
}

fn write_init(p: &mut Vec<u8>, i: &Init) {
    p.push(i.proto_major);
    p.push(i.proto_minor);
    p.push(i.sdk << 1);
    p.push((if i.ipv6 { 0x80 } else { 0 }) | ((i.version[0] & 7) << 4) | (i.version[1] & 0x0F));
    p.push(i.version[2]);
    p.push(i.version[3]);
    p.push(0);
    let mut app = [0u8; 32];
    let n = i.app_id.len().min(32);
    if let (Some(dst), Some(src)) = (app.get_mut(..n), i.app_id.as_bytes().get(..n)) {
        dst.copy_from_slice(src);
    }
    p.extend_from_slice(&app);
}

/// The binary Init payload: at least 39 bytes (7-byte header + 32-byte AppId),
/// with optional trailing Photon 5/6 flags/extensions ignored.
fn parse_init(p: &[u8]) -> R<Init> {
    let head = p
        .first_chunk::<39>()
        .ok_or("init payload must be at least 39 bytes")?;
    let app_field = head
        .get(7..39)
        .ok_or("init payload must be at least 39 bytes")?;
    let end = app_field.iter().position(|b| *b == 0).unwrap_or(32);
    let (&p0, &p1, &p2, &p3, &p4, &p5) = (
        head.first()
            .ok_or("init payload must be at least 39 bytes")?,
        head.get(1)
            .ok_or("init payload must be at least 39 bytes")?,
        head.get(2)
            .ok_or("init payload must be at least 39 bytes")?,
        head.get(3)
            .ok_or("init payload must be at least 39 bytes")?,
        head.get(4)
            .ok_or("init payload must be at least 39 bytes")?,
        head.get(5)
            .ok_or("init payload must be at least 39 bytes")?,
    );
    Ok(Init {
        proto_major: p0,
        proto_minor: p1,
        sdk: p2 >> 1,
        version: [(p3 >> 4) & 7, p3 & 0x0F, p4, p5],
        ipv6: p3 & 0x80 != 0,
        app_id: String::from_utf8_lossy(app_field.get(..end).unwrap_or(app_field)).into_owned(),
    })
}

/// The Init a client opens a connection with, in either form.
#[derive(Clone, Debug, PartialEq)]
pub struct Hello {
    pub init: Init,
    /// The token an AuthOnce client sends in its HTTP-style init.
    pub token: Option<String>,
}

/// Recognises the first message on a connection.
pub fn parse_hello(data: &[u8]) -> R<Hello> {
    if data.starts_with(b"POST ") {
        return parse_http_init(data);
    }
    let (Some(&magic), Some(&kind_byte), Some(rest)) = (data.first(), data.get(1), data.get(2..))
    else {
        return Err("first message isn't an Init");
    };
    if (magic != MAGIC && magic != 0xFD) || kind_byte != kind::INIT {
        return Err("first message isn't an Init");
    }
    Ok(Hello {
        init: parse_init(rest)?,
        token: None,
    })
}

/// `POST /?init&app=<id>&clientversion=<a.b.c.d>&protocol=GpBinaryV18&sid=..[&IPv6]
/// HTTP/1.1` + headers + a body holding the token as a serialized string.
fn parse_http_init(data: &[u8]) -> R<Hello> {
    let split = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("HTTP init without a body")?;
    let head_bytes = data.get(..split).ok_or("HTTP init without a body")?;
    let head = std::str::from_utf8(head_bytes).map_err(|_| "HTTP init head isn't text")?;
    let body = data.get(split + 4..).ok_or("HTTP init without a body")?;
    let line = head.lines().next().unwrap_or("");
    let target = line.split(' ').nth(1).ok_or("HTTP init without a target")?;
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut init = Init {
        proto_major: 1,
        proto_minor: 8,
        ..Init::default()
    };
    let mut proto = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "app" => init.app_id = crate::util::http::url_decode(v),
            "clientversion" => {
                for (i, part) in v.split('.').take(4).enumerate() {
                    if let Some(slot) = init.version.get_mut(i) {
                        *slot = part.parse().unwrap_or(0);
                    }
                }
            }
            "protocol" => {
                proto = match v {
                    "GpBinaryV16" => Some(Proto::V16),
                    "GpBinaryV18" => Some(Proto::V18),
                    _ => return Err("HTTP init with an unknown protocol"),
                }
            }
            "IPv6" => init.ipv6 = true,
            _ => {}
        }
    }
    let proto = proto.unwrap_or(Proto::V18);
    (init.proto_major, init.proto_minor) = match proto {
        Proto::V16 => (1, 6),
        Proto::V18 => (1, 8),
    };
    let token = if body.is_empty() {
        None
    } else {
        match proto.read_value(&mut Rd::new(body))? {
            Value::Str(s) => Some(s),
            Value::Null => None,
            _ => return Err("HTTP init body isn't a token string"),
        }
    };
    Ok(Hello { init, token })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proto_from_version_and_name() {
        assert_eq!(Proto::from_version(1, 6), Some(Proto::V16));
        assert_eq!(Proto::from_version(1, 8), Some(Proto::V18));
        assert_eq!(Proto::from_version(1, 7), None);
        assert_eq!(Proto::from_version(2, 0), None);
        assert_eq!(Proto::V16.name(), "GpBinaryV16");
        assert_eq!(Proto::V18.name(), "GpBinaryV18");
    }

    #[test]
    fn binary_init_round_trip_and_bounds() {
        let init = Init {
            proto_major: 1,
            proto_minor: 8,
            sdk: 41,
            version: [5, 12, 3, 9],
            ipv6: true,
            app_id: "0123456789abcdef0123456789abcdef_extra".into(),
        };
        let wire = Proto::V18.encode(&Msg::Init(init), None).unwrap();
        assert_eq!(wire.len(), 41);
        assert_eq!(wire[0], MAGIC);
        assert_eq!(wire[1], kind::INIT);

        let hello = parse_hello(&wire).unwrap();
        assert_eq!(hello.token, None);
        assert_eq!(hello.init.proto_major, 1);
        assert_eq!(hello.init.proto_minor, 8);
        assert_eq!(hello.init.sdk, 41);
        assert_eq!(hello.init.version, [5, 12, 3, 9]);
        assert!(hello.init.ipv6);
        assert_eq!(hello.init.app_id, "0123456789abcdef0123456789abcdef");

        // Clients also accept 0xFD magic for Init.
        let mut alt = wire.clone();
        alt[0] = 0xFD;
        assert_eq!(parse_hello(&alt).unwrap().init, hello.init);

        // Extended binary Init payloads with trailing flags/extensions are accepted
        // without bleeding into the 32-byte AppId field.
        let mut extended = wire.clone();
        extended.extend_from_slice(&[0x01, 0x02, 0x03, 0x00]);
        assert_eq!(parse_hello(&extended).unwrap().init, hello.init);

        // Too-short payloads, bad magic, or non-Init kind are rejected.
        assert!(parse_hello(&wire[..40]).is_err());
        let mut bad_magic = wire.clone();
        bad_magic[0] = 0xF0;
        assert!(parse_hello(&bad_magic).is_err());
        let mut wrong_kind = wire;
        wrong_kind[1] = kind::OPERATION;
        assert!(parse_hello(&wrong_kind).is_err());
    }

    #[test]
    fn http_init_parses_v16_v18_ipv6_percent_encoding_and_tokens() {
        let mut body_v18 = Vec::new();
        Proto::V18
            .write_value(&mut body_v18, &Value::Str("tok-18".into()))
            .unwrap();
        let mut req = b"POST /?init&app=my%20app+1%2F2%ZZ%&clientversion=4.1.6.9&protocol=GpBinaryV18&IPv6 HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec();
        req.extend_from_slice(&body_v18);
        let h = parse_hello(&req).unwrap();
        assert_eq!(h.init.proto_major, 1);
        assert_eq!(h.init.proto_minor, 8);
        assert_eq!(h.init.version, [4, 1, 6, 9]);
        assert!(h.init.ipv6);
        assert_eq!(h.init.app_id, "my app 1/2%ZZ%");
        assert_eq!(h.token.as_deref(), Some("tok-18"));

        // V16 with token.
        let mut body_v16 = Vec::new();
        Proto::V16
            .write_value(&mut body_v16, &Value::Str("tok-16".into()))
            .unwrap();
        let mut req16 = b"POST /?init&app=app16&protocol=GpBinaryV16 HTTP/1.1\r\n\r\n".to_vec();
        req16.extend_from_slice(&body_v16);
        let h16 = parse_hello(&req16).unwrap();
        assert_eq!((h16.init.proto_major, h16.init.proto_minor), (1, 6));
        assert!(!h16.init.ipv6);
        assert_eq!(h16.token.as_deref(), Some("tok-16"));

        // Null body and empty body yield token = None.
        let mut body_null = Vec::new();
        Proto::V18
            .write_value(&mut body_null, &Value::Null)
            .unwrap();
        let mut req_null = b"POST /?init&app=a HTTP/1.1\r\n\r\n".to_vec();
        req_null.extend_from_slice(&body_null);
        assert_eq!(parse_hello(&req_null).unwrap().token, None);

        let req_empty = b"POST /?init&app=a HTTP/1.1\r\n\r\n";
        assert_eq!(parse_hello(req_empty).unwrap().token, None);
    }

    #[test]
    fn http_init_rejects_malformed_requests() {
        assert!(parse_hello(b"POST /?init HTTP/1.1").is_err());
        assert!(parse_hello(b"POST /\xFF HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_hello(b"POST /?protocol=GpBinaryV99 HTTP/1.1\r\n\r\n").is_err());

        let mut bad_body = Vec::new();
        Proto::V18
            .write_value(&mut bad_body, &Value::Int(42))
            .unwrap();
        let mut req = b"POST /?init&protocol=GpBinaryV18 HTTP/1.1\r\n\r\n".to_vec();
        req.extend_from_slice(&bad_body);
        assert!(parse_hello(&req).is_err());
    }

    #[test]
    fn encode_decode_all_message_kinds_v16_and_v18() {
        let req = Request {
            code: 230,
            params: vec![(224, Value::Str("app".into())), (220, Value::Int(7))],
        };
        let resp = Response {
            code: 230,
            ret: 0,
            debug: Some("ok".into()),
            params: vec![(221, Value::Str("token".into()))],
        };
        let ev = EventMsg {
            code: 255,
            params: vec![(254, Value::Int(1))],
        };
        let disc = Response {
            code: 0,
            ret: 1041,
            debug: Some("bye".into()),
            params: vec![(1, Value::Byte(2))],
        };
        let cases = vec![
            Msg::InitResponse,
            Msg::Request(req.clone()),
            Msg::Response(resp.clone()),
            Msg::Event(ev),
            Msg::InternalRequest(req),
            Msg::InternalResponse(resp),
            Msg::Disconnect(disc),
            Msg::Other(9, vec![1, 2, 3, 4]),
        ];
        for proto in [Proto::V16, Proto::V18] {
            for msg in &cases {
                let wire = proto.encode(msg, None).unwrap();
                let (decoded, enc) = proto.decode(&wire, None).unwrap();
                assert!(!enc);
                assert_eq!(&decoded, msg, "proto={proto:?}");
            }
        }
    }

    #[test]
    fn encrypted_messages_round_trip_and_reject_bad_states() {
        let key = Aes::new(&[0x42; 32]);
        let wrong_key = Aes::new(&[0x99; 32]);
        let req = Msg::Request(Request {
            code: 253,
            params: vec![(245, Value::Str("secret".into()))],
        });

        for proto in [Proto::V16, Proto::V18] {
            let wire = proto.encode(&req, Some(&key)).unwrap();
            assert_ne!(wire[1] & 0x80, 0);
            let (decoded, enc) = proto.decode(&wire, Some(&key)).unwrap();
            assert!(enc);
            assert_eq!(decoded, req);

            // Missing key or wrong key fails cleanly.
            assert!(proto.decode(&wire, None).is_err());
            assert!(proto.decode(&wire, Some(&wrong_key)).is_err());

            // Init, InitResponse, and Disconnect are never encrypted even with a key.
            let init_resp = proto.encode(&Msg::InitResponse, Some(&key)).unwrap();
            assert_eq!(init_resp[1] & 0x80, 0);
            let disc = proto
                .encode(
                    &Msg::Disconnect(Response {
                        code: 0,
                        ret: 1,
                        debug: None,
                        params: vec![],
                    }),
                    Some(&key),
                )
                .unwrap();
            assert_eq!(disc[1] & 0x80, 0);

            // Encrypted InitResponse header is rejected.
            let bad_enc_init = [MAGIC, kind::INIT_RESPONSE | 0x80, 0];
            assert!(proto.decode(&bad_enc_init, Some(&key)).is_err());
        }
    }

    #[test]
    fn decode_rejects_truncated_bad_magic_and_trailing_bytes() {
        assert!(Proto::V18.decode(&[], None).is_err());
        assert!(Proto::V18.decode(&[MAGIC], None).is_err());
        assert!(
            Proto::V18
                .decode(&[0x00, kind::INIT_RESPONSE], None)
                .is_err()
        );

        let mut wire = Proto::V18
            .encode(
                &Msg::Event(EventMsg {
                    code: 1,
                    params: vec![],
                }),
                None,
            )
            .unwrap();
        wire.push(0xFF);
        assert!(Proto::V18.decode(&wire, None).is_err());
    }
}
