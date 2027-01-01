//! Messages between copies, and their byte format. Little-endian, length-prefixed
//! strings and lists. Everything a peer sends is untrusted: decoding stops at the first
//! malformed field and the message is dropped.

use crate::id::PeerId;
use crate::lobby::{Attr, Claim, Lobby, Query};

mod codec;
use codec::WireField;
pub use codec::{JoinResult, R, W};

/// 3: the hello carries the sender's key and is followed by `Proof`; a peer id is its
/// key's hash. 4: a session survives a dropped connection (`Session`, `Ack`, `Bye`).
/// 5: `JoinElsewhere`. 6: a join carries a secret its owner checks; a member that lost
/// only its own link to a lobby's owner asks the others (`OwnerCheck`, `OwnerHere`).
/// 7: unlisted lobbies. 8: session messages carry their numbers (`Numbered`, `Resend`);
/// a connection can run through another player (`Relay`, `RelayEnd`); lobbies carry
/// their owner's signed claim (`Claim`), `State` the lobby's secret key for its members
/// and `JoinReply` the claim.
pub const VERSION: u16 = 8;
/// Larger frames are a broken or hostile peer.
pub const MAX_FRAME: usize = 1 << 24;

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Hello {
        version: u16,
        game: String,
        id: PeerId,
        name: String,
        /// Our data socket's UDP port, for unreliable channel data (0: none).
        udp: u16,
        /// The sender's public key, which `id` is the hash of (`PeerId::of_key`).
        key: [u8; 32],
        /// Made up for this connection: what the other side's `Proof` signs.
        nonce: [u8; 16],
    },
    /// Sent once each way, right after the hellos: the sender's signature
    /// (`IdentityKey::sign_hello`) over both hellos' ids and nonces, which shows it
    /// holds the key its id comes from. Nothing else is taken from a connection before
    /// it.
    Proof {
        sig: [u8; 64],
    },
    Search {
        search: u64,
        query: Query,
    },
    SearchReply {
        search: u64,
        lobbies: Vec<Lobby>,
    },
    Join {
        lobby: String,
        /// What the joiner was given to get in (a lobby's password, an invitation): the
        /// owner's front end checks it (`Lan::set_join_check`). Empty for none.
        secret: String,
    },
    JoinReply {
        lobby: String,
        result: JoinResult,
        /// The answering owner's claim to the lobby (see `Claim`).
        claim: Claim,
    },
    /// The owner's full snapshot, sent to every member after any change, with the
    /// lobby's secret key (see `Claim`; zeros for none).
    State {
        lobby: Lobby,
        secret: [u8; 32],
    },
    Leave {
        lobby: String,
    },
    /// A member's own attributes, sent to the owner.
    MemberAttrs {
        lobby: String,
        attrs: Vec<Attr>,
    },
    Closed {
        lobby: String,
    },
    Kicked {
        lobby: String,
    },
    ChanRequest {
        socket: String,
    },
    ChanAccept {
        socket: String,
    },
    ChanData {
        socket: String,
        channel: u8,
        reliable: bool,
        data: Vec<u8>,
    },
    ChanClose {
        socket: String,
    },
    /// The sender's whole presence (rich presence) set, sent on change and on connect.
    Presence {
        kv: Vec<(String, String)>,
    },
    /// "Join me": an SDK connect string (Steam rich presence `connect`) and/or the
    /// lobby to join, as the sender sees it.
    Invite {
        connect: String,
        lobby: Option<Lobby>,
    },
    /// The last message on a connection the sender moved off (to a better path: LAN
    /// over a room tunnel, a room over public sessions): everything after it comes on
    /// the new connection.
    Moved,
    /// The first message on a connection to a peer we haven't heard this from since it
    /// connected or came back (see `link`): our process's session, the one we hold for
    /// the peer (0: none), and where our side of it stands.
    Session {
        mine: u64,
        yours: u64,
        sent: u64,
        recv: u64,
        first: u64,
    },
    /// How many of the peer's messages we have (see `link`): it needn't keep them.
    Ack {
        recv: u64,
    },
    /// The sender is leaving for good (not a dropped connection): no need to wait for
    /// it to come back.
    Bye,
    /// The answer to a Join sent to a player that doesn't own the lobby (any more): ask
    /// `owner`, which does as far as the sender knows.
    JoinElsewhere {
        lobby: String,
        owner: PeerId,
    },
    /// From a member whose connection to a lobby's owner is gone, to the lobby's other
    /// members: is `owner` still there for you? A member that still reaches it passes
    /// the question on to it; the owner answers with `OwnerHere`.
    OwnerCheck {
        lobby: String,
        owner: PeerId,
    },
    /// The owner still runs the lobby (from the owner to the member that passed the
    /// question on, and from that member to the one that asked): only the asker's own
    /// link to it broke, so the asker is out of the lobby rather than electing a new
    /// owner of its own.
    OwnerHere {
        lobby: String,
    },
    /// A counted message of the sender's session and its number there (see `link`):
    /// every message that counts goes in one of these.
    Numbered {
        n: u64,
        msg: Box<Msg>,
    },
    /// Send again everything you keep past `from`: what came from the sender has a gap
    /// there (see `link`).
    Resend {
        from: u64,
    },
    /// Bytes of a connection between `from` and `to` that runs through the player in
    /// between (see `lan::relay`): from an end to the player in between, and on from
    /// it to the other end. `stream` tells the connections apart.
    Relay {
        stream: u64,
        from: PeerId,
        to: PeerId,
        data: Vec<u8>,
    },
    /// That connection is over (or refused), the same way.
    RelayEnd {
        stream: u64,
        from: PeerId,
        to: PeerId,
    },
}

