//! Downward-only leaf types and pure wire helpers shared across `mesh`.

use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::id::PeerId;
use crate::wire::VERSION;

#[cfg(test)]
use crate::inet::dgram_wire::datagram_head;
pub(super) use crate::inet::dgram_wire::{
    CAP_SEQ, DGRAM_HEADER, DGRAM_MSG, DGRAM_PING, DGRAM_PONG, DGRAM_SEQ, SEQ_HEADER,
};
/// Maximum wire length of a `DGRAM_PING` or `DGRAM_PONG` datagram: header (21) +
/// `CAP_SEQ` (1) + sender epoch (4) + optional echoed epoch (4).
pub(super) const PING_MAX_DATAGRAM: usize = DGRAM_HEADER + 9;
/// Biggest datagram we send: under a typical 1500-byte MTU with room for headers.
pub(super) const MAX_DATAGRAM: usize = 1200;
/// Sequence numbers this far behind the newest are too old to deliver.
const SEQ_WINDOW: u32 = 64;

pub(crate) struct Config {
    pub game: String,
    pub me: PeerId,
    /// The key `me` is the hash of: what our hello is proved with.
    pub key: Arc<crate::identity_key::IdentityKey>,
    pub name: String,
    pub discovery_port: u16,
    /// Extra beacon targets for networks broadcast doesn't cross (VPNs, other subnets).
    pub extra_targets: Vec<SocketAddr>,
    /// Beacons and the same-PC board. Off, the mesh only connects where it's told to
    /// (`Mesh::dial_local`, from the internet tunnel) and to whoever dials it.
    pub lan_discovery: AtomicBool,
    pub handshake_timeout: Duration,
    pub lan_upgrade_every: Duration,
}

impl Config {
    pub(super) fn lan(&self) -> bool {
        self.lan_discovery.load(Ordering::Relaxed)
    }
}

pub(crate) enum WireFrame {
    Owned(Vec<u8>),
    Shared(Arc<Vec<u8>>),
}

impl std::ops::Deref for WireFrame {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v,
            Self::Shared(v) => v,
        }
    }
}

pub(super) enum TransportHandle {
    Tcp(TcpStream),
    Direct(Arc<crate::inet::DirectControl>),
}

impl TransportHandle {
    pub(super) fn shutdown(&self) {
        match self {
            Self::Tcp(s) => {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            Self::Direct(c) => c.shutdown(),
        }
    }
}

/// Which recent sequence numbers arrived: drops duplicates and datagrams more than
/// SEQ_WINDOW behind the newest, delivers reordered ones inside the window.
#[derive(Default)]
pub(crate) struct SeqWindow {
    started: bool,
    newest: u32,
    /// Bit i: newest - i arrived.
    seen: u64,
}

impl SeqWindow {
    /// Whether `seq` is new; records it.
    pub(crate) fn accept(&mut self, seq: u32) -> bool {
        if !self.started {
            self.started = true;
            self.newest = seq;
            self.seen = 1;
            return true;
        }
        let ahead = seq.wrapping_sub(self.newest) as i32;
        if ahead > 0 {
            let ahead = ahead as u32;
            self.seen = if ahead >= SEQ_WINDOW {
                0
            } else {
                self.seen << ahead
            };
            self.seen |= 1;
            self.newest = seq;
            return true;
        }
        let behind = ahead.unsigned_abs();
        if behind >= SEQ_WINDOW {
            return false;
        }
        let bit = 1u64 << behind;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }
}

/// What came of the peer's sequenced datagrams on one connection: its epoch (from its
/// pings and pongs) and the window of sequence numbers seen in that epoch.
#[derive(Default)]
pub(crate) struct PeerSeq {
    epoch: Option<u32>,
    window: SeqWindow,
}

impl PeerSeq {
    /// The peer's epoch, from a ping or pong. A different one is a new sequence (the
    /// peer's side of the connection changed, say after a tie-break), so the window
    /// starts over: kept, the old sequence's newest number would make the new one's
    /// first datagrams look stale and drop them.
    pub(crate) fn set_epoch(&mut self, epoch: u32) {
        if self.epoch != Some(epoch) {
            self.epoch = Some(epoch);
            self.window = SeqWindow::default();
        }
    }

