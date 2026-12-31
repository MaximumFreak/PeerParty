//! Handshake packet builders for tests that exercise forged and tampered packets.

use super::*;
use crate::wire::Msg;

/// Builds a MACed INIT handshake packet for `room` and ephemeral key `eph`.
pub fn init(room: &RoomCode, eph: &crypto::Ephemeral) -> Vec<u8> {
    init_with(room, &eph.blob)
}

/// An INIT carrying any 48 bytes as its key and nonce, properly MACed (anyone can
/// make these for public sessions).
pub fn init_with(room: &RoomCode, blob: &[u8; 48]) -> Vec<u8> {
    let mut p = head(T_INIT).to_vec();
    p.extend_from_slice(&room.room_id());
    p.extend_from_slice(blob);
    let tag = crypto::mac16(&room.init_key(), &[&p]);
    p.extend_from_slice(&tag);
    p
}

/// Encodes a `PeerInfo` handshake payload for tests.
pub fn peer_info(id: PeerId, game: &str, name: &str) -> Vec<u8> {
    PeerInfo {
        id,
        game: game.into(),
        name: name.into(),
    }
    .encode()
}

/// The frame for `data`: a mesh datagram that says `as_peer` sent `bytes` on `socket`.
pub fn forged_datagram(as_peer: PeerId, socket: &str, bytes: &[u8]) -> Vec<u8> {
    let msg = crate::wire::Msg::ChanData {
        socket: socket.into(),
        channel: 0,
        reliable: false,
        data: bytes.to_vec(),
    };
    let d = crate::inet::dgram_wire::unreliable_datagram(as_peer, None, &msg);
    let mut f = vec![F_DGRAM];
    f.extend_from_slice(&(d.len() as u16).to_le_bytes());
    f.extend_from_slice(&d);
    f
}

/// The INIT to send again, with its cookie, when `d` is a cookie for `eph`.
pub fn init_answering(room: &RoomCode, eph: &crypto::Ephemeral, d: &[u8]) -> Option<Vec<u8>> {
    Some(init_with_cookie(
        room,
        &eph.blob,
        &cookie_in(room, &eph.blob, d)?,
    ))
}

/// `init_answering`'s INIT, but for `blob` and with any 16 bytes as the cookie.
pub fn init_with_cookie(room: &RoomCode, blob: &[u8; 48], cookie: &[u8; 16]) -> Vec<u8> {
    let mut p = head(T_INIT).to_vec();
    p.extend_from_slice(&room.room_id());
    p.extend_from_slice(blob);
    p.extend_from_slice(cookie);
    let tag = crypto::mac16(&room.init_key(), &[&p]);
    p.extend_from_slice(&tag);
    p
}

/// The cookie in `d`, if it's one answering an INIT with `blob`.
pub fn cookie_in(room: &RoomCode, blob: &[u8; 48], d: &[u8]) -> Option<[u8; 16]> {
    if d.len() != COOKIE_LEN
        || d.get(..HEAD) != Some(&head(T_COOKIE))
        || d.get(HEAD..HEAD + 8) != Some(&room.room_id())
        || d.get(HEAD + 8..HEAD + 56) != Some(&blob[..])
    {
        return None;
    }
    d.get(HEAD + 56..)?.try_into().ok()
}

/// From a CONFIRM we got: the sender's blob, if it's one for `eph`.
pub fn confirm_sender(room: &RoomCode, eph: &crypto::Ephemeral, d: &[u8]) -> Option<[u8; 48]> {
    if d.len() < CONFIRM_AD + 16
        || d.get(..HEAD) != Some(&head(T_CONFIRM))
        || d.get(HEAD..HEAD + 8) != Some(&room.room_id())
    {
        return None;
    }
    if d.get(HEAD + 56..CONFIRM_AD) != Some(&eph.blob[..]) {
        return None;
    }
    d.get(HEAD + 8..HEAD + 56)?.try_into().ok()
}

/// A data packet in the session `eph` / `theirs`, sealed with counter `c`.
pub fn data(
    room: &RoomCode,
    eph: &crypto::Ephemeral,
    theirs: &[u8; 48],
    c: u64,
    plain: &[u8],
) -> Option<Vec<u8>> {
    let keys = crypto::Keys::derive(&room.psk(), eph, theirs)?;
    let mut p = head(T_DATA).to_vec();
    p.extend_from_slice(&c.to_le_bytes());
    let sealed = keys.seal(c, &p, plain);
    p.extend_from_slice(&sealed);
    Some(p)
}

