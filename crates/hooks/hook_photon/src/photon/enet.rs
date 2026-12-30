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

use crate::util::crypto::{Aes, random_bytes};

mod wire;
pub use wire::{CONTROL, Cmd, Header, build, build_encrypted, parse, parse_encrypted};
use wire::{
    ENCRYPTED_HEADER, ENCRYPTED_TYPE, FLAG_RELIABLE, FLAG_UNSEQUENCED, HEADER, HMAC_LEN, IV_LEN,
    MAX_CMDS,
};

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
    aes: Aes,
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
    channels: BTreeMap<u8, Channel>,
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
            channels: BTreeMap::new(),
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
        let cost = len.saturating_add(CMD_COST);
        self.held = self.held.saturating_add(cost);
        if self.held > HOLD_MAX {
            self.held = self.holding().saturating_add(cost);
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
        if let Some(head) = connect.payload.get(..12)
            && let (Some(&m0), Some(&m1), Some(&c)) = (head.get(2), head.get(3), head.get(11))
        {
            mtu = u16::from_be_bytes([m0, m1]) as usize;
            channels = c.max(1);
        }
        let mut p = Peer::blank(peer_id, hdr.challenge, mtu, channels, now);
        p.crc = hdr.crc;
        let mut v = Cmd::new(ct::VERIFY_CONNECT, CONTROL, FLAG_RELIABLE);
        v.payload = vec![0; 32];
        if let Some(head) = v.payload.get_mut(..2) {
            head.copy_from_slice(&peer_id.to_be_bytes());
        }
        p.queue_reliable(v);
        Some(p)
    }

    /// Client side (tests and probes): queues Connect like the Photon client does.
    pub fn connect(challenge: u32, channel_count: u8, now: i64) -> Peer {
        let mut p = Peer::blank(-1, challenge, 1200, channel_count, now);
        p.is_client = true;
        let mut c = Cmd::new(ct::CONNECT, CONTROL, FLAG_RELIABLE);
        // The constants every Photon client sends (Luxon `send_connect`).
        let mut pl = [0u8; 32];
        if let Some(slot) = pl.get_mut(2..4) {
            slot.copy_from_slice(&1200u16.to_be_bytes());
        }
        for (idx, val) in [
            (6, 128),
            (11, channel_count),
            (22, 19),
            (23, 136),
            (27, 2),
            (31, 2),
        ] {
            if let Some(slot) = pl.get_mut(idx) {
                *slot = val;
            }
        }
        c.payload = pl.to_vec();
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

    #[cfg(test)]
    pub fn has_pending_reliable(&self) -> bool {
        !self.sent.is_empty() || self.channels.values().any(|ch| !ch.out_reliable.is_empty())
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
            aes: Aes::new(&enc_key),
            hmac_key,
        });
        if randomize_seq {
            for ch_num in (0..self.channel_count).chain(std::iter::once(CONTROL)) {
                let idx = if ch_num == CONTROL {
                    self.channel_count as usize
                } else {
                    ch_num as usize
                };
                let num = enc_key.get(idx % enc_key.len()).copied().unwrap_or(0) as u32;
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
        } else if data.get(2) == Some(&ENCRYPTED_TYPE) {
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
            if let (Some(dst), Some(src)) = (iv.get_mut(..n), r.get(..n)) {
                dst.copy_from_slice(src);
            }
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
            c.payload = payload.get(off..end).unwrap_or_default().to_vec();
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
        for c in &cmds {
            if c.ty == ct::ACK || c.ty == ct::ACK_UNSEQUENCED {
                self.on_ack(c, now);
            }
        }
        for c in cmds {
            if c.ty == ct::ACK || c.ty == ct::ACK_UNSEQUENCED {
                continue;
            }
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
                if self.is_client
                    && self.state == State::Connecting
                    && let Some(&[b0, b1]) = c.payload.first_chunk::<2>()
                {
                    self.peer_id = i16::from_be_bytes([b0, b1]);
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
                if self.state != State::Connected || !self.room_for(c.payload.len()) {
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
            let bit = 1u32 << (idx % 32);
            if ahead >= 128 {
                self.in_group = g - idx;
                self.group_window = [0; 4];
            } else if self
                .group_window
                .get((idx / 32) as usize)
                .is_some_and(|w| w & bit != 0)
            {
                return false;
            }
            if let Some(word) = self.group_window.get_mut((idx / 32) as usize) {
                *word |= bit;
            }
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
            if !seq_in_window(c.seq, ch.unseq_done) {
                return false;
            }
            if c.seq == ch.unseq_done.wrapping_add(1) {
                if ch.unseq_seen.contains(&c.seq) {
                    return false;
                }
                ch.unseq_done = ch.unseq_done.wrapping_add(1);
            } else if !ch.unseq_seen.insert(c.seq) {
                return false;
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
        match ch.in_unreliable.entry(c.unrel_seq) {
            std::collections::btree_map::Entry::Occupied(_) => false,
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(c);
                true
            }
        }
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
            if let Some(dst) = full.get_mut(off..off + f.payload.len()) {
                dst.copy_from_slice(&f.payload);
            }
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
        for (&k, ch) in &mut self.channels {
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
            if let std::collections::btree_map::Entry::Occupied(e) = ch.in_reliable.entry(next) {
                if e.get().ty == ct::FRAGMENT {
                    continue;
                }
                let c = e.remove();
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
        while let Some(s) = self.sent.get(i) {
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
        fn drain_channel(ch: &mut Channel, queue: &mut Vec<(Cmd, Option<Sent>)>) {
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
        // Control channel first, then data channels in ascending order.
        if let Some(ch) = self.channels.get_mut(&CONTROL) {
            drain_channel(ch, &mut queue);
        }
        for (&ch_id, ch) in &mut self.channels {
            if ch_id == CONTROL {
                continue;
            }
            drain_channel(ch, &mut queue);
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
mod tests;
