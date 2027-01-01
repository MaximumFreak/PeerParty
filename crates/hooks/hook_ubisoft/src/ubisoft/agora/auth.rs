//! Agora's sign-in. A message is its length (u16, two more than the body), a zero, its type
//! and a bit buffer. The game asks three things, each by the type before its answer's:
//!
//! 3. a certificate, whose RSA key its last request is encrypted with. Ubisoft signed the
//!    real one; the hook has the game take ours, and only it (`is_our_certificate`);
//! 5. a challenge, which it signs its account with;
//! 7. a ticket: who it is and a key it made up, in DER, under the certificate's key.
//!
//! The certificate's RSA exponent is 1, so what is "encrypted" with it is only padded: no
//! private key to keep, for what never leaves this PC.
//!
//! The answer to the last is Demonware's ticket, encrypted with the game's key, and another
//! the game gives back to the lobby (lobby.rs).

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;

use peerparty_core::sha1::sha1;

use super::bits::{Reader, Writer};
use super::{TITLE, crypto};

const OK: u32 = 700;
const TICKET_MAGIC: u32 = 0xEFBD_ADDE;
const TICKET_LEN: usize = 128;
/// What the ticket for the lobby starts with.
const LOBBY_MARK: &[u8; 8] = b"PPAGORA\x01";
/// The RSA key's size in bytes: what the game encrypts at once has to fit.
const KEY_LEN: usize = 512;
const OAEP_LABEL: &[u8] = b"AGORA";

// DER's types.
const INTEGER: u8 = 0x02;
const OCTETS: u8 = 0x04;
const TEXT: u8 = 0x16;
const SEQUENCE: u8 = 0x30;

pub(super) fn serve(conn: TcpStream) {
    let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(120)));
    let mut reader = BufReader::new(&conn);
    while let Some((kind, body)) = read(&mut reader) {
        let Some((kind, body)) = answer(kind, &body) else {
            crate::log!("ubisoft agora auth: a message it cannot answer (type {kind})");
            return;
        };
        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&((body.len() + 2) as u16).to_le_bytes());
        out.extend_from_slice(&[0, kind]);
        out.extend_from_slice(&body);
        if (&conn).write_all(&out).is_err() {
            return;
        }
        if super::traced() {
            crate::log!("ubisoft agora auth: answered with type {kind}");
        }
    }
}

fn read(conn: &mut impl Read) -> Option<(u8, Vec<u8>)> {
    let mut len = [0; 2];
    conn.read_exact(&mut len).ok()?;
    let len = usize::from(u16::from_le_bytes(len));
    let mut body = vec![0; len];
    conn.read_exact(&mut body).ok()?;
    let &kind = body.get(1)?;
    Some((kind, body.split_off(2)))
}

/// The answer to a message, as its type and body.
pub(super) fn answer(kind: u8, body: &[u8]) -> Option<(u8, Vec<u8>)> {
    let mut w = Writer::new();
    w.u32(OK);
    match kind {
        3 => {
            let cert = &certificate().signed;
            w.blob(cert);
        }
        5 => {
            let challenge = super::hex(&super::random::<8>());
            w.u32(challenge.len() as u32);
            w.raw(challenge.as_bytes());
            w.u8(0);
        }
        7 => {
            let mut r = Reader::new(body)?;
            let len = r.u32()? as usize;
            let key = game_key(&r.raw(len)?)?;
            let session_key = super::random::<24>();
            let seed = u32::from_le_bytes(super::random());
            w.u32(seed);
            w.raw(&crypto::encrypt(&key, seed, &ticket(&session_key)));
            w.raw(&lobby_ticket(&session_key));
        }
        _ => return None,
    }
    Some((kind + 1, w.finish()))
}