/// The nonce in the hello the other side's mesh sent first, out of the data packets
/// it came in (what a test player's own hello must be proved against).
pub fn hello_nonce(
    room: &RoomCode,
    eph: &crypto::Ephemeral,
    theirs: &[u8; 48],
    packets: &[Vec<u8>],
) -> Option<[u8; 16]> {
    let keys = crypto::Keys::derive(&room.psk(), eph, theirs)?;
    let mut segs = std::collections::BTreeMap::new();
    for d in packets {
        let Some((ad, ct)) = d.split_at_checked(HEAD + 8) else {
            continue;
        };
        if ad.get(..HEAD) != Some(&head(T_DATA)) {
            continue;
        }
        let c = u64::from_le_bytes(ad.get(HEAD..HEAD + 8)?.try_into().ok()?);
        let Some(plain) = keys.open(c, ad, ct) else {
            continue;
        };
        let mut p = &plain[..];
        while let Some((&f, rest)) = p.split_first() {
            p = rest;
            let skip = match f {
                F_SEG => {
                    let seq = u32::from_le_bytes(p.get(..4)?.try_into().ok()?);
                    let len = u16::from_le_bytes(p.get(4..6)?.try_into().ok()?) as usize;
                    segs.insert(seq, p.get(6..6 + len)?.to_vec());
                    6 + len
                }
                F_ACK => 12,
                F_DGRAM => 2 + u16::from_le_bytes(p.get(..2)?.try_into().ok()?) as usize,
                F_PING | F_PONG => 8,
                F_ADDRS6 => 1 + *p.first()? as usize * 18,
                _ => break,
            };
            p = p.get(skip..)?;
        }
    }
    let mut stream = Vec::new();
    for (i, (seq, data)) in segs.iter().enumerate() {
        if *seq != i as u32 {
            break;
        }
        stream.extend_from_slice(data);
    }
    let len = u32::from_le_bytes(stream.get(..4)?.try_into().ok()?) as usize;
    match Msg::decode(stream.get(4..4 + len)?) {
        Some(Msg::Hello { nonce, .. }) => Some(nonce),
        _ => None,
    }
}

/// A test player's mesh hello, framed: the first thing it puts on the stream (the
/// side with the lower id is dialed by its own mesh and speaks first; the other
/// waits for this).
pub fn mesh_hello(key: &public::IdentityKey, game: &str, nonce: &[u8; 16]) -> Vec<u8> {
    mesh_hello_as(PeerId::of_key(&key.public()), &key.public(), game, nonce)
}

/// A framed mesh hello that says whatever it is told to: any id, with any key.
pub fn mesh_hello_as(id: PeerId, key: &[u8; 32], game: &str, nonce: &[u8; 16]) -> Vec<u8> {
    framed(&Msg::Hello {
        version: crate::wire::VERSION,
        game: game.into(),
        id,
        name: "Fuzz".into(),
        udp: 0,
        key: *key,
        nonce: *nonce,
    })
}

/// A framed mesh proof carrying `sig` (`IdentityKey::sign_hello` makes real ones).
pub fn mesh_proof(sig: [u8; 64]) -> Vec<u8> {
    framed(&Msg::Proof { sig })
}

/// The id and nonce in a mesh hello (one frame's body, without its length).
pub fn mesh_hello_read(body: &[u8]) -> Option<(PeerId, [u8; 16])> {
    match Msg::decode(body) {
        Some(Msg::Hello { id, nonce, .. }) => Some((id, nonce)),
        _ => None,
    }
}

