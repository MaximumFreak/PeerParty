//! Photon's ENet dialect over UDP, as a sans-IO state machine: feed it datagrams and
//! the time, take datagrams and delivered payloads out.
//!
//! Port of Luxon's `src/enet/enet_protocol.cpp`, `enet_peer_core.cpp`,
//! `enet_channel.cpp` and `enet_server.cpp` (BSD-3-Clause, see LICENSE-Luxon):
//! 12-byte big-endian datagram header (peer id, CRC flag 0/204, command count, sent
//! time, challenge), 12-byte command headers, VerifyConnect handshake, acks echoing the
//! sender's time, ordered reliable channels with fragments, unreliable sequenced and
//! unsequenced delivery, reliable-unsequenced (Exit Games' extension), resends with an
//! RTT estimate and a timeout. Differences from Luxon, each from how the real client
//! behaves:
//! a data command arriving while the handshake ack is still in flight completes the
//! handshake (the client only sends data after VerifyConnect), acks in a datagram are
//! handled before the rest, and fragments are kept in plain maps instead of windows.
//! Supports ENet datagram encryption (header type 1: AES-256-CBC with per-datagram IV
//! and HMAC-SHA256, modes 10 and 11 with randomized channel sequence numbers).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::util::crypto::{Aes256, hmac_sha256, random_bytes};

pub mod ct {
    pub const ACK: u8 = 1;
    pub const CONNECT: u8 = 2;
    pub const VERIFY_CONNECT: u8 = 3;
    pub const DISCONNECT: u8 = 4;
    pub const PING: u8 = 5;
    pub const RELIABLE: u8 = 6;
    pub const UNRELIABLE: u8 = 7;
    pub const FRAGMENT: u8 = 8;
    pub const UNSEQUENCED: u8 = 11;
    pub const RELIABLE_UNSEQUENCED: u8 = 14;
    pub const FRAGMENT_UNSEQUENCED: u8 = 15;
    pub const ACK_UNSEQUENCED: u8 = 16;
}

const FLAG_RELIABLE: u8 = 1;
const FLAG_UNSEQUENCED: u8 = 2;
pub const CONTROL: u8 = 0xFF;
const HEADER: usize = 12;
const ENCRYPTED_HEADER: usize = 7;
const IV_LEN: usize = 16;
const HMAC_LEN: usize = 32;
const ENCRYPTED_TYPE: u8 = 1;
const CMD_HEADER: usize = 12;
const MAX_CMDS: usize = 99;
const CRC_TYPE: u8 = 204;
const MAX_ASSEMBLY: usize = 500 * 1024;
/// The biggest message taken over any transport: what fragments may add up to here, so
/// TCP and WebSocket clients get the same limit as UDP ones.
pub const MAX_MESSAGE: usize = MAX_ASSEMBLY;
const WINDOW: u32 = 8192;
/// What one peer may have waiting to be delivered: commands that came ahead of a gap,
/// fragments of unfinished messages, messages not yet taken. Without it that is a window
/// of commands on each of up to 255 channels, at up to a datagram each. A client in step
/// holds one message being put together and a few stragglers.
const HOLD_MAX: usize = 8 << 20;
/// What a held command costs beyond its payload.
const CMD_COST: usize = 96;
const MAX_RESENDS: u32 = 7;
const DISCONNECT_TIMEOUT: i64 = 10_000;
const PING_INTERVAL: i64 = 1000;

/// Signed distance `a - b` in 32-bit wrapping sequence space.
fn seq_diff(a: u32, b: u32) -> i32 {
    a.wrapping_sub(b) as i32
}

/// Whether `seq` is strictly ahead of `base` and within `WINDOW` in 32-bit wrapping space.
fn seq_in_window(seq: u32, base: u32) -> bool {
    let d = seq_diff(seq, base);
    d > 0 && d <= WINDOW as i32
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cmd {
    pub ty: u8,
    pub ch: u8,
    pub flags: u8,
    pub reserved: u8,
    pub seq: u32,
    pub ack_seq: u32,
    pub ack_time: u32,
    pub unrel_seq: u32,
    pub group: u32,
    pub frag_start: u32,
    pub frag_count: u32,
    pub frag_no: u32,
    pub frag_total: u32,
    pub frag_off: u32,
    pub payload: Vec<u8>,
}

impl Cmd {
    fn new(ty: u8, ch: u8, flags: u8) -> Cmd {
        Cmd {
            ty,
            ch,
            flags,
            reserved: 4,
            ..Cmd::default()
        }
    }

    fn extra(&self) -> usize {
        match self.ty {
            ct::ACK | ct::ACK_UNSEQUENCED => 8,
            ct::UNRELIABLE | ct::UNSEQUENCED => 4,
            ct::FRAGMENT | ct::FRAGMENT_UNSEQUENCED => 20,
            _ => 0,
        }
    }

    pub fn wire_len(&self) -> usize {
        CMD_HEADER + self.extra() + self.payload.len()
    }

    fn reliable(&self) -> bool {
        self.flags & FLAG_RELIABLE != 0
    }

    /// Reliable-unsequenced commands have their own sequence space.
    fn unsequenced(&self) -> bool {
        self.flags & FLAG_UNSEQUENCED != 0
    }

    fn flags_match_type(&self) -> bool {
        match self.ty {
            ct::RELIABLE | ct::FRAGMENT => self.reliable() && !self.unsequenced(),
            ct::RELIABLE_UNSEQUENCED | ct::FRAGMENT_UNSEQUENCED => {
                self.reliable() && self.unsequenced()
            }
            ct::UNRELIABLE => !self.reliable() && !self.unsequenced(),
            ct::UNSEQUENCED => !self.reliable() && self.unsequenced(),
            _ => true,
        }
    }

    fn write(&self, w: &mut Vec<u8>) {
        w.extend_from_slice(&[self.ty, self.ch, self.flags, self.reserved]);
        w.extend_from_slice(&(self.wire_len() as u32).to_be_bytes());
        w.extend_from_slice(&self.seq.to_be_bytes());
        let fields: &[u32] = match self.ty {
            ct::ACK | ct::ACK_UNSEQUENCED => &[self.ack_seq, self.ack_time],
            ct::UNRELIABLE => &[self.unrel_seq],
            ct::UNSEQUENCED => &[self.group],
            ct::FRAGMENT | ct::FRAGMENT_UNSEQUENCED => &[
                self.frag_start,
                self.frag_count,
                self.frag_no,
                self.frag_total,
                self.frag_off,
            ],
            _ => &[],
        };
        for f in fields {
            w.extend_from_slice(&f.to_be_bytes());
        }
        w.extend_from_slice(&self.payload);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Header {
    pub peer_id: i16,
    pub crc: bool,
    pub sent_time: u32,
    pub challenge: u32,
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn crc_table() -> &'static [u32; 256] {
    use std::sync::OnceLock;
    static T: OnceLock<[u32; 256]> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
            *v = c;
        }
        t
    })
}

/// Photon's CRC: CRC-32 table, start 0xFFFFFFFF, no final xor, CRC field zeroed.
pub fn crc(data: &[u8]) -> u32 {
    let t = crc_table();
    data.iter().fold(0xFFFF_FFFFu32, |c, b| {
        (c >> 8) ^ t[((c as u8) ^ b) as usize]
    })
}