/// Demonware's ticket: what the game knows itself by, and its key with the lobby.
fn ticket(session_key: &[u8; 24]) -> Vec<u8> {
    let mut t = Vec::with_capacity(TICKET_LEN);
    t.extend_from_slice(&TICKET_MAGIC.to_le_bytes());
    t.push(0); // its type
    t.extend(TITLE.to_le_bytes());
    t.extend(0u32.to_le_bytes()); // given at
    t.extend(u32::MAX.to_le_bytes()); // good until
    t.extend(super::my_id().to_le_bytes()); // the licence
    t.extend(super::my_id().to_le_bytes());
    let name = super::super::quazal::local_player_name();
    let cut = name.floor_char_boundary(63);
    if let Some(prefix) = name.as_bytes().get(..cut) {
        t.extend(prefix);
    }
    t.resize(t.len() + 64 - cut, 0);
    t.extend(session_key);
    t.resize(TICKET_LEN, 0);
    t
}

fn lobby_ticket(session_key: &[u8; 24]) -> Vec<u8> {
    let mut t = Vec::with_capacity(TICKET_LEN);
    t.extend_from_slice(LOBBY_MARK);
    t.extend_from_slice(session_key);
    t.resize(TICKET_LEN, 0);
    t
}

/// The key in a ticket for the lobby; `None` if it is not one of ours.
pub(super) fn session_key(ticket: &[u8]) -> Option<[u8; 24]> {
    ticket.strip_prefix(LOBBY_MARK)?.get(..24)?.try_into().ok()
}

struct Certificate {
    /// What its signature is over, which the game checks.
    body: Vec<u8>,
    signed: Vec<u8>,
}

/// Whether what the game checks a signature over is PeerParty's certificate: the hook then
/// answers that it is good.
pub fn is_our_certificate(signed: &[u8]) -> bool {
    signed == certificate().body
}

fn certificate() -> &'static Certificate {
    static CERT: OnceLock<Certificate> = OnceLock::new();
    CERT.get_or_init(|| {
        // Any odd number of the right size will do for a modulus.
        let mut modulus = vec![0];
        modulus.resize(KEY_LEN + 1, 0xFF);
        let key = der(
            SEQUENCE,
            &[der(INTEGER, &modulus), der(INTEGER, &[1])].concat(),
        );
        let body = der(
            SEQUENCE,
            &[
                der(TEXT, OAEP_LABEL), // the issuer
                der(INTEGER, &[1]),    // its kind, and the version of it
                der(INTEGER, &[0]),
                der(INTEGER, &[0]), // good from and until
                der(INTEGER, &0x7FFF_FFFFu32.to_be_bytes()),
                der(TEXT, b"PeerParty"),
                der(TEXT, b"PeerParty"),
                der(OCTETS, &key),
            ]
            .concat(),
        );
        let signature = der(OCTETS, b"PeerParty");
        Certificate {
            signed: der(SEQUENCE, &[der(OCTETS, &body), signature].concat()),
            body,
        }
    })
}

fn der(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + body.len());
    out.push(kind);
    match body.len() {
        n @ 0..=0x7F => out.push(n as u8),
        n @ 0x80..=0xFF => out.extend([0x81, n as u8]),
        n => {
            out.push(0x82);
            out.extend((n as u16).to_be_bytes());
        }
    }
    out.extend_from_slice(body);
    out
}

/// The next item of a DER sequence.
fn next_der<'a>(data: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
    let (&kind, rest) = data.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let more = match first {
        0..=0x7F => 0,
        0x81 | 0x82 => usize::from(first - 0x80),
        _ => return None,
    };
    let (long, rest) = rest.split_at_checked(more)?;
    let len = if more == 0 {
        usize::from(first)
    } else {
        long.iter().fold(0, |n, &b| (n << 8) | usize::from(b))
    };
    let (body, rest) = rest.split_at_checked(len)?;
    *data = rest;
    Some((kind, body))
}

/// The key the game made up, in its request for a ticket.
fn game_key(sealed: &[u8]) -> Option<[u8; 24]> {
    let plain = unpad(sealed)?;
    let (kind, mut items) = next_der(&mut plain.as_slice())?;
    if kind != SEQUENCE {
        return None;
    }
    while let Some((kind, body)) = next_der(&mut items) {
        if kind == OCTETS {
            return body.try_into().ok();
        }
    }
    None
}