fn framed(m: &Msg) -> Vec<u8> {
    let body = m.encode();
    let mut out = (body.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

/// What a hostile public player puts on the mesh stream after its `mesh_hello`: the
/// proof of it (it is who its key says: that much can't be faked; `owner_nonce` is
/// `hello_nonce`), then `n` framed messages aimed at `owner`'s lobby `victim` (forged
/// owner snapshots, closes and kicks, oversized attributes and presence, channel
/// traffic for sockets nobody opened, a second hello), most mutated while still
/// decoding, and last a frame that doesn't decode.
pub fn hostile_mesh_stream(
    key: &public::IdentityKey,
    game: &str,
    nonce: &[u8; 16],
    (owner, owner_nonce, victim): (PeerId, &[u8; 16], &str),
    seed: u64,
    n: usize,
) -> Vec<u8> {
    use crate::lobby::{Attr, Lobby, Member, Query, Value};
    use crate::wire::{JoinResult, VERSION};
    let me = PeerId::of_key(&key.public());
    let mut x = seed | 1;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let frame = |out: &mut Vec<u8>, body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    };
    let mut lobby = Lobby::new("eos.lobby");
    lobby.id = victim.into();
    lobby.owner = owner;
    lobby.attrs = vec![Attr {
        key: "host".into(),
        value: Value::Str("hijacked".into()),
        public: true,
    }];
    lobby.members = vec![Member {
        id: me,
        attrs: Vec::new(),
    }];
    let big = "A".repeat(20_000);
    let many: Vec<(String, String)> = (0..2000)
        .map(|i| (format!("k{i}"), big[..i % 300].to_string()))
        .collect();
    let seeds = [
        Msg::Hello {
            version: VERSION,
            game: game.into(),
            id: PeerId::random(),
            name: "again".into(),
            udp: 1,
            key: [3; 32],
            nonce: [4; 16],
        },
        Msg::Proof { sig: [5; 64] },
        Msg::Search {
            search: 1,
            query: Query::new("eos.lobby"),
        },
        Msg::SearchReply {
            search: 1,
            lobbies: vec![lobby.clone(); 100],
        },
        Msg::Join {
            lobby: victim.into(),
            secret: String::new(),
        },
        Msg::Join {
            lobby: victim.into(),
            secret: big.clone(),
        },
        Msg::OwnerCheck {
            lobby: victim.into(),
            owner: me,
        },
        Msg::OwnerHere {
            lobby: victim.into(),
        },
        Msg::JoinReply {
            lobby: victim.into(),
            result: JoinResult::Ok,
            claim: Default::default(),
        },
        Msg::State {
            lobby: lobby.clone(),
            secret: [0; 32],
        },
        Msg::Leave {
            lobby: victim.into(),
        },
        Msg::MemberAttrs {
            lobby: victim.into(),
            attrs: vec![Attr {
                key: big.clone(),
                value: Value::Str(big.clone()),
                public: true,
            }],
        },
        Msg::Closed {
            lobby: victim.into(),
        },
        Msg::Kicked {
            lobby: victim.into(),
        },
        Msg::ChanRequest {
            socket: "peerparty-ip:t:1".into(),
        },
        Msg::ChanAccept {
            socket: "nobody".into(),
        },
        Msg::ChanData {
            socket: "peerparty-ip:u".into(),
            channel: 255,
            reliable: true,
            data: vec![0; 4000],
        },
        Msg::ChanClose {
            socket: "nobody".into(),
        },
        Msg::Presence { kv: many },
        Msg::Invite {
            connect: big.clone(),
            lobby: Some(lobby.clone()),
        },
    ]
    .map(|m| m.encode());
    let mut out = Vec::new();
    frame(
        &mut out,
        &Msg::Proof {
            sig: key.sign_hello(game, (me, nonce), (owner, owner_nonce)),
        }
        .encode(),
    );
    for _ in 0..n {
        let Some(base) = seeds.get((next() % seeds.len() as u64) as usize) else {
            break;
        };
        let mut pick = base.clone();
        if next() % 3 != 0 && !base.is_empty() {
            for _ in 0..8 {
                let mut m = base.clone();
                for _ in 0..1 + next() % 4 {
                    let i = (next() % m.len() as u64) as usize;
                    if let Some(slot) = m.get_mut(i) {
                        *slot ^= 1 << (next() % 8);
                    }
                }
                if Msg::decode(&m).is_some() {
                    pick = m;
                    break;
                }
            }
        }
        frame(&mut out, &pick);
    }
    frame(&mut out, &[0xEE; 40]);
    out
}

/// A data packet carrying stream segment `seq`.
pub fn segment(
    room: &RoomCode,
    eph: &crypto::Ephemeral,
    theirs: &[u8; 48],
    c: u64,
    seq: u32,
    data: &[u8],
) -> Option<Vec<u8>> {
    let mut f = vec![F_SEG];
    f.extend_from_slice(&seq.to_le_bytes());
    f.extend_from_slice(&(data.len() as u16).to_le_bytes());
    f.extend_from_slice(data);
    self::data(room, eph, theirs, c, &f)
}

/// Builds a sealed CONFIRM handshake packet carrying `body`.
pub fn confirm(
    room: &RoomCode,
    eph: &crypto::Ephemeral,
    theirs: &[u8; 48],
    body: &[u8],
) -> Option<Vec<u8>> {
    let keys = crypto::Keys::derive(&room.psk(), eph, theirs)?;
    let mut p = head(T_CONFIRM).to_vec();
    p.extend_from_slice(&room.room_id());
    p.extend_from_slice(&eph.blob);
    p.extend_from_slice(theirs);
    let sealed = keys.seal(crypto::CONFIRM_COUNTER, &p, body);
    p.extend_from_slice(&sealed);
    Some(p)
}
