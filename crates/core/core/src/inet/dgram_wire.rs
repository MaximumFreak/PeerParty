//! Downward-only leaf module holding shared mesh datagram framing constants and
//! header helpers used by both `inet` and `mesh` without creating an `inet <-> mesh`
//! dependency cycle.

use crate::id::PeerId;
#[cfg(any(test, feature = "test-util"))]
use crate::wire::Msg;
use crate::wire::{MAX_FRAME, VERSION};

/// Bytes queued for one peer that hasn't taken them yet. A peer that stops reading (a
/// hung game, a broken path) is cut at this point instead of growing our memory without
/// end: it reconnects and starts again. Four of the largest frames.
pub(crate) const SEND_QUEUE_MAX: usize = 4 * MAX_FRAME;

pub(crate) const DGRAM_PING: u8 = 0;
pub(crate) const DGRAM_PONG: u8 = 1;
pub(crate) const DGRAM_MSG: u8 = 2;
/// Channel data with the sender's epoch and a sequence number; only sent to a peer that
/// echoed our epoch with `CAP_SEQ` (older copies ignore unknown kinds).
pub(crate) const DGRAM_SEQ: u8 = 3;
/// Capability bits in a ping or pong body.
pub(crate) const CAP_SEQ: u8 = 1;
pub(crate) const SEQ_HEADER: usize = 4 + 4;
pub(crate) const DGRAM_HEADER: usize = 2 + 2 + 1 + 16;

/// A datagram's header, in a buffer with room for `body` bytes after it.
#[cfg(any(test, feature = "test-util"))]
pub(crate) fn datagram_head(kind: u8, from: PeerId, body: usize) -> Vec<u8> {
    let mut d = Vec::with_capacity(DGRAM_HEADER + body);
    d.extend_from_slice(b"PP");
    d.extend_from_slice(&VERSION.to_le_bytes());
    d.push(kind);
    d.extend_from_slice(&from.0);
    d
}

/// (kind, sender, body) of one of our datagrams.
pub(crate) fn parse_datagram(d: &[u8]) -> Option<(u8, PeerId, &[u8])> {
    let (head, body) = d.split_at_checked(DGRAM_HEADER)?;
    if head.get(..2) != Some(b"PP") || head.get(2..4) != Some(&VERSION.to_le_bytes()) {
        return None;
    }
    let kind = *head.get(4)?;
    let id = PeerId(head.get(5..21)?.try_into().ok()?);
    Some((kind, id, body))
}

/// Whether `d` is one of our datagrams and says `peer` sent it.
pub(crate) fn datagram_is_from(d: &[u8], peer: PeerId) -> bool {
    parse_datagram(d).is_some_and(|(_, id, _)| id == peer)
}

/// A channel message as one datagram, built in one buffer: sequenced (with our `epoch`
/// and a sequence number of 0 for `set_seq` to fill in once it is sent) or plain.
#[cfg(any(test, feature = "test-util"))]
pub(crate) fn unreliable_datagram(from: PeerId, epoch: Option<u32>, msg: &Msg) -> Vec<u8> {
    let kind = if epoch.is_some() {
        DGRAM_SEQ
    } else {
        DGRAM_MSG
    };
    let mut d = datagram_head(kind, from, SEQ_HEADER + 256);
    if let Some(epoch) = epoch {
        d.extend_from_slice(&epoch.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
    }
    msg.encode_onto(d)
}