/// Undoes RSA's OAEP padding (PKCS #1), with SHA-1.
fn unpad(sealed: &[u8]) -> Option<Vec<u8>> {
    const HASH: usize = 20;
    if sealed.len() != KEY_LEN {
        return None;
    }
    let (&0, tail) = sealed.split_first()? else {
        return None;
    };
    let (seed, data) = tail.split_at_checked(HASH)?;
    let seed: Vec<u8> = seed
        .iter()
        .zip(mask(data, HASH))
        .map(|(a, b)| a ^ b)
        .collect();
    let data: Vec<u8> = data
        .iter()
        .zip(mask(&seed, data.len()))
        .map(|(a, b)| a ^ b)
        .collect();
    let (label, rest) = data.split_at_checked(HASH)?;
    if label != sha1(OAEP_LABEL) {
        return None;
    }
    let start = rest.iter().position(|&b| b != 0)?;
    (rest.get(start) == Some(&1)).then(|| rest.get(start + 1..).unwrap_or(&[]).to_vec())
}

fn mask(seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len.saturating_add(20));
    let mut msg = Vec::with_capacity(seed.len() + 4);
    msg.extend_from_slice(seed);
    msg.extend_from_slice(&0u32.to_be_bytes());
    for i in 0u32.. {
        if out.len() >= len {
            break;
        }
        if let Some(tail) = msg.get_mut(seed.len()..) {
            tail.copy_from_slice(&i.to_be_bytes());
        }
        out.extend(sha1(&msg));
    }
    out.truncate(len);
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::ubisoft::agora) struct OneByteReader {
        pub(in crate::ubisoft::agora) data: Vec<u8>,
        pub(in crate::ubisoft::agora) pos: usize,
    }

    impl Read for OneByteReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some(&b) = self.data.get(self.pos) else {
                return Ok(0);
            };
            let Some(slot) = buf.first_mut() else {
                return Ok(0);
            };
            *slot = b;
            self.pos += 1;
            Ok(1)
        }
    }

    fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 2) as u16).to_le_bytes().to_vec();
        out.extend([0, kind]);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn read_back_to_back_messages_through_bufreader() {
        let mut wire = frame(3, &[1, 2, 3]);
        wire.extend(frame(5, &[]));
        wire.extend(frame(7, &[9, 8, 7, 6]));

        let mut reader = BufReader::new(wire.as_slice());
        assert_eq!(read(&mut reader), Some((3, vec![1, 2, 3])));
        assert_eq!(read(&mut reader), Some((5, Vec::new())));
        assert_eq!(read(&mut reader), Some((7, vec![9, 8, 7, 6])));
        assert_eq!(read(&mut reader), None);
    }

    #[test]
    fn read_one_byte_chunked_stream() {
        let mut data = frame(3, &[10, 20, 30, 40, 50]);
        data.extend(frame(5, &[60, 70]));
        let mut reader = BufReader::new(OneByteReader { data, pos: 0 });
        assert_eq!(read(&mut reader), Some((3, vec![10, 20, 30, 40, 50])));
        assert_eq!(read(&mut reader), Some((5, vec![60, 70])));
        assert_eq!(read(&mut reader), None);
    }

    #[test]
    fn read_rejects_zero_and_short_length_and_oversized_truncated() {
        let zero = 0u16.to_le_bytes();
        let mut reader = BufReader::new(zero.as_slice());
        assert_eq!(read(&mut reader), None);

        let mut one = 1u16.to_le_bytes().to_vec();
        one.push(0);
        let mut reader = BufReader::new(one.as_slice());
        assert_eq!(read(&mut reader), None);

        let oversized = u16::MAX.to_le_bytes();
        let mut reader = BufReader::new(oversized.as_slice());
        assert_eq!(read(&mut reader), None);
    }

    #[test]
    fn read_handles_clean_and_truncated_eof() {
        let mut empty = BufReader::new([].as_slice());
        assert_eq!(read(&mut empty), None);

        let mut short_len = BufReader::new([1].as_slice());
        assert_eq!(read(&mut short_len), None);

        let mut short_body = frame(3, &[1, 2, 3]);
        short_body.pop();
        let mut reader = BufReader::new(short_body.as_slice());
        assert_eq!(read(&mut reader), None);
    }
}