    /// Whether a sequenced datagram is from the peer's current epoch and new; records it.
    pub(crate) fn accept(&mut self, epoch: u32, seq: u32) -> bool {
        self.epoch == Some(epoch) && self.window.accept(seq)
    }

    pub(crate) fn epoch(&self) -> Option<u32> {
        self.epoch
    }
}

/// A ping body (`echo` None) or a pong body (`echo` = the epoch of the ping it answers):
/// our capabilities and epoch.
#[cfg(test)]
pub(super) fn caps_body(epoch: u32, echo: Option<u32>) -> Vec<u8> {
    let mut b = Vec::with_capacity(if echo.is_some() { 9 } else { 5 });
    b.push(CAP_SEQ);
    b.extend_from_slice(&epoch.to_le_bytes());
    if let Some(e) = echo {
        b.extend_from_slice(&e.to_le_bytes());
    }
    b
}

#[cfg(test)]
pub(super) fn datagram(kind: u8, from: PeerId, body: &[u8]) -> Vec<u8> {
    let mut d = datagram_head(kind, from, body.len());
    d.extend_from_slice(body);
    d
}

/// Encodes a `DGRAM_PING` or `DGRAM_PONG` datagram into `out` with zero heap allocations,
/// returning the populated byte length (`21`, `26`, or `30` bytes).
pub(super) fn encode_ping_pong(
    kind: u8,
    from: PeerId,
    caps: Option<(u32, Option<u32>)>,
    out: &mut [u8; PING_MAX_DATAGRAM],
) -> usize {
    let mut pos = 0;
    let mut put = |bytes: &[u8]| {
        if let Some(dst) = out.get_mut(pos..pos + bytes.len()) {
            dst.copy_from_slice(bytes);
        }
        pos += bytes.len();
    };
    put(b"PP");
    put(&VERSION.to_le_bytes());
    put(&[kind]);
    put(&from.0);
    if let Some((epoch, echo)) = caps {
        put(&[CAP_SEQ]);
        put(&epoch.to_le_bytes());
        if let Some(e) = echo {
            put(&e.to_le_bytes());
        }
    }
    pos
}

/// Encodes a `Msg::ChanData` datagram directly into `out`, returning the written length
/// when it fits (byte-for-byte identical to `unreliable_datagram` for `Msg::ChanData`).
pub(super) fn encode_unreliable_chan(
    from: PeerId,
    epoch: Option<u32>,
    socket: &str,
    channel: u8,
    reliable: bool,
    data: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let seq_len = if epoch.is_some() { SEQ_HEADER } else { 0 };
    // Wire layout of Msg::ChanData: tag(1) + socket_len(4) + socket + channel(1) + reliable(1) + data_len(4) + data.
    let total = DGRAM_HEADER
        .checked_add(seq_len)?
        .checked_add(11)?
        .checked_add(socket.len())?
        .checked_add(data.len())?;
    if total > out.len() {
        return None;
    }
    let socket_len = u32::try_from(socket.len()).ok()?;
    let data_len = u32::try_from(data.len()).ok()?;
    let kind = if epoch.is_some() {
        DGRAM_SEQ
    } else {
        DGRAM_MSG
    };
    let mut pos = 0;
    let mut put = |bytes: &[u8]| {
        if let Some(dst) = out.get_mut(pos..pos + bytes.len()) {
            dst.copy_from_slice(bytes);
        }
        pos += bytes.len();
    };
    put(b"PP");
    put(&VERSION.to_le_bytes());
    put(&[kind]);
    put(&from.0);
    if let Some(epoch) = epoch {
        put(&epoch.to_le_bytes());
        put(&0u32.to_le_bytes());
    }
    put(&[13u8]);
    put(&socket_len.to_le_bytes());
    put(socket.as_bytes());
    put(&[channel, reliable as u8]);
    put(&data_len.to_le_bytes());
    put(data);
    debug_assert_eq!(pos, total);
    Some(pos)
}

/// Writes a sequenced datagram's sequence number.
pub(super) fn set_seq(d: &mut [u8], seq: u32) {
    if let Some(s) = d.get_mut(DGRAM_HEADER + 4..DGRAM_HEADER + SEQ_HEADER) {
        s.copy_from_slice(&seq.to_le_bytes());
    }
}