macro_rules! define_wire_msgs {
    (
        $( $tag:literal => $var:ident $( { $($field:ident),* $(,)? } )? ),* $(,)?
    ) => {
        /// `encode`, appended to `buf` (a header the caller already wrote), so a datagram is
        /// built in one buffer.
        pub fn encode_onto(&self, buf: Vec<u8>) -> Vec<u8> {
            let mut w = W(buf);
            match self {
                $(
                    Msg::$var $( { $($field),* } )? => {
                        w.u8($tag);
                        $( $( WireField::enc($field, &mut w); )* )?
                    }
                )*
                Msg::Numbered { n, msg } => {
                    w.u8(25);
                    w.u64(*n);
                    let head = std::mem::take(&mut w.0);
                    w.0 = msg.encode_onto(head);
                }
            }
            w.0
        }

        pub fn decode(b: &[u8]) -> Option<Msg> {
            let mut r = R::new(b);
            let msg = match r.u8()? {
                $(
                    $tag => Msg::$var $( { $( $field: WireField::dec(&mut r)? ),* } )?,
                )*
                25 => {
                    let n = r.u64()?;
                    // Exactly one message that counts: never a number around a number. That is
                    // checked before decoding what is inside, so a frame of numbers nested a
                    // million deep is turned away at once instead of recursing off the stack.
                    let inner = b.get(r.p..)?;
                    if inner.first() == Some(&25) {
                        return None;
                    }
                    let msg = Msg::decode(inner)?;
                    if !msg.is_counted() {
                        return None;
                    }
                    return Some(Msg::Numbered { n, msg: Box::new(msg) });
                }
                _ => return None,
            };
            (r.p == b.len()).then_some(msg)
        }
    };
}

impl Msg {
    /// Whether a message is numbered in a session (see `link`): everything on the
    /// ordered stream except what is about the stream itself, and unreliable channel
    /// data, which may travel as a datagram instead (`Conn::send_unreliable_chan`) and may be
    /// lost anyway.
    pub(crate) fn is_counted(&self) -> bool {
        !matches!(
            self,
            Msg::Hello { .. }
                | Msg::Proof { .. }
                | Msg::Moved
                | Msg::Session { .. }
                | Msg::Ack { .. }
                | Msg::Bye
                | Msg::Numbered { .. }
                | Msg::Resend { .. }
                | Msg::ChanData {
                    reliable: false,
                    ..
                }
        )
    }

    pub fn encode(&self) -> Vec<u8> {
        self.encode_onto(Vec::with_capacity(self.encode_hint()))
    }

    define_wire_msgs! {
        1  => Hello { version, game, id, name, udp, key, nonce },
        18 => Proof { sig },
        2  => Search { search, query },
        3  => SearchReply { search, lobbies },
        4  => Join { lobby, secret },
        5  => JoinReply { lobby, result, claim },
        6  => State { lobby, secret },
        7  => Leave { lobby },
        8  => MemberAttrs { lobby, attrs },
        9  => Closed { lobby },
        10 => Kicked { lobby },
        11 => ChanRequest { socket },
        12 => ChanAccept { socket },
        13 => ChanData { socket, channel, reliable, data },
        14 => ChanClose { socket },
        15 => Presence { kv },
        16 => Invite { connect, lobby },
        17 => Moved,
        19 => Session { mine, yours, sent, recv, first },
        20 => Ack { recv },
        21 => Bye,
        22 => JoinElsewhere { lobby, owner },
        23 => OwnerCheck { lobby, owner },
        24 => OwnerHere { lobby },
        26 => Resend { from },
        27 => Relay { stream, from, to, data },
        28 => RelayEnd { stream, from, to },
    }

    /// Approximate encoded byte length so callers can size the output buffer once.
    pub fn encode_hint(&self) -> usize {
        match self {
            Msg::ChanData { socket, data, .. } => 11usize
                .saturating_add(socket.len())
                .saturating_add(data.len()),
            Msg::Relay { data, .. } => 45usize.saturating_add(data.len()),
            Msg::State { lobby, .. } => 128usize
                .saturating_add(lobby.attrs.len().saturating_mul(48))
                .saturating_add(lobby.members.len().saturating_mul(128)),
            _ => 64,
        }
    }