fn parse_cmds(data: &[u8], count: usize) -> Result<Vec<Cmd>, &'static str> {
    if count > MAX_CMDS {
        return Err("too many commands");
    }
    let mut off = 0;
    let mut cmds = Vec::with_capacity(count);
    for _ in 0..count {
        if off + CMD_HEADER > data.len() {
            return Err("truncated command header");
        }
        let len = be32(data, off + 4) as usize;
        // Not `off + len`: on 32-bit a length near 4 GiB would wrap past the check.
        if len < CMD_HEADER || len > data.len() - off {
            return Err("bad command length");
        }
        let mut c = Cmd {
            ty: data[off],
            ch: data[off + 1],
            flags: data[off + 2],
            reserved: data[off + 3],
            seq: be32(data, off + 8),
            ..Cmd::default()
        };
        let extra = c.extra();
        if len < CMD_HEADER + extra {
            return Err("command missing fields");
        }
        let f = off + CMD_HEADER;
        match c.ty {
            ct::ACK | ct::ACK_UNSEQUENCED => {
                c.ack_seq = be32(data, f);
                c.ack_time = be32(data, f + 4);
            }
            ct::UNRELIABLE => c.unrel_seq = be32(data, f),
            ct::UNSEQUENCED => c.group = be32(data, f),
            ct::FRAGMENT | ct::FRAGMENT_UNSEQUENCED => {
                c.frag_start = be32(data, f);
                c.frag_count = be32(data, f + 4);
                c.frag_no = be32(data, f + 8);
                c.frag_total = be32(data, f + 12);
                c.frag_off = be32(data, f + 16);
            }
            _ => {}
        }
        c.payload = data[f + extra..off + len].to_vec();
        cmds.push(c);
        off += len;
    }
    Ok(cmds)
}

pub fn parse(data: &[u8]) -> Result<(Header, Vec<Cmd>), &'static str> {
    if data.len() < HEADER {
        return Err("datagram too short");
    }
    let ty = data[2];
    if ty != 0 && ty != CRC_TYPE {
        return Err("unsupported datagram type");
    }
    let hdr = Header {
        peer_id: i16::from_be_bytes([data[0], data[1]]),
        crc: ty == CRC_TYPE,
        sent_time: be32(data, 4),
        challenge: be32(data, 8),
    };
    let count = data[3] as usize;
    let mut off = HEADER;
    if hdr.crc {
        if data.len() < HEADER + 4 {
            return Err("CRC flag without a CRC");
        }
        let got = be32(data, HEADER);
        let mut copy = data.to_vec();
        copy[HEADER..HEADER + 4].fill(0);
        if crc(&copy) != got {
            return Err("CRC mismatch");
        }
        off += 4;
    }
    let cmds = parse_cmds(&data[off..], count)?;
    Ok((hdr, cmds))
}

/// Parses an encrypted Photon ENet datagram (`ty == 1`):
/// `[peer_id: i16 BE][0x01][challenge: u32 BE][iv: 16][AES-256-CBC ciphertext][HMAC-SHA256: 32]`.
pub fn parse_encrypted(
    data: &[u8],
    aes: &Aes256,
    hmac_key: &[u8; 32],
) -> Result<(Header, Vec<Cmd>), &'static str> {
    if data.len() < ENCRYPTED_HEADER + IV_LEN + 16 + HMAC_LEN {
        return Err("encrypted datagram too short");
    }
    if data[2] != ENCRYPTED_TYPE {
        return Err("not an encrypted datagram");
    }
    let (body, mac) = data.split_at(data.len() - HMAC_LEN);
    let want = hmac_sha256(hmac_key, body);
    if want.iter().zip(mac).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
        return Err("HMAC mismatch");
    }
    let peer_id = i16::from_be_bytes([body[0], body[1]]);
    let challenge = be32(body, 3);
    let mut iv = [0u8; IV_LEN];
    iv.copy_from_slice(&body[ENCRYPTED_HEADER..ENCRYPTED_HEADER + IV_LEN]);
    let pt = aes
        .decrypt_cbc_iv(&iv, &body[ENCRYPTED_HEADER + IV_LEN..])
        .ok_or("encrypted datagram decrypt failed")?;
    if pt.len() < 5 {
        return Err("encrypted datagram plaintext too short");
    }
    let count = pt[0] as usize;
    let sent_time = be32(&pt, 1);
    let cmds = parse_cmds(&pt[5..], count)?;
    Ok((
        Header {
            peer_id,
            crc: false,
            sent_time,
            challenge,
        },
        cmds,
    ))
}

/// Builds an encrypted Photon ENet datagram (`ty == 1`).
pub fn build_encrypted(
    hdr: &Header,
    cmds: &[Cmd],
    aes: &Aes256,
    hmac_key: &[u8; 32],
    iv: &[u8; IV_LEN],
) -> Vec<u8> {
    let mut pt = Vec::with_capacity(5 + cmds.iter().map(Cmd::wire_len).sum::<usize>());
    pt.push(cmds.len() as u8);
    pt.extend_from_slice(&hdr.sent_time.to_be_bytes());
    for c in cmds {
        c.write(&mut pt);
    }
    let ct = aes.encrypt_cbc_iv(iv, &pt);
    let mut out = Vec::with_capacity(ENCRYPTED_HEADER + IV_LEN + ct.len() + HMAC_LEN);
    out.extend_from_slice(&hdr.peer_id.to_be_bytes());
    out.push(ENCRYPTED_TYPE);
    out.extend_from_slice(&hdr.challenge.to_be_bytes());
    out.extend_from_slice(iv);
    out.extend_from_slice(&ct);
    let tag = hmac_sha256(hmac_key, &out);
    out.extend_from_slice(&tag);
    out
}

pub fn build(hdr: &Header, cmds: &[Cmd]) -> Vec<u8> {
    let mut w = Vec::with_capacity(HEADER + 4 + cmds.iter().map(Cmd::wire_len).sum::<usize>());
    w.extend_from_slice(&hdr.peer_id.to_be_bytes());
    w.push(if hdr.crc { CRC_TYPE } else { 0 });
    w.push(cmds.len() as u8);
    w.extend_from_slice(&hdr.sent_time.to_be_bytes());
    w.extend_from_slice(&hdr.challenge.to_be_bytes());
    if hdr.crc {
        w.extend_from_slice(&[0; 4]);
    }
    for c in cmds {
        c.write(&mut w);
    }
    if hdr.crc {
        let v = crc(&w);
        w[HEADER..HEADER + 4].copy_from_slice(&v.to_be_bytes());
    }
    w
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Connecting,
    Connected,
    Disconnected,
    /// Disconnected because reliable commands went unacknowledged.
    TimedOut,
}

#[derive(Default)]
struct Channel {
    out_rel_seq: u32,
    out_unrel_seq: u32,
    out_unseq_rel_seq: u32,
    out_reliable: VecDeque<Cmd>,
    out_unreliable: VecDeque<Cmd>,
    in_rel_seq: u32,
    in_unrel_seq: u32,
    in_reliable: BTreeMap<u32, Cmd>,
    in_unreliable: BTreeMap<u32, Cmd>,
    in_unsequenced: VecDeque<Cmd>,
    unseq_done: u32,
    unseq_seen: BTreeSet<u32>,
    unseq_frags: HashMap<u32, Cmd>,
}

struct Sent {
    cmd: Cmd,
    sent_at: i64,
    count: u32,
    rto: i64,
    deadline: i64,
}

/// One delivered message.
#[derive(Debug, PartialEq)]
pub struct Delivery {
    pub channel: u8,
    pub reliable: bool,
    pub payload: Vec<u8>,
}

struct DatagramCrypto {
    aes: Aes256,
    hmac_key: [u8; 32],
}

pub struct Peer {
    pub state: State,
    pub peer_id: i16,
    challenge: u32,
    crc: bool,
    datagram_crypto: Option<DatagramCrypto>,
    mtu: usize,
    channel_count: u8,
    channels: HashMap<u8, Channel>,
    acks: Vec<Cmd>,
    sent: Vec<Sent>,
    rtt: i64,
    rtt_var: i64,
    last_ack: i64,
    out_group: u32,
    in_group: u32,
    group_window: [u32; 4],
    pub last_receive: i64,
    is_client: bool,
    /// At least what is held (see `HOLD_MAX`): counted up as commands come, and counted
    /// again from what is really there only when it passes the limit.
    held: usize,
}

