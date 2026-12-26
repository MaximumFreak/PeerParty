//! Demonware's lobby service, version 1.8 (2009). After an 8-byte header, a message is its
//! length (u32), whether it is encrypted, and:
//!
//! - in the clear, a byte (the message's type; 7 is the login) and a bit buffer;
//! - encrypted, the IV's number, then under the session key a hash, a byte (the service
//!   asked) and a bit buffer (the task, then what it is given).
//!
//! The game matches the answers with its requests by their order alone, so each request gets
//! one. It takes them in the clear.

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;

use super::bits::{Reader, Value, Writer};
use super::{MAX_MESSAGE, auth, crypto, sessions};

const LOGIN: u8 = 7;
const TASK_REPLY: u8 = 1;
const CONNECTION_ID: u8 = 4;

const LEADERBOARDS: u8 = 4;
const MATCHMAKING: u8 = 5;

/// The error for what PeerParty has not: any but 0 will do.
const NOT_HERE: u32 = 1;

pub(super) fn serve(conn: TcpStream) {
    let mut reader = BufReader::new(&conn);
    let mut header = [0; 8];
    if reader.read_exact(&mut header).is_err() {
        return;
    }
    let mut lobby = Lobby::default();
    while let Some(message) = read(&mut reader) {
        if message.is_empty() {
            // "Still here", after 40 seconds of nothing. It leaves after 80 without an answer.
            if (&conn).write_all(&[0; 4]).is_err() {
                break;
            }
            continue;
        }
        let Some((kind, body)) = lobby.answer(&message) else {
            crate::log!("ubisoft agora lobby: a message it cannot read");
            break;
        };
        let mut out = ((body.len() + 2) as u32).to_le_bytes().to_vec();
        out.extend([0, kind]);
        out.extend(body);
        if (&conn).write_all(&out).is_err() {
            break;
        }
    }
    sessions::forget_mine();
}

fn read(conn: &mut impl Read) -> Option<Vec<u8>> {
    let mut len = [0; 4];
    conn.read_exact(&mut len).ok()?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return None;
    }
    let mut body = vec![0; len];
    conn.read_exact(&mut body).ok()?;
    Some(body)
}

#[derive(Default)]
pub(super) struct Lobby {
    key: Option<[u8; 24]>,
    /// The number of the last answer.
    transaction: u64,
}

impl Lobby {
    /// The answer to a message (without its length), as its type and body.
    pub(super) fn answer(&mut self, message: &[u8]) -> Option<(u8, Vec<u8>)> {
        let (&encrypted, rest) = message.split_first()?;
        let plain;
        let rest = if encrypted == 0 {
            rest
        } else {
            let (seed, sealed) = rest.split_first_chunk::<4>()?;
            plain = crypto::decrypt(self.key.as_ref()?, u32::from_le_bytes(*seed), sealed);
            plain.get(4..)?
        };
        let (&first, body) = rest.split_first()?;
        let mut r = Reader::new(body)?;
        if encrypted == 0 && first == LOGIN {
            let (_title, _seed) = (r.u32()?, r.u32()?);
            self.key = Some(auth::session_key(&r.raw(128)?)?);
            crate::log!("ubisoft agora lobby: the player is signed in");
            let mut w = Writer::new();
            w.u64(super::my_id());
            return Some((CONNECTION_ID, w.finish()));
        }
        self.key?;
        let task = r.value()?.number()? as u8;
        let args = r.values();
        let (error, results) = answer_task(first, task, &args);
        if super::traced() {
            let asked: Vec<String> = args.iter().map(shown).collect();
            crate::log!(
                "ubisoft agora lobby: service {first} task {task} ({}): error {error}, {} results",
                asked.join(" "),
                results.as_ref().map_or(0, Vec::len)
            );
        }
        self.transaction += 1;
        let mut w = Writer::new();
        w.u64(self.transaction);
        w.u32(error);
        w.u8(task);
        if let Some(results) = results.filter(|_| error == 0) {
            w.u32(results.len() as u32);
            for r in results.iter().flatten() {
                r.write(&mut w);
            }
        }
        Some((TASK_REPLY, w.finish()))
    }
}