    /// What goes before a message sent as number `n` of a session (`Msg::Numbered`), so
    /// the message itself is encoded straight after it, not cloned into one. `extra_cap`
    /// sets aside room for the encoded message so `encode_onto` doesn't reallocate.
    pub fn numbered_head(n: u64, extra_cap: usize) -> Vec<u8> {
        let mut h = Vec::with_capacity(9usize.saturating_add(extra_cap));
        h.push(25);
        h.extend_from_slice(&n.to_le_bytes());
        h
    }
}

/// Encodes `Msg::Numbered { n: 0, msg: Msg::ChanData { socket, channel, reliable, data } }`
/// in one allocation without materializing owned `String`/`Vec<u8>` fields. Call
/// `stamp_numbered_frame` once the session sequence number is assigned.
pub fn encode_numbered_chan_data_unnumbered(
    socket: &str,
    channel: u8,
    reliable: bool,
    data: &[u8],
) -> Vec<u8> {
    let total = 20usize
        .saturating_add(socket.len())
        .saturating_add(data.len());
    let mut w = W(Vec::with_capacity(total));
    w.u8(25);
    w.u64(0);
    w.u8(13);
    w.str(socket);
    w.u8(channel);
    w.u8(u8::from(reliable));
    w.bytes(data);
    w.0
}

/// Encodes `Msg::Numbered { n: 0, msg: Msg::Relay { stream, from, to, data } }` in one
/// allocation without materializing a `Box<Msg>` or cloning `data`. Call
/// `stamp_numbered_frame` once the session sequence number is assigned.
pub fn encode_numbered_relay_unnumbered(
    stream: u64,
    from: &PeerId,
    to: &PeerId,
    data: &[u8],
) -> Vec<u8> {
    let total = 54usize.saturating_add(data.len());
    let mut w = W(Vec::with_capacity(total));
    w.u8(25);
    w.u64(0);
    w.u8(27);
    w.u64(stream);
    w.id(from);
    w.id(to);
    w.bytes(data);
    w.0
}

/// Stamps the sequence number `n` into a frame produced by
/// `encode_numbered_chan_data_unnumbered`, `encode_numbered_relay_unnumbered`, or
/// `encode_numbered_state_unnumbered`.
pub fn stamp_numbered_frame(frame: &mut [u8], n: u64) {
    if let Some(dst) = frame.get_mut(1..9) {
        dst.copy_from_slice(&n.to_le_bytes());
    }
}

/// Encodes `Msg::Numbered { n: 0, msg: Msg::State { lobby, secret } }` in one allocation
/// without cloning `lobby`. Call `stamp_numbered_frame` once the session sequence number
/// is assigned.
pub(crate) fn encode_numbered_state_unnumbered(lobby: &Lobby, secret: [u8; 32]) -> Vec<u8> {
    let cap = 128usize
        .saturating_add(lobby.attrs.len().saturating_mul(48))
        .saturating_add(lobby.members.len().saturating_mul(128));
    let mut w = W(Msg::numbered_head(0, cap));
    w.u8(6);
    w.lobby(lobby);
    w.0.extend_from_slice(&secret);
    w.0
}

/// Zero-allocation decode for `Msg::ChanData`, borrowing `socket` and `data` directly
/// from `b`. Accepts the exact same byte sequences as `Msg::decode` for `ChanData`.
pub fn decode_chan_data_ref(b: &[u8]) -> Option<(&str, u8, bool, &[u8])> {
    let mut r = R::new(b);
    if r.u8()? != 13 {
        return None;
    }
    let socket_len = r.u32()? as usize;
    let socket = std::str::from_utf8(r.take(socket_len)?).ok()?;
    let channel = r.u8()?;
    let reliable = r.u8()? != 0;
    let data_len = r.u32()? as usize;
    let data = r.take(data_len)?;
    (r.p == b.len()).then_some((socket, channel, reliable, data))
}

/// The discovery beacon: who is here, for which game, and where to connect.
#[derive(Clone, Debug, PartialEq)]
pub struct Beacon {
    pub game: String,
    pub id: PeerId,
    pub port: u16,
}

const BEACON_MAGIC: &[u8; 4] = b"PPR1";

impl Beacon {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        w.0.extend_from_slice(BEACON_MAGIC);
        w.u16(VERSION);
        w.str(&self.game);
        w.id(&self.id);
        w.u16(self.port);
        w.0
    }

    /// A beacon's wire version, game and id, whatever its version: copies on other
    /// versions are told apart from no copy at all (`Sink::other_version`). Every version
    /// so far starts the same way.
    pub fn peek(b: &[u8]) -> Option<(u16, String, PeerId)> {
        if b.get(..4)? != BEACON_MAGIC {
            return None;
        }
        let mut r = R::new(b.get(4..)?);
        Some((r.u16()?, r.str()?, r.id()?))
    }

    pub fn decode(b: &[u8]) -> Option<Beacon> {
        if b.get(..4)? != BEACON_MAGIC {
            return None;
        }
        let mut r = R::new(b.get(4..)?);
        if r.u16()? != VERSION {
            return None;
        }
        let beacon = Beacon {
            game: r.str()?,
            id: r.id()?,
            port: r.u16()?,
        };
        (r.p == b.len() - 4).then_some(beacon)
    }
}

#[cfg(test)]
mod tests;