impl Peer {
    fn blank(peer_id: i16, challenge: u32, mtu: usize, channel_count: u8, now: i64) -> Peer {
        Peer {
            state: State::Connecting,
            peer_id,
            challenge,
            crc: false,
            datagram_crypto: None,
            mtu: mtu.clamp(576, 1500),
            channel_count,
            channels: HashMap::new(),
            acks: Vec::new(),
            sent: Vec::new(),
            rtt: 200,
            rtt_var: 5,
            last_ack: now,
            out_group: 0,
            in_group: 0,
            group_window: [0; 4],
            last_receive: now,
            is_client: false,
            held: 0,
        }
    }

    fn holding(&self) -> usize {
        self.channels
            .values()
            .map(|ch| {
                let cmds = ch
                    .in_reliable
                    .values()
                    .chain(ch.in_unreliable.values())
                    .chain(ch.unseq_frags.values())
                    .chain(ch.in_unsequenced.iter());
                cmds.map(|c| c.payload.len() + CMD_COST).sum::<usize>() + ch.unseq_seen.len() * 32
            })
            .sum()
    }

    /// Whether there is room to hold `len` more bytes. A peer over the limit is one that
    /// isn't following the protocol; it is dropped, and what it had held with it.
    fn room_for(&mut self, len: usize) -> bool {
        self.held += len + CMD_COST;
        if self.held > HOLD_MAX {
            self.held = self.holding() + len + CMD_COST;
            if self.held > HOLD_MAX {
                self.channels.clear();
                self.state = State::Disconnected;
                return false;
            }
        }
        true
    }

    /// Server side: a datagram from an unknown address that carries Connect.
    /// Answers with VerifyConnect (32 bytes, the assigned peer id first).
    pub fn accept(hdr: &Header, cmds: &[Cmd], peer_id: i16, now: i64) -> Option<Peer> {
        let connect = cmds.iter().find(|c| c.ty == ct::CONNECT)?;
        let (mut mtu, mut channels) = (1200, 2);
        if connect.payload.len() >= 12 {
            mtu = u16::from_be_bytes([connect.payload[2], connect.payload[3]]) as usize;
            channels = connect.payload[11].max(1);
        }
        let mut p = Peer::blank(peer_id, hdr.challenge, mtu, channels, now);
        p.crc = hdr.crc;
        let mut v = Cmd::new(ct::VERIFY_CONNECT, CONTROL, FLAG_RELIABLE);
        v.payload = vec![0; 32];
        v.payload[..2].copy_from_slice(&peer_id.to_be_bytes());
        p.queue_reliable(v);
        Some(p)
    }

    /// Client side (tests and probes): queues Connect like the Photon client does.
    pub fn connect(challenge: u32, channel_count: u8, now: i64) -> Peer {
        let mut p = Peer::blank(-1, challenge, 1200, channel_count, now);
        p.is_client = true;
        let mut c = Cmd::new(ct::CONNECT, CONTROL, FLAG_RELIABLE);
        // The constants every Photon client sends (Luxon `send_connect`).
        let mut pl = vec![0u8; 32];
        pl[2..4].copy_from_slice(&1200u16.to_be_bytes());
        pl[6] = 128;
        pl[11] = channel_count;
        pl[22] = 19;
        pl[23] = 136;
        pl[27] = 2;
        pl[31] = 2;
        c.payload = pl;
        p.queue_reliable(c);
        p
    }

    fn channel(&mut self, ch: u8) -> Option<&mut Channel> {
        if ch != CONTROL && ch >= self.channel_count {
            return None;
        }
        Some(self.channels.entry(ch).or_default())
    }

    fn queue_reliable(&mut self, mut c: Cmd) {
        let unseq = c.unsequenced();
        let Some(ch) = self.channel(c.ch) else { return };
        if c.seq == 0 {
            c.seq = if unseq {
                ch.out_unseq_rel_seq = ch.out_unseq_rel_seq.wrapping_add(1);
                ch.out_unseq_rel_seq
            } else {
                ch.out_rel_seq = ch.out_rel_seq.wrapping_add(1);
                ch.out_rel_seq
            };
        }
        ch.out_reliable.push_back(c);
    }

    pub fn is_datagram_encrypted(&self) -> bool {
        self.datagram_crypto.is_some()
    }

    /// Activates Photon ENet datagram encryption (mode 10 or 11).
    ///
    /// When `randomize_seq` is true (mode 11), resets every channel's reliable sequence
    /// counters to `enc_key[idx % 32]` matching `EnetPeer::ApplyRandomizedSequenceNumbers`
    /// (where data channels `0..channel_count` use index `ch` and the control channel
    /// `0xFF` sits at index `channel_count`). Must be called right after `Init` is
    /// received and before `InitResponse` is queued.
    pub fn enable_datagram_encryption(
        &mut self,
        enc_key: [u8; 32],
        hmac_key: [u8; 32],
        randomize_seq: bool,
    ) {
        self.datagram_crypto = Some(DatagramCrypto {
            aes: Aes256::new(&enc_key),
            hmac_key,
        });
        if randomize_seq {
            for ch_num in (0..self.channel_count).chain(std::iter::once(CONTROL)) {
                let idx = if ch_num == CONTROL {
                    self.channel_count as usize
                } else {
                    ch_num as usize
                };
                let num = enc_key[idx % enc_key.len()] as u32;
                let ch = self.channels.entry(ch_num).or_default();
                ch.in_rel_seq = num;
                ch.out_rel_seq = num;
                ch.out_unseq_rel_seq = num;
                ch.unseq_done = num;
            }
        }
    }

