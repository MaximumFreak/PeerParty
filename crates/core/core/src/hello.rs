//! The first frame on a mesh connection is a Hello. Where a mesh connection runs over
//! something other than its own TCP connection (an internet tunnel, `inet::bridge`; a
//! connection through another player, `lan::relay`), the carrier rewrites that Hello on
//! the way through: the UDP port it names (a relay socket's, or none), and the name.
//! Everything after the Hello passes as it is. The proof that follows the Hello signs
//! neither the name nor the port.

use crate::id::PeerId;
use crate::wire::Msg;

/// The biggest first frame taken for a Hello.
const HELLO_MAX: usize = 64 * 1024;

/// Errors returned while inspecting or rewriting a connection's initial Hello frame.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum HelloError {
    #[error("the peer's first message is too big for a hello")]
    TooBig,
    #[error("the first message isn't a hello")]
    NotHello,
    #[error("{0}")]
    Rejected(String),
}

/// What a rewrite may change in a Hello: the sender's id (to check), and its name and
/// UDP port (to change). An `Err` ends the connection.
pub(crate) type HelloEdit<'a> =
    dyn FnMut(PeerId, &mut String, &mut u16) -> Result<(), HelloError> + 'a;

/// Rewrites the first frame a mesh sends (its Hello), however it arrives in pieces.
#[derive(Default)]
pub(crate) struct HelloRewriter {
    done: bool,
    buf: Vec<u8>,
}

impl HelloRewriter {
    /// Feeds bytes of the stream; returns what may pass on (nothing until the whole Hello
    /// is in, then the rewritten Hello and whatever followed it). None once the Hello went
    /// by: `data` passes as it is, without a copy of everything after the Hello.
    pub(crate) fn edit(
        &mut self,
        data: &[u8],
        f: &mut HelloEdit,
    ) -> Result<Option<Vec<u8>>, HelloError> {
        if self.done {
            return Ok(None);
        }
        let mut rest = data;
        if self.buf.len() < 4 {
            let take = rest.len().min(4 - self.buf.len());
            let (head, tail) = rest.split_at_checked(take).unwrap_or((rest, &[]));
            self.buf.extend_from_slice(head);
            rest = tail;
        }
        let Some(len) = self.buf.get(..4).and_then(|l| {
            l.first_chunk::<4>()
                .map(|a| u32::from_le_bytes(*a) as usize)
        }) else {
            return Ok(Some(Vec::new()));
        };
        if len > HELLO_MAX {
            return Err(HelloError::TooBig);
        }
        let need = (4 + len).saturating_sub(self.buf.len());
        let take = rest.len().min(need);
        let (head, trailing) = rest.split_at_checked(take).unwrap_or((rest, &[]));
        self.buf.extend_from_slice(head);
        if self.buf.len() < 4 + len {
            return Ok(Some(Vec::new()));
        }
        let Some(frame) = self.buf.get(4..4 + len) else {
            return Ok(Some(Vec::new()));
        };
        let Some(Msg::Hello {
            version,
            game,
            id,
            mut name,
            mut udp,
            key,
            nonce,
        }) = Msg::decode(frame)
        else {
            return Err(HelloError::NotHello);
        };
        f(id, &mut name, &mut udp)?;
        let hello = Msg::Hello {
            version,
            game,
            id,
            name,
            udp,
            key,
            nonce,
        }
        .encode();
        let mut out = Vec::with_capacity(4 + hello.len() + trailing.len());
        out.extend_from_slice(&(hello.len() as u32).to_le_bytes());
        out.extend_from_slice(&hello);
        out.extend_from_slice(trailing);
        self.buf = Vec::new();
        self.done = true;
        Ok(Some(out))
    }

    /// The far end's side of a connection through another player: its Hello's UDP port
    /// can't be reached through the relay, so it says none and unreliable data stays on
    /// the connection.
    pub(crate) fn no_udp(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>, HelloError> {
        self.edit(data, &mut |_, _, udp| {
            *udp = 0;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream() -> Vec<u8> {
        let hello = Msg::Hello {
            version: 8,
            game: "g".into(),
            id: PeerId([1; 16]),
            name: "n".into(),
            udp: 5000,
            key: [2; 32],
            nonce: [3; 16],
        }
        .encode();
        let mut s = (hello.len() as u32).to_le_bytes().to_vec();
        s.extend_from_slice(&hello);
        s.extend_from_slice(b"after");
        s
    }

    #[test]
    fn the_hello_is_rewritten_in_pieces_and_the_rest_passes() {
        let s = stream();
        let mut f = HelloRewriter::default();
        let mut out = f.no_udp(&s[..3]).unwrap().unwrap();
        assert!(out.is_empty());
        out.extend(f.no_udp(&s[3..10]).unwrap().unwrap());
        out.extend(f.no_udp(&s[10..]).unwrap().unwrap());
        assert_eq!(f.no_udp(b"more").unwrap(), None, "passes as it is");
        out.extend(b"more");
        let len = u32::from_le_bytes(out[..4].try_into().unwrap()) as usize;
        assert!(matches!(
            Msg::decode(&out[4..4 + len]),
            Some(Msg::Hello { udp: 0, .. })
        ));
        assert_eq!(&out[4 + len..], b"aftermore");
        assert!(
            HelloRewriter::default()
                .no_udp(&[5, 0, 0, 0, 21, 0, 0, 0, 0])
                .is_err(),
            "not a hello"
        );
        assert!(
            HelloRewriter::default().no_udp(&[0, 0, 2, 0]).is_err(),
            "too big for a hello"
        );
    }

    #[test]
    fn an_edit_sees_the_sender_and_changes_name_and_port() {
        let mut f = HelloRewriter::default();
        let out = f
            .edit(&stream(), &mut |id, name, udp| {
                assert_eq!(id, PeerId([1; 16]));
                *name = "renamed".into();
                *udp = 7;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let len = u32::from_le_bytes(out[..4].try_into().unwrap()) as usize;
        match Msg::decode(&out[4..4 + len]) {
            Some(Msg::Hello { name, udp, .. }) => assert_eq!((name.as_str(), udp), ("renamed", 7)),
            m => panic!("{m:?}"),
        }
        assert!(
            HelloRewriter::default()
                .edit(&stream(), &mut |_, _, _| {
                    Err(HelloError::Rejected("refused".into()))
                })
                .is_err()
        );
    }
}