/// A value for the trace, but for a host's addresses.
fn shown(v: &Value) -> String {
    match v.blob() {
        Some(b) if b.len() == sessions::ADDRESS_LEN => "(addresses)".to_string(),
        _ => v.encode(),
    }
}

/// A task's error and results, each as its values; no list at all for one that has none.
fn answer_task(service: u8, task: u8, args: &[Value]) -> (u32, Option<Vec<Vec<Value>>>) {
    // The first argument, a zero, is not the task's.
    let args = args.get(1..).unwrap_or_default();
    match (service, task) {
        (MATCHMAKING, 1) => match sessions::create(args) {
            Some(id_and_key) => (0, Some(vec![id_and_key])),
            None => (NOT_HERE, None),
        },
        (MATCHMAKING, 2) => (if sessions::update(args) { 0 } else { NOT_HERE }, None),
        (MATCHMAKING, 3) => {
            sessions::delete(args);
            (0, None)
        }
        (MATCHMAKING, 4) => (0, Some(sessions::by_id(args))),
        (MATCHMAKING, 5) => (0, Some(sessions::find(args))),
        // Writing scores: taken, and kept nowhere. Reading them: there are none.
        (LEADERBOARDS, 1) => (0, None),
        (LEADERBOARDS, 3..=6) => (0, Some(Vec::new())),
        _ => {
            crate::log!(
                "ubisoft agora lobby: service {service} task {task} is not here ({} arguments, the first {})",
                args.len(),
                args.first().map(shown).unwrap_or_default()
            );
            (NOT_HERE, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OneByteReader {
        data: Vec<u8>,
        pos: usize,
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

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn read_back_to_back_messages_through_bufreader() {
        let mut wire = [0xAA; 8].to_vec();
        wire.extend(frame(&[1, 2, 3]));
        wire.extend(frame(&[]));
        wire.extend(frame(&[9, 8, 7, 6]));

        let mut reader = BufReader::new(wire.as_slice());
        let mut header = [0; 8];
        assert!(reader.read_exact(&mut header).is_ok());
        assert_eq!(header, [0xAA; 8]);
        assert_eq!(read(&mut reader), Some(vec![1, 2, 3]));
        assert_eq!(read(&mut reader), Some(Vec::new()));
        assert_eq!(read(&mut reader), Some(vec![9, 8, 7, 6]));
        assert_eq!(read(&mut reader), None);
    }

    #[test]
    fn read_one_byte_chunked_stream() {
        let mut data = frame(&[10, 20, 30, 40, 50]);
        data.extend(frame(&[60, 70]));
        let mut reader = BufReader::new(OneByteReader { data, pos: 0 });
        assert_eq!(read(&mut reader), Some(vec![10, 20, 30, 40, 50]));
        assert_eq!(read(&mut reader), Some(vec![60, 70]));
        assert_eq!(read(&mut reader), None);
    }

    #[test]
    fn read_rejects_oversized_message() {
        let oversized = ((MAX_MESSAGE + 1) as u32).to_le_bytes();
        let mut reader = BufReader::new(oversized.as_slice());
        assert_eq!(read(&mut reader), None);
    }

    #[test]
    fn read_handles_clean_and_truncated_eof() {
        let mut empty = BufReader::new([].as_slice());
        assert_eq!(read(&mut empty), None);

        let mut short_len = BufReader::new([1, 2].as_slice());
        assert_eq!(read(&mut short_len), None);

        let mut short_body = frame(&[1, 2, 3]);
        short_body.pop();
        let mut reader = BufReader::new(short_body.as_slice());
        assert_eq!(read(&mut reader), None);
    }
}