    /// Parses an incoming datagram for this peer, requiring `ty == 1` once datagram
    /// encryption is active.
    pub fn parse_datagram(&self, data: &[u8]) -> Result<(Header, Vec<Cmd>), &'static str> {
        if let Some(crypto) = &self.datagram_crypto {
            parse_encrypted(data, &crypto.aes, &crypto.hmac_key)
        } else if data.len() >= 3 && data[2] == ENCRYPTED_TYPE {
            Err("encrypted datagram without keys")
        } else {
            parse(data)
        }
    }

    fn datagram_room(&self) -> usize {
        if self.datagram_crypto.is_some() {
            // Wire length = 7 + 16 + ((5 + cmds_len) / 16 + 1) * 16 + 32 <= mtu.
            let max_ct = (self
                .mtu
                .saturating_sub(ENCRYPTED_HEADER + IV_LEN + HMAC_LEN)
                / 16)
                * 16;
            max_ct.saturating_sub(6)
        } else {
            self.mtu - HEADER - if self.crc { 4 } else { 0 }
        }
    }

    fn build_datagram(&self, hdr: &Header, cmds: &[Cmd]) -> Vec<u8> {
        if let Some(crypto) = &self.datagram_crypto {
            let mut iv = [0u8; IV_LEN];
            let r = random_bytes(IV_LEN);
            let n = r.len().min(IV_LEN);
            iv[..n].copy_from_slice(&r[..n]);
            build_encrypted(hdr, cmds, &crypto.aes, &crypto.hmac_key, &iv)
        } else {
            build(hdr, cmds)
        }
    }

    /// Queues one message. Big reliable messages are split into fragments; unreliable
    /// ones that don't fit are sent reliably (as the Photon client does).
    pub fn send(&mut self, channel: u8, payload: &[u8], reliable: bool, unsequenced: bool) -> bool {
        if self.state != State::Connected || (channel != CONTROL && channel >= self.channel_count) {
            return false;
        }
        let frag_len = self.datagram_room().saturating_sub(36);
        if payload.len() <= frag_len {
            let (ty, flags) = match (reliable, unsequenced) {
                (true, false) => (ct::RELIABLE, FLAG_RELIABLE),
                (true, true) => (ct::RELIABLE_UNSEQUENCED, FLAG_RELIABLE | FLAG_UNSEQUENCED),
                (false, false) => (ct::UNRELIABLE, 0),
                (false, true) => (ct::UNSEQUENCED, FLAG_UNSEQUENCED),
            };
            let mut c = Cmd::new(ty, channel, flags);
            c.payload = payload.to_vec();
            if reliable {
                self.queue_reliable(c);
            } else {
                let unseq_group = if unsequenced {
                    self.out_group = self.out_group.wrapping_add(1);
                    Some(self.out_group)
                } else {
                    None
                };
                let Some(ch) = self.channel(channel) else {
                    return false;
                };
                match unseq_group {
                    Some(g) => c.group = g,
                    None => {
                        c.seq = ch.out_rel_seq;
                        ch.out_unrel_seq = ch.out_unrel_seq.wrapping_add(1);
                        c.unrel_seq = ch.out_unrel_seq;
                    }
                }
                ch.out_unreliable.push_back(c);
            }
            return true;
        }
        let Some(ch) = self.channel(channel) else {
            return false;
        };
        let start = if unsequenced {
            ch.out_unseq_rel_seq
        } else {
            ch.out_rel_seq
        }
        .wrapping_add(1);
        let count = payload.len().div_ceil(frag_len) as u32;
        for i in 0..count {
            let off = i as usize * frag_len;
            let end = (off + frag_len).min(payload.len());
            let mut c = if unsequenced {
                Cmd::new(
                    ct::FRAGMENT_UNSEQUENCED,
                    channel,
                    FLAG_RELIABLE | FLAG_UNSEQUENCED,
                )
            } else {
                Cmd::new(ct::FRAGMENT, channel, FLAG_RELIABLE)
            };
            c.frag_start = start;
            c.frag_count = count;
            c.frag_no = i;
            c.frag_total = payload.len() as u32;
            c.frag_off = off as u32;
            c.payload = payload[off..end].to_vec();
            self.queue_reliable(c);
        }
        true
    }

    /// Server-initiated disconnect: queue the Disconnect command and stop.
    pub fn disconnect(&mut self, now: i64) -> Vec<Vec<u8>> {
        if matches!(self.state, State::Disconnected | State::TimedOut) {
            return Vec::new();
        }
        self.queue_reliable(Cmd::new(ct::DISCONNECT, CONTROL, FLAG_RELIABLE));
        let out = self.flush(now);
        self.state = State::Disconnected;
        out
    }

    /// One received datagram (already parsed).
    pub fn handle(&mut self, hdr: &Header, cmds: Vec<Cmd>, now: i64) {
        if matches!(self.state, State::Disconnected | State::TimedOut)
            || hdr.challenge != self.challenge
        {
            return;
        }
        self.last_receive = now;
        if hdr.crc {
            self.crc = true;
        }
        // Acks first: the client puts them first anyway, and the VerifyConnect ack
        // must land before the Init that follows it.
        let (acks, rest): (Vec<Cmd>, Vec<Cmd>) = cmds
            .into_iter()
            .partition(|c| c.ty == ct::ACK || c.ty == ct::ACK_UNSEQUENCED);
        for c in acks {
            self.on_ack(&c, now);
        }
        for c in rest {
            if (c.ch != CONTROL && c.ch >= self.channel_count) || !c.flags_match_type() {
                continue;
            }
            if c.reliable() {
                let mut a = Cmd::new(
                    if c.unsequenced() {
                        ct::ACK_UNSEQUENCED
                    } else {
                        ct::ACK
                    },
                    c.ch,
                    0,
                );
                a.reserved = c.reserved;
                a.ack_seq = c.seq;
                a.ack_time = hdr.sent_time;
                self.acks.push(a);
            }
            self.execute(c);
        }
    }

    fn on_ack(&mut self, c: &Cmd, now: i64) {
        self.last_ack = now;
        let mut rtt = (now as u32).wrapping_sub(c.ack_time) as i64;
        if !(0..=self.rtt * 4).contains(&rtt) {
            rtt = self.rtt * 4;
        }
        // Never past the disconnect timeout: acks with made-up times would otherwise grow
        // it by a quarter each until the timer arithmetic overflows.
        rtt = rtt.min(DISCONNECT_TIMEOUT);
        let unseq = c.ty == ct::ACK_UNSEQUENCED;
        let Some(i) = self.sent.iter().position(|s| {
            s.cmd.seq == c.ack_seq && s.cmd.ch == c.ch && s.cmd.unsequenced() == unseq
        }) else {
            return;
        };
        let s = self.sent.remove(i);
        match s.cmd.ty {
            ct::VERIFY_CONNECT if self.state == State::Connecting => self.state = State::Connected,
            ct::CONNECT => self.rtt = rtt.max(15),
            _ => {
                // RFC 6298-style smoothing, as Luxon / the Photon client do.
                self.rtt_var -= self.rtt_var / 4;
                self.rtt_var += (rtt - self.rtt).abs() / 4;
                self.rtt += (rtt - self.rtt) / 8;
            }
        }
    }

    fn execute(&mut self, c: Cmd) {
        match c.ty {
            ct::VERIFY_CONNECT => {
                if self.is_client && self.state == State::Connecting && c.payload.len() >= 2 {
                    self.peer_id = i16::from_be_bytes([c.payload[0], c.payload[1]]);
                    self.state = State::Connected;
                }
            }
            ct::DISCONNECT => self.state = State::Disconnected,
            ct::RELIABLE
            | ct::RELIABLE_UNSEQUENCED
            | ct::UNRELIABLE
            | ct::UNSEQUENCED
            | ct::FRAGMENT
            | ct::FRAGMENT_UNSEQUENCED => {
                if self.state == State::Connecting && !self.is_client {
                    self.state = State::Connected;
                }
                if self.state != State::Connected
                    || !c.flags_match_type()
                    || !self.room_for(c.payload.len())
                {
                    return;
                }
                if c.ty == ct::FRAGMENT || c.ty == ct::FRAGMENT_UNSEQUENCED {
                    if c.frag_no >= c.frag_count
                        || c.frag_count > WINDOW
                        || c.frag_total as usize > MAX_ASSEMBLY
                        || c.frag_off >= c.frag_total
                        || c.frag_off as usize + c.payload.len() > c.frag_total as usize
                        || c.frag_start.wrapping_add(c.frag_no) != c.seq
                    {
                        return;
                    }
                    let (start, count, total, ch, seqd) = (
                        c.frag_start,
                        c.frag_count,
                        c.frag_total,
                        c.ch,
                        c.ty == ct::FRAGMENT,
                    );
                    if self.queue_incoming(c) {
                        self.try_assemble(ch, start, count, total, seqd);
                    }
                } else {
                    self.queue_incoming(c);
                }
            }
            // Connect retransmits, pings and server-time requests only need the ack.
            _ => {}
        }
    }

    fn queue_incoming(&mut self, c: Cmd) -> bool {
        let reliable = c.reliable();
        let unseq = c.unsequenced();
        if !reliable && unseq {
            if c.ch != CONTROL && c.ch >= self.channel_count {
                return false;
            }
            // Unsequenced groups: a 128-wide window of seen group numbers. Compared as
            // distances, so the numbers can wrap: up to half the number space ahead is
            // newer, the rest behind is old.
            let g = c.group;
            let idx = g % 128;
            let ahead = g.wrapping_sub(self.in_group);
            if ahead >= 0x8000_0000 {
                return false;
            }
            if ahead >= 128 {
                self.in_group = g - idx;
                self.group_window = [0; 4];
            } else if self.group_window[(idx / 32) as usize] & (1 << (idx % 32)) != 0 {
                return false;
            }
            self.group_window[(idx / 32) as usize] |= 1 << (idx % 32);
            let Some(ch) = self.channel(c.ch) else {
                return false;
            };
            ch.in_unsequenced.push_back(c);
            return true;
        }
        let Some(ch) = self.channel(c.ch) else {
            return false;
        };
        if reliable && unseq {
            if !seq_in_window(c.seq, ch.unseq_done) || ch.unseq_seen.contains(&c.seq) {
                return false;
            }
            if c.seq == ch.unseq_done.wrapping_add(1) {
                ch.unseq_done = ch.unseq_done.wrapping_add(1);
            } else {
                ch.unseq_seen.insert(c.seq);
            }
            while ch.unseq_seen.remove(&ch.unseq_done.wrapping_add(1)) {
                ch.unseq_done = ch.unseq_done.wrapping_add(1);
            }
            if c.ty == ct::FRAGMENT_UNSEQUENCED {
                ch.unseq_frags.insert(c.seq, c);
            } else {
                ch.in_unsequenced.push_back(c);
            }
            return true;
        }
        if reliable {
            if !seq_in_window(c.seq, ch.in_rel_seq) {
                return false;
            }
            let prev = ch
                .in_reliable
                .range(..=c.seq)
                .next_back()
                .or_else(|| ch.in_reliable.iter().next_back());
            let covered = prev.is_some_and(|(&start, prev)| {
                seq_diff(c.seq, start) >= 0 && seq_diff(prev.seq, c.seq) >= 0
            });
            if covered {
                return false;
            }
            ch.in_reliable.insert(c.seq, c);
            return true;
        }
        if seq_diff(c.seq, ch.in_rel_seq) < 0 || !seq_in_window(c.unrel_seq, ch.in_unrel_seq) {
            return false;
        }
        if ch.in_unreliable.contains_key(&c.unrel_seq) {
            return false;
        }
        ch.in_unreliable.insert(c.unrel_seq, c);
        true
    }

    fn try_assemble(&mut self, chn: u8, start: u32, count: u32, total: u32, sequenced: bool) {
        let Some(ch) = self.channel(chn) else { return };
        fn store(ch: &Channel, s: u32, sequenced: bool) -> Option<&Cmd> {
            if sequenced {
                ch.in_reliable.get(&s)
            } else {
                ch.unseq_frags.get(&s)
            }
        }
        // Each fragment was checked against what it says of itself; what the run is
        // built from is what they all agree on. One that names another run, or a whole
        // command sitting at a sequence number of this run, would be copied past the
        // end of the buffer.
        let fits = |i: u32, f: &Cmd| {
            (f.ty == ct::FRAGMENT || f.ty == ct::FRAGMENT_UNSEQUENCED)
                && (f.frag_start, f.frag_count, f.frag_no, f.frag_total) == (start, count, i, total)
                && f.frag_off as usize + f.payload.len() <= total as usize
        };
        if count == 0
            || !(0..count)
                .all(|i| store(ch, start.wrapping_add(i), sequenced).is_some_and(|f| fits(i, f)))
        {
            return;
        }
        let mut full = vec![0u8; total as usize];
        let mut head = Cmd::default();
        for i in 0..count {
            let s = start.wrapping_add(i);
            let Some(f) = (if sequenced {
                ch.in_reliable.remove(&s)
            } else {
                ch.unseq_frags.remove(&s)
            }) else {
                return;
            };
            let off = f.frag_off as usize;
            full[off..off + f.payload.len()].copy_from_slice(&f.payload);
            if i == 0 {
                head = f;
            }
        }
        head.payload = full;
        if sequenced {
            head.ty = ct::RELIABLE;
            // Delivered at the start sequence; consumes the whole run.
            head.seq = start.wrapping_add(count - 1);
            ch.in_reliable.insert(start, head);
        } else {
            head.ty = ct::RELIABLE_UNSEQUENCED;
            ch.in_unsequenced.push_back(head);
        }
    }

    /// Takes the next delivered message, in Photon's order: unsequenced, then
    /// unreliable whose reliable predecessor arrived, then the next reliable.
    pub fn dispatch(&mut self) -> Option<Delivery> {
        if self.state != State::Connected {
            return None;
        }
        let mut keys: Vec<u8> = self.channels.keys().copied().collect();
        keys.sort();
        for k in keys {
            let Some(ch) = self.channels.get_mut(&k) else {
                continue;
            };
            if let Some(c) = ch.in_unsequenced.pop_front() {
                return Some(Delivery {
                    channel: k,
                    reliable: c.reliable(),
                    payload: c.payload,
                });
            }
            // Unreliable, oldest first, dropping ones overtaken by reliable traffic.
            while let Some((&u, c)) = ch
                .in_unreliable
                .range(ch.in_unrel_seq.wrapping_add(1)..)
                .next()
                .or_else(|| ch.in_unreliable.iter().next())
            {
                if seq_diff(u, ch.in_unrel_seq) <= 0 || seq_diff(c.seq, ch.in_rel_seq) < 0 {
                    ch.in_unreliable.remove(&u);
                    continue;
                }
                if seq_diff(c.seq, ch.in_rel_seq) <= 0
                    && let Some(c) = ch.in_unreliable.remove(&u)
                {
                    ch.in_unrel_seq = c.unrel_seq;
                    return Some(Delivery {
                        channel: k,
                        reliable: false,
                        payload: c.payload,
                    });
                }
                break;
            }
            let next = ch.in_rel_seq.wrapping_add(1);
            if let Some(c) = ch.in_reliable.get(&next) {
                if c.ty == ct::FRAGMENT {
                    continue;
                }
                if let Some(c) = ch.in_reliable.remove(&next) {
                    ch.in_rel_seq = c.seq;
                    if c.ty == ct::RELIABLE {
                        return Some(Delivery {
                            channel: k,
                            reliable: true,
                            payload: c.payload,
                        });
                    }
                }
            }
        }
        None
    }

    /// Builds the datagrams to send now: acks, resends, pings, queued commands.
    pub fn flush(&mut self, now: i64) -> Vec<Vec<u8>> {
        if matches!(self.state, State::Disconnected | State::TimedOut) {
            return Vec::new();
        }
        // Resends.
        let mut resend = Vec::new();
        let mut i = 0;
        while i < self.sent.len() {
            let s = &self.sent[i];
            if now - s.sent_at > s.rto {
                if s.count > MAX_RESENDS || now > s.deadline {
                    self.state = State::TimedOut;
                    return Vec::new();
                }
                resend.push(self.sent.remove(i));
            } else {
                i += 1;
            }
        }
        // Ping when idle, so a vanished client times out.
        if self.state == State::Connected
            && self.sent.is_empty()
            && resend.is_empty()
            && now - self.last_ack > PING_INTERVAL
            && self.channels.values().all(|c| c.out_reliable.is_empty())
        {
            self.queue_reliable(Cmd::new(ct::PING, CONTROL, FLAG_RELIABLE));
            self.last_ack = now;
        }
        let mut queue: Vec<(Cmd, Option<Sent>)> = Vec::new();
        for a in self.acks.drain(..) {
            queue.push((a, None));
        }
        for s in resend {
            let c = s.cmd.clone();
            queue.push((c, Some(s)));
        }
        let mut keys: Vec<u8> = self.channels.keys().copied().collect();
        // Control channel first, then data channels in order.
        keys.sort_by_key(|k| if *k == CONTROL { -1 } else { *k as i32 });
        for k in keys {
            let Some(ch) = self.channels.get_mut(&k) else {
                continue;
            };
            for c in ch.out_reliable.drain(..) {
                queue.push((
                    c,
                    Some(Sent {
                        cmd: Cmd::default(),
                        sent_at: 0,
                        count: 0,
                        rto: 0,
                        deadline: 0,
                    }),
                ));
            }
            for c in ch.out_unreliable.drain(..) {
                queue.push((c, None));
            }
        }
        let hdr = Header {
            peer_id: self.peer_id,
            crc: self.crc,
            sent_time: now as u32,
            challenge: self.challenge,
        };
        let room = self.datagram_room();
        let mut out = Vec::new();
        let mut batch: Vec<Cmd> = Vec::new();
        let mut used = 0;
        for (c, sent) in queue {
            let len = c.wire_len();
            if !batch.is_empty() && (used + len > room || batch.len() == MAX_CMDS) {
                out.push(self.build_datagram(&hdr, &batch));
                batch.clear();
                used = 0;
            }
            if let Some(mut s) = sent {
                if s.count == 0 {
                    s.cmd = c.clone();
                    s.rto = (self.rtt + 4 * self.rtt_var).max(50);
                    s.deadline = now + DISCONNECT_TIMEOUT;
                } else {
                    s.rto *= 2;
                }
                s.count += 1;
                s.sent_at = now;
                self.sent.push(s);
            }
            used += len;
            batch.push(c);
        }
        if !batch.is_empty() {
            out.push(self.build_datagram(&hdr, &batch));
        }
        out
    }

    /// Milliseconds until `flush` has resend or ping work, for the server's timer.
    pub fn next_deadline(&self, now: i64) -> i64 {
        let mut t = now + PING_INTERVAL;
        for s in &self.sent {
            t = t.min(s.sent_at + s.rto + 1);
        }
        t
    }

    pub fn has_outgoing(&self) -> bool {
        !self.acks.is_empty()
            || self
                .channels
                .values()
                .any(|c| !c.out_reliable.is_empty() || !c.out_unreliable.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Delivers every datagram from `a` to `b` (optionally dropping some).
    fn pump(from: &mut Peer, to: &mut Peer, now: i64, drop: impl Fn(usize) -> bool) -> usize {
        let dgs = from.flush(now);
        let n = dgs.len();
        for (i, d) in dgs.into_iter().enumerate() {
            if drop(i) {
                continue;
            }
            let (h, cmds) = parse(&d).unwrap();
            to.handle(&h, cmds, now);
        }
        n
    }

    fn pair() -> (Peer, Peer) {
        let mut client = Peer::connect(0x1234_5678, 2, 0);
        let first = client.flush(0);
        let (h, cmds) = parse(&first[0]).unwrap();
        assert_eq!(h.peer_id, -1);
        let mut server = Peer::accept(&h, &cmds, 7, 0).unwrap();
        server.handle(&h, cmds, 0);
        pump(&mut server, &mut client, 1, |_| false);
        assert_eq!(client.state, State::Connected);
        assert_eq!(client.peer_id, 7);
        assert_eq!(server.state, State::Connecting);
        pump(&mut client, &mut server, 2, |_| false);
        assert_eq!(server.state, State::Connected);
        (client, server)
    }

    #[test]
    fn datagram_round_trip_and_crc() {
        let mut c = Cmd::new(ct::FRAGMENT, 1, FLAG_RELIABLE);
        c.seq = 3;
        c.frag_start = 3;
        c.frag_count = 2;
        c.frag_total = 10;
        c.payload = vec![1, 2, 3];
        let mut a = Cmd::new(ct::ACK, 0, 0);
        a.ack_seq = 9;
        a.ack_time = 77;
        for crc in [false, true] {
            let h = Header {
                peer_id: 5,
                crc,
                sent_time: 100,
                challenge: 42,
            };
            let d = build(&h, &[c.clone(), a.clone()]);
            assert_eq!(parse(&d).unwrap(), (h, vec![c.clone(), a.clone()]));
            if crc {
                let mut bad = d.clone();
                *bad.last_mut().unwrap() ^= 1;
                assert!(parse(&bad).is_err());
            }
        }
        // Header layout per Luxon: id, type, count, time, challenge.
        let d = build(
            &Header {
                peer_id: -1,
                crc: false,
                sent_time: 1,
                challenge: 2,
            },
            &[],
        );
        assert_eq!(d, [0xFF, 0xFF, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2]);
        assert!(parse(&d[..11]).is_err());
        assert!(parse(&[0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn handshake_and_ordered_reliable_delivery() {
        let (mut client, mut server) = pair();
        for i in 0..5u8 {
            assert!(client.send(0, &[i], true, false));
        }
        pump(&mut client, &mut server, 10, |_| false);
        let got: Vec<u8> = std::iter::from_fn(|| server.dispatch())
            .map(|d| d.payload[0])
            .collect();
        assert_eq!(got, [0, 1, 2, 3, 4]);
        // Wrong challenge is ignored.
        let d = build(
            &Header {
                peer_id: 7,
                crc: false,
                sent_time: 0,
                challenge: 1,
            },
            &[],
        );
        let (h, cmds) = parse(&d).unwrap();
        server.handle(&h, cmds, 11);
        assert_eq!(server.last_receive, 10);
    }

    #[test]
    fn lost_reliable_is_resent_and_order_kept() {
        let (mut client, mut server) = pair();
        client.send(0, b"a", true, false);
        pump(&mut client, &mut server, 10, |_| true); // lost
        client.send(0, b"b", true, false);
        pump(&mut client, &mut server, 20, |_| false);
        assert_eq!(server.dispatch(), None, "b must wait for a");
        pump(&mut server, &mut client, 21, |_| false); // ack for b
        pump(&mut client, &mut server, 400, |_| false); // resend of a
        assert_eq!(server.dispatch().unwrap().payload, b"a");
        assert_eq!(server.dispatch().unwrap().payload, b"b");
        assert_eq!(server.dispatch(), None);
    }

    #[test]
    fn fragments_reassemble_both_ways() {
        let (mut client, mut server) = pair();
        let big: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        client.send(1, &big, true, false);
        client.send(1, b"after", true, false);
        let n = pump(&mut client, &mut server, 10, |_| false);
        assert!(n >= 5);
        assert_eq!(server.dispatch().unwrap().payload, big);
        assert_eq!(server.dispatch().unwrap().payload, b"after");
        server.send(0, &big, true, true);
        pump(&mut server, &mut client, 11, |_| false);
        assert_eq!(client.dispatch().unwrap().payload, big);
    }

    fn frag(seq: u32, run: (u32, u32, u32), no: u32, off: u32, len: usize) -> Cmd {
        let mut c = Cmd::new(ct::FRAGMENT, 0, FLAG_RELIABLE);
        (
            c.seq,
            c.frag_start,
            c.frag_count,
            c.frag_total,
            c.frag_no,
            c.frag_off,
        ) = (seq, run.0, run.1, run.2, no, off);
        c.payload = vec![7; len];
        c
    }

    /// Fragments that disagree about their run, and a whole command where a fragment
    /// should be, were copied past the end of the buffer: a panic that ended the server.
    #[test]
    fn fragments_that_disagree_arent_put_together() {
        let h = Header {
            peer_id: 7,
            crc: false,
            sent_time: 5,
            challenge: 0x1234_5678,
        };
        let (_c, mut s) = pair();
        s.handle(
            &h,
            vec![
                frag(1, (1, 2, 1000), 0, 900, 100),
                frag(2, (1, 2, 10), 1, 0, 10),
            ],
            5,
        );
        assert_eq!(s.dispatch(), None);

        let (_c, mut s) = pair();
        let mut whole = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
        whole.seq = 2;
        whole.payload = vec![1; 1000];
        s.handle(&h, vec![whole, frag(1, (1, 2, 10), 0, 0, 10)], 5);
        assert_eq!(s.dispatch(), None);

        // The same fragments, agreeing, are a message.
        let (_c, mut s) = pair();
        s.handle(
            &h,
            vec![
                frag(2, (1, 2, 20), 1, 10, 10),
                frag(1, (1, 2, 20), 0, 0, 10),
            ],
            5,
        );
        assert_eq!(s.dispatch().unwrap().payload, vec![7; 20]);

        // A fragment run assembled behind a missing earlier sequence ignores late
        // retransmits of its tail fragments instead of leaving orphans in in_reliable.
        let (_c, mut s) = pair();
        s.handle(
            &h,
            vec![
                frag(2, (2, 2, 20), 0, 0, 10),
                frag(3, (2, 2, 20), 1, 10, 10),
            ],
            5,
        );
        s.handle(&h, vec![frag(3, (2, 2, 20), 1, 10, 10)], 6);
        let mut first = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
        first.seq = 1;
        first.payload = vec![1; 4];
        s.handle(&h, vec![first], 7);
        assert_eq!(s.dispatch().unwrap().payload, vec![1; 4]);
        assert_eq!(s.dispatch().unwrap().payload, vec![7; 20]);
        assert_eq!(s.holding(), 0);
    }

    #[test]
    fn a_peer_holding_too_much_is_dropped() {
        let h = Header {
            peer_id: 7,
            crc: false,
            sent_time: 5,
            challenge: 0x1234_5678,
        };
        let (_c, mut s) = pair();
        // Sequence 1 never comes, so everything after it waits: on two channels, more
        // than the limit in all.
        let each = 60_000;
        for i in 0..(HOLD_MAX / each + 2) as u32 {
            let mut c = Cmd::new(ct::RELIABLE, (i % 2) as u8, FLAG_RELIABLE);
            c.seq = 2 + i / 2;
            c.payload = vec![0; each];
            s.handle(&h, vec![c], 5);
        }
        assert_eq!(s.state, State::Disconnected);
        assert_eq!(s.holding(), 0);

        // A client in step can send many times the limit.
        let (mut client, mut server) = pair();
        let big = vec![3u8; 400_000];
        for i in 0..(3 * HOLD_MAX / big.len()) as i64 {
            client.send(0, &big, true, false);
            pump(&mut client, &mut server, 10 + i, |_| false);
            assert_eq!(server.dispatch().unwrap().payload.len(), big.len());
            pump(&mut server, &mut client, 10 + i, |_| false);
        }
        assert_eq!(server.state, State::Connected);
    }

    #[test]
    fn unreliable_and_unsequenced() {
        let (mut client, mut server) = pair();
        client.send(0, b"u1", false, false);
        client.send(0, b"u2", false, false);
        client.send(0, b"s1", false, true);
        pump(&mut client, &mut server, 10, |_| false);
        let got: Vec<Vec<u8>> = std::iter::from_fn(|| server.dispatch())
            .map(|d| d.payload)
            .collect();
        assert_eq!(got, [b"s1".to_vec(), b"u1".to_vec(), b"u2".to_vec()]);
        // A duplicate of an old unreliable is dropped.
        let mut c = Cmd::new(ct::UNRELIABLE, 0, 0);
        c.unrel_seq = 1;
        c.payload = b"dup".to_vec();
        let d = build(
            &Header {
                peer_id: 7,
                crc: false,
                sent_time: 0,
                challenge: 0x1234_5678,
            },
            &[c],
        );
        let (h, cmds) = parse(&d).unwrap();
        server.handle(&h, cmds, 11);
        assert_eq!(server.dispatch(), None);
    }

    /// Unsequenced group numbers can wrap: the window follows them past u32::MAX, a
    /// group seen once is dropped the second time, an old one is dropped.
    #[test]
    fn unsequenced_groups_wrap() {
        let (_, mut server) = pair();
        let mut t = 20;
        let mut send = |server: &mut Peer, g: u32| {
            let mut c = Cmd::new(ct::UNSEQUENCED, 0, 0);
            c.flags |= FLAG_UNSEQUENCED;
            c.group = g;
            c.payload = g.to_le_bytes().to_vec();
            let d = build(
                &Header {
                    peer_id: 7,
                    crc: false,
                    sent_time: 0,
                    challenge: 0x1234_5678,
                },
                &[c],
            );
            let (h, cmds) = parse(&d).unwrap();
            t += 1;
            server.handle(&h, cmds, t);
            std::iter::from_fn(|| server.dispatch()).count()
        };
        // Up to the top in jumps of less than half the number space.
        assert_eq!(send(&mut server, 0x7000_0000), 1);
        assert_eq!(send(&mut server, 0xE000_0000), 1);
        assert_eq!(send(&mut server, 0xA000_0000), 0, "behind is old");
        assert_eq!(send(&mut server, u32::MAX - 1), 1);
        assert_eq!(send(&mut server, u32::MAX - 1), 0, "a duplicate");
        assert_eq!(send(&mut server, 3), 1, "past the wrap");
        assert_eq!(send(&mut server, u32::MAX - 300), 0, "an old one");
        assert_eq!(send(&mut server, 4), 1);
    }

    #[test]
    fn silent_client_times_out_and_disconnect_is_seen() {
        let (mut client, mut server) = pair();
        let mut t = 10;
        while server.state == State::Connected && t < 60_000 {
            server.flush(t);
            t += 100;
        }
        assert_eq!(server.state, State::TimedOut);
        let (mut client2, mut server2) = pair();
        let dgs = server2.disconnect(5);
        assert_eq!(server2.state, State::Disconnected);
        for d in dgs {
            let (h, cmds) = parse(&d).unwrap();
            client2.handle(&h, cmds, 6);
        }
        assert_eq!(client2.state, State::Disconnected);
        let _ = &mut client;
    }

    #[test]
    fn mismatched_command_flags_are_rejected() {
        let h = Header {
            peer_id: 7,
            crc: false,
            sent_time: 5,
            challenge: 0x1234_5678,
        };
        let (_c, mut s) = pair();

        let mut bad_frag_unrel = frag(1, (1, 2, 20), 0, 0, 10);
        bad_frag_unrel.flags = 0;
        bad_frag_unrel.unrel_seq = 1;
        let mut bad_frag_unseq = frag(1, (1, 2, 20), 0, 0, 10);
        bad_frag_unseq.flags = FLAG_RELIABLE | FLAG_UNSEQUENCED;
        let mut bad_unrel = Cmd::new(ct::UNRELIABLE, 0, FLAG_RELIABLE);
        bad_unrel.seq = 1;
        bad_unrel.payload = b"bad".to_vec();

        s.handle(&h, vec![bad_frag_unrel, bad_frag_unseq, bad_unrel], 6);
        assert_eq!(s.dispatch(), None);
        assert_eq!(s.holding(), 0);
        assert!(s.acks.is_empty(), "mismatched flags must not be ACKed");

        let mut bad_ch = Cmd::new(ct::RELIABLE, 99, FLAG_RELIABLE);
        bad_ch.seq = 1;
        bad_ch.payload = b"oob".to_vec();
        s.handle(&h, vec![bad_ch], 7);
        assert_eq!(s.dispatch(), None);
        assert!(s.acks.is_empty(), "invalid channel must not be ACKed");
    }

    #[test]
    fn sequence_numbers_wrap_across_u32_max() {
        let h = Header {
            peer_id: 7,
            crc: false,
            sent_time: 10,
            challenge: 0x1234_5678,
        };
        let (_c, mut s) = pair();
        {
            let ch = s.channel(0).unwrap();
            ch.in_rel_seq = u32::MAX - 1;
            ch.in_unrel_seq = u32::MAX - 1;
            ch.unseq_done = u32::MAX - 1;
        }

        // Reliable across u32::MAX -> 0 -> 1 (out of order: 0 arrives before u32::MAX).
        let mut r0 = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
        r0.seq = 0;
        r0.payload = b"r0".to_vec();
        let mut rmax = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
        rmax.seq = u32::MAX;
        rmax.payload = b"rmax".to_vec();
        s.handle(&h, vec![r0, rmax], 11);
        assert_eq!(s.dispatch().unwrap().payload, b"rmax");
        assert_eq!(s.dispatch().unwrap().payload, b"r0");

        // Unreliable across u32::MAX -> 0 (out of order: 0 arrives before u32::MAX).
        let mut u0 = Cmd::new(ct::UNRELIABLE, 0, 0);
        u0.seq = 0;
        u0.unrel_seq = 0;
        u0.payload = b"u0".to_vec();
        let mut umax = Cmd::new(ct::UNRELIABLE, 0, 0);
        umax.seq = 0;
        umax.unrel_seq = u32::MAX;
        umax.payload = b"umax".to_vec();
        s.handle(&h, vec![u0, umax], 12);
        assert_eq!(s.dispatch().unwrap().payload, b"umax");
        assert_eq!(s.dispatch().unwrap().payload, b"u0");

        // Reliable-unsequenced across u32::MAX -> 0 -> 1.
        let mut ru0 = Cmd::new(
            ct::RELIABLE_UNSEQUENCED,
            0,
            FLAG_RELIABLE | FLAG_UNSEQUENCED,
        );
        ru0.seq = 0;
        ru0.payload = b"ru0".to_vec();
        let mut rumax = Cmd::new(
            ct::RELIABLE_UNSEQUENCED,
            0,
            FLAG_RELIABLE | FLAG_UNSEQUENCED,
        );
        rumax.seq = u32::MAX;
        rumax.payload = b"rumax".to_vec();
        s.handle(&h, vec![ru0, rumax], 13);
        assert_eq!(s.dispatch().unwrap().payload, b"ru0");
        assert_eq!(s.dispatch().unwrap().payload, b"rumax");
        assert_eq!(s.channel(0).unwrap().unseq_done, 0);
    }

    #[test]
    fn rtt_wraps_cleanly_past_u32_max_uptime() {
        let (mut client, mut server) = pair();
        let t_send = (1i64 << 32) - 10;
        let t_ack = t_send + 40; // wraps u32: sent_time = u32::MAX - 9, now as u32 = 30
        client.send(0, b"hi", true, false);
        let dgs = client.flush(t_send);
        let (h, cmds) = parse(&dgs[0]).unwrap();
        assert_eq!(h.sent_time, t_send as u32);
        server.handle(&h, cmds, t_send + 20);
        let ack_dgs = server.flush(t_send + 20);
        let (ah, acmds) = parse(&ack_dgs[0]).unwrap();
        client.handle(&ah, acmds, t_ack);
        // Initial RTT is 200; smoothing with sample 40 moves it down to 180 (not clamped up).
        assert!(client.rtt < 200, "expected RTT < 200, got {}", client.rtt);
    }

    #[test]
    fn encrypted_datagram_round_trip_and_hmac_check() {
        let enc_key = [0x11u8; 32];
        let hmac_key = [0x22u8; 32];
        let iv = [0x33u8; 16];
        let aes = Aes256::new(&enc_key);

        let mut c = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
        c.seq = 42;
        c.payload = b"hello encrypted enet".to_vec();
        let h = Header {
            peer_id: 9,
            crc: false,
            sent_time: 12345,
            challenge: 0xDEAD_BEEF,
        };
        let dg = build_encrypted(&h, std::slice::from_ref(&c), &aes, &hmac_key, &iv);
        assert_eq!(dg[2], ENCRYPTED_TYPE);
        assert_eq!(parse_encrypted(&dg, &aes, &hmac_key).unwrap(), (h, vec![c]));

        // Plain parse rejects type 1.
        assert!(parse(&dg).is_err());

        // Tampered header, IV, ciphertext, or HMAC all fail verification.
        for idx in [0, 3, 7, 25, dg.len() - 1] {
            let mut bad = dg.clone();
            bad[idx] ^= 1;
            assert!(parse_encrypted(&bad, &aes, &hmac_key).is_err());
        }
        assert!(parse_encrypted(&dg, &aes, &[0x99u8; 32]).is_err());
        assert!(parse_encrypted(&dg[..50], &aes, &hmac_key).is_err());
    }

    #[test]
    fn datagram_encryption_modes_10_and_11_transition_and_fragments() {
        let mut enc_key = [0u8; 32];
        for (i, b) in enc_key.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(13);
        }
        let hmac_key = [0x5Au8; 32];

        for random_seq in [false, true] {
            let (mut client, mut server) = pair();

            // Client queues Init at seq=1 before applying randomized sequence numbers,
            // matching EnetPeer's VerifyConnect handler.
            assert!(client.send(0, b"init-with-token", true, false));
            let init_dgs = client.flush(10);
            assert_eq!(init_dgs[0][2], 0, "Init goes out unencrypted");
            if random_seq {
                // Client applies randomized sequence numbers immediately after queuing Init,
                // while still sending unencrypted until the first ty==1 server datagram.
                client.enable_datagram_encryption(enc_key, hmac_key, true);
                client.datagram_crypto = None;
            }

            // Server receives unencrypted Init, then enables datagram encryption before
            // queuing InitResponse.
            let (h, cmds) = server.parse_datagram(&init_dgs[0]).unwrap();
            server.handle(&h, cmds, 11);
            assert_eq!(server.dispatch().unwrap().payload, b"init-with-token");
            server.enable_datagram_encryption(enc_key, hmac_key, random_seq);
            // Once datagram encryption is active, plaintext and CRC datagrams are rejected.
            assert!(server.parse_datagram(&init_dgs[0]).is_err());
            let plain_crc = build(
                &Header {
                    peer_id: server.peer_id,
                    crc: true,
                    sent_time: 12,
                    challenge: server.challenge,
                },
                &[],
            );
            assert!(server.parse_datagram(&plain_crc).is_err());
            assert!(server.send(0, b"init-response", true, false));

            let resp_dgs = server.flush(12);
            assert_eq!(resp_dgs.len(), 1);
            assert_eq!(resp_dgs[0][2], ENCRYPTED_TYPE, "InitResponse is encrypted");

            // Client switches to datagramEncryptedConnection on receiving ty==1.
            client.enable_datagram_encryption(enc_key, hmac_key, false);
            let (rh, rcmds) = client.parse_datagram(&resp_dgs[0]).unwrap();
            client.handle(&rh, rcmds, 13);
            assert_eq!(client.dispatch().unwrap().payload, b"init-response");

            // Exchange fragmented reliable + unreliable messages both ways under encryption.
            let big: Vec<u8> = (0..4000u32).map(|i| (i % 251) as u8).collect();
            assert!(client.send(0, &big, true, false));
            assert!(client.send(1, b"unrel-msg", false, false));
            let c_dgs = client.flush(20);
            assert!(c_dgs.len() >= 4);
            for dg in c_dgs {
                assert_eq!(dg[2], ENCRYPTED_TYPE);
                assert!(dg.len() <= 1200, "encrypted datagram {} > MTU", dg.len());
                let (dh, dcmds) = server.parse_datagram(&dg).unwrap();
                server.handle(&dh, dcmds, 21);
            }
            let mut got = Vec::new();
            while let Some(d) = server.dispatch() {
                got.push(d.payload);
            }
            assert!(got.contains(&big));
            assert!(got.contains(&b"unrel-msg".to_vec()));
        }
    }
}
