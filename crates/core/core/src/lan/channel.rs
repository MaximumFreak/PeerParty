//! Channels: keyed by (peer, socket name) and open once both sides agree, with what is
//! held until then, and the inbox of received packets waiting for the game.

use super::*;
use std::borrow::Borrow;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::hash::{Hash, Hasher};

mod ops;
mod state;

pub use ops::SendOpts;
pub(in crate::lan) use state::{ChanDataOutcome, IncomingChanData};

/// A `(T, String)` map key looked up as `(T, &str)` (`by`): channels and inbox queues
/// are found once a packet, and a lookup that built the `String` allocated each time.
pub(super) trait StrKey<T> {
    fn parts(&self) -> (T, &str);
}

impl<T: Copy> StrKey<T> for (T, String) {
    fn parts(&self) -> (T, &str) {
        (self.0, &self.1)
    }
}

impl<T: Copy> StrKey<T> for (T, Arc<str>) {
    fn parts(&self) -> (T, &str) {
        (self.0, &self.1)
    }
}

impl<T: Copy> StrKey<T> for (T, &str) {
    fn parts(&self) -> (T, &str) {
        (self.0, self.1)
    }
}

impl<'a, T: Copy + 'a> Borrow<dyn StrKey<T> + 'a> for (T, String) {
    fn borrow(&self) -> &(dyn StrKey<T> + 'a) {
        self
    }
}

impl<'a, T: Copy + 'a> Borrow<dyn StrKey<T> + 'a> for (T, Arc<str>) {
    fn borrow(&self) -> &(dyn StrKey<T> + 'a) {
        self
    }
}

// Hashes as `(T, String)` does: a `String` hashes as its `str`.
impl<T: Hash> Hash for dyn StrKey<T> + '_ {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.parts().hash(h);
    }
}

impl<T: PartialEq> PartialEq for dyn StrKey<T> + '_ {
    fn eq(&self, o: &Self) -> bool {
        self.parts() == o.parts()
    }
}

impl<T: Eq> Eq for dyn StrKey<T> + '_ {}

/// `(t, s)` as a key of a `(T, String)` map.
pub(super) fn by<'a, T: Copy + 'a>(k: &'a (T, &'a str)) -> &'a (dyn StrKey<T> + 'a) {
    k
}

/// Emptied inbox queues kept for their socket's next packet, at most: a queue made and
/// dropped for every packet cost two allocations each time, and without a bound a
/// stranger naming new sockets would leave empty queues behind for good.
pub(super) const KEPT_EMPTY_QUEUES: usize = 64;

/// Received packets kept for the game at most: a game that stops reading, or a socket
/// nobody reads, would otherwise grow the inbox without limit. The oldest go first.
pub(super) const INBOX_MAX_PACKETS: usize = 65_536;
/// How long what a peer sent on a channel before closing it stays readable.
pub(super) const CLOSED_KEEP: Duration = Duration::from_secs(30);
pub(super) const INBOX_MAX_BYTES: usize = 64 << 20;
/// What one public player's packets may take of the inbox: past it, its new ones are
/// dropped, so a stranger sending faster than the game reads can't push friends'
/// packets out (the inbox drops its oldest when full, whoever sent them).
pub(super) const PUBLIC_INBOX_PACKETS: usize = 8192;
pub(super) const PUBLIC_INBOX_BYTES: usize = 8 << 20;
/// Packets held per channel for a peer that hasn't agreed yet, at most; past that a send
/// is dropped (and says so).
pub(super) const DELAYED_MAX_PACKETS: usize = 4096;
pub(super) const DELAYED_MAX_BYTES: usize = 16 << 20;
/// Lifecycle state of a peer channel on a socket.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChanState {
    /// We asked; waiting for the peer.
    Pending,
    /// The peer asked; waiting for the game.
    Requested,
    /// Both sides agreed and data may flow.
    Open,
}

pub(super) struct Chan {
    pub(super) state: ChanState,
    /// Interned socket name shared with queued [`Packet`]s and [`Inbox`] keys.
    pub(super) socket: Arc<str>,
    pub(super) delayed: Vec<(u8, bool, Vec<u8>)>,
    pub(super) delayed_bytes: usize,
    /// What went each way since the last traffic report, and when last (`ChanTraffic`).
    pub(super) traffic: ChanTraffic,
}

impl Chan {
    pub(super) fn new(state: ChanState, socket: impl Into<Arc<str>>) -> Chan {
        Chan {
            state,
            socket: socket.into(),
            delayed: Vec::new(),
            delayed_bytes: 0,
            traffic: ChanTraffic::default(),
        }
    }

    /// Holds a packet until the channel opens; false when the hold is full.
    pub(super) fn hold(
        &mut self,
        channel: u8,
        reliable: bool,
        data: &[u8],
        max_n: usize,
        max_bytes: usize,
    ) -> bool {
        if self.delayed.len() >= max_n || self.delayed_bytes.saturating_add(data.len()) > max_bytes
        {
            return false;
        }
        self.delayed_bytes += data.len();
        self.delayed.push((channel, reliable, data.to_vec()));
        true
    }

    pub(super) fn take_delayed(&mut self) -> Vec<(u8, bool, Vec<u8>)> {
        self.delayed_bytes = 0;
        std::mem::take(&mut self.delayed)
    }
}

/// How often the engine logs what went over its channels (`State::traffic_report`).
pub(super) const TRAFFIC_EVERY: Duration = Duration::from_secs(30);

/// What went over one channel since the last traffic report: packets and bytes the game
/// sent, packets and bytes that came from the peer, packets the game read, and when
/// each last happened (those aren't reset by a report).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChanTraffic {
    pub sent: u64,
    pub sent_bytes: u64,
    pub got: u64,
    pub got_bytes: u64,
    pub read: u64,
    pub last_sent: Option<Instant>,
    pub last_got: Option<Instant>,
    pub last_read: Option<Instant>,
}

impl ChanTraffic {
    fn note_sent(&mut self, bytes: usize) {
        self.sent += 1;
        self.sent_bytes += bytes as u64;
        self.last_sent = Some(Instant::now());
    }

    fn note_got_at(&mut self, bytes: usize, now: Instant) {
        self.got += 1;
        self.got_bytes += bytes as u64;
        self.last_got = Some(now);
    }

    fn note_read_at(&mut self, count: u64, now: Instant) {
        self.read += count;
        self.last_read = Some(now);
    }

    /// Whether anything went either way since the last report.
    pub fn any(&self) -> bool {
        self.sent + self.got + self.read > 0
    }

    /// The counts start again (a report went out); the times stay.
    fn reset(&mut self) {
        *self = ChanTraffic {
            last_sent: self.last_sent,
            last_got: self.last_got,
            last_read: self.last_read,
            ..ChanTraffic::default()
        };
    }

    /// "sent 120 (4.1 KB), got 118 (3.9 KB, the last 15 ms ago), read 118 (the last 15
    /// ms ago)" as of `now`.
    pub fn describe(&self, now: Instant) -> String {
        let ago = |t: Option<Instant>| {
            t.map_or_else(
                || "never".to_string(),
                |t| format!("{} ago", ago(now.saturating_duration_since(t))),
            )
        };
        format!(
            "sent {} ({}, the last {}), got {} ({}, the last {}), read {} (the last {})",
            self.sent,
            size_text(self.sent_bytes),
            ago(self.last_sent),
            self.got,
            size_text(self.got_bytes),
            ago(self.last_got),
            self.read,
            ago(self.last_read)
        )
    }
}

/// A span for the log: "15 ms", "2.4 s", "3 min".
pub(super) fn ago(d: Duration) -> String {
    match d.as_millis() {
        ms @ 0..10_000 => format!("{ms} ms"),
        ms @ 10_000..180_000 => format!("{:.1} s", ms as f64 / 1000.0),
        ms => format!("{} min", ms / 60_000),
    }
}

/// A byte count for the log: "512 B", "4.1 KB", "2.3 MB".
pub(super) fn size_text(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// Received channel data waiting for the game, bounded (see INBOX_MAX_PACKETS).
///
/// One queue per socket and channel, each packet numbered as it arrives: a read takes
/// the oldest packet of the queues it wants, and the inbox's oldest goes first when it
/// is full, both in a step per queue. One shared queue made every read walk past the
/// packets of channels nobody reads (L-38).
pub(super) type ChanQueueMap = HashMap<(u8, Arc<str>), VecDeque<(u64, Packet)>>;

#[derive(Default)]
pub(super) struct Inbox {
    /// By (channel, socket); emptied ones may stay (`KEPT_EMPTY_QUEUES`).
    pub(super) queues: ChanQueueMap,
    pub(super) next: u64,
    pub(super) len: usize,
    pub(super) bytes: usize,
    /// Packets and bytes in `q` by sender.
    pub(super) per_peer: HashMap<PeerId, (usize, usize)>,
    /// Packets dropped to make room, ever.
    pub(super) dropped: u64,
    /// Public players' packets dropped for going past their share, ever.
    pub(super) over_share: u64,
    /// Threads in `Lan::wait_for_packet`, woken (`arrived`, with the state lock) by a
    /// push; with none, a push signals nothing.
    pub(super) waiting: usize,
    pub(super) arrived: Arc<Condvar>,
    /// Reusable scratch buffers for `take_batch_where` (always cleared on return).
    scratch_keys: Vec<(u8, Arc<str>)>,
    scratch_heap: BinaryHeap<Reverse<(u64, usize)>>,
}

impl Inbox {
    pub(super) fn push(&mut self, p: Packet) {
        self.push_capped(p, INBOX_MAX_PACKETS, INBOX_MAX_BYTES);
    }

    /// Pushes `p` without signalling `arrived` (caller signals once per batch).
    pub(super) fn push_quiet(&mut self, p: Packet) {
        self.push_capped_inner(p, INBOX_MAX_PACKETS, INBOX_MAX_BYTES, false);
    }

    /// Whether a public player has room for another packet of `data_len` bytes within
    /// its inbox share.
    pub(super) fn stranger_fits(&self, peer: PeerId, data_len: usize) -> bool {
        let (n, bytes) = self.per_peer.get(&peer).copied().unwrap_or_default();
        !(n + 1 > PUBLIC_INBOX_PACKETS || (n > 0 && bytes + data_len > PUBLIC_INBOX_BYTES))
    }

    /// A public player's packet: dropped if its packets already hold their share.
    pub(super) fn push_stranger(&mut self, p: Packet) {
        self.push_shared(p, PUBLIC_INBOX_PACKETS, PUBLIC_INBOX_BYTES);
    }

    pub(super) fn push_shared(&mut self, p: Packet, max_n: usize, max_bytes: usize) {
        let (n, bytes) = self.per_peer.get(&p.peer).copied().unwrap_or_default();
        if n + 1 > max_n || (n > 0 && bytes + p.data.len() > max_bytes) {
            self.over_share += 1;
            return;
        }
        self.push(p);
    }

    pub(super) fn push_capped(&mut self, p: Packet, max_n: usize, max_bytes: usize) {
        self.push_capped_inner(p, max_n, max_bytes, true);
    }

    fn push_capped_inner(&mut self, p: Packet, max_n: usize, max_bytes: usize, notify: bool) {
        self.bytes += p.data.len();
        self.len += 1;
        let e = self.per_peer.entry(p.peer).or_default();
        e.0 += 1;
        e.1 += p.data.len();
        let n = self.next;
        self.next += 1;
        if let Some(q) = self.queues.get_mut(by(&(p.channel, p.socket.as_ref()))) {
            q.push_back((n, p));
        } else {
            self.queues
                .insert((p.channel, Arc::clone(&p.socket)), VecDeque::from([(n, p)]));
        }
        if notify && self.waiting > 0 {
            self.arrived.notify_all();
        }
        while self.len > max_n || (self.bytes > max_bytes && self.len > 1) {
            let Some(old) = self.take(None, |_| true) else {
                break;
            };
            self.dropped += 1;
            drop(old);
        }
    }

    /// The queue holding the oldest packet on a socket `want` accepts (and `channel`,
    /// if given).
    pub(super) fn oldest(
        &self,
        channel: Option<u8>,
        want: impl Fn(&str) -> bool,
    ) -> Option<&VecDeque<(u64, Packet)>> {
        if self.len == 0 {
            return None;
        }
        self.queues
            .iter()
            .filter(|((ch, socket), q)| {
                !q.is_empty() && channel.is_none_or(|c| c == *ch) && want(socket)
            })
            .min_by_key(|(_, q)| q.front().map(|(n, _)| *n))
            .map(|(_, q)| q)
    }

    /// The size of the packet `take` would hand out.
    pub(super) fn peek_len(
        &self,
        channel: Option<u8>,
        want: impl Fn(&str) -> bool,
    ) -> Option<usize> {
        self.oldest(channel, want)?
            .front()
            .map(|(_, p)| p.data.len())
    }

    /// The oldest packet on a `(channel, socket)` pair `want` accepts.
    pub(super) fn take_where(&mut self, want: impl Fn(u8, &str) -> bool) -> Option<Packet> {
        if self.len == 0 {
            return None;
        }
        if self.queues.len() == 1 {
            let ((ch, socket), q) = self.queues.iter_mut().next()?;
            if q.is_empty() || !want(*ch, socket) {
                return None;
            }
            let (_, p) = q.pop_front()?;
            self.forget(&p);
            return Some(p);
        }
        let many = self.queues.len() > KEPT_EMPTY_QUEUES;
        let (k, q) = self
            .queues
            .iter_mut()
            .filter(|((ch, socket), q)| !q.is_empty() && want(*ch, socket))
            .min_by_key(|(_, q)| q.front().map(|(n, _)| *n))?;
        let (_, p) = q.pop_front()?;
        if q.is_empty() && many {
            let k = k.clone();
            self.queues.remove(&k);
        }
        self.forget(&p);
        Some(p)
    }

    /// The oldest packet on a socket `want` accepts (and `channel`, if given).
    pub(super) fn take(
        &mut self,
        channel: Option<u8>,
        want: impl Fn(&str) -> bool,
    ) -> Option<Packet> {
        self.take_where(|ch, socket| channel.is_none_or(|c| c == ch) && want(socket))
    }

    /// Drains up to `limit` packets on `(channel, socket)` pairs `want` accepts into `out`
    /// in arrival order. Fast-paths the common case where only one matching queue is non-empty,
    /// and uses an indexed min-heap when multiple queues match to avoid O(limit * Q) rescans.
    pub(super) fn take_batch_where(
        &mut self,
        limit: usize,
        want: impl Fn(u8, &str) -> bool,
        out: &mut Vec<Packet>,
    ) -> usize {
        if self.len == 0 || limit == 0 {
            return 0;
        }
        let start = out.len();
        if self.queues.len() == 1 {
            if let Some(((ch, socket), q)) = self.queues.iter_mut().next() {
                if q.is_empty() || !want(*ch, socket) {
                    return 0;
                }
                let take_n = limit.min(q.len());
                out.reserve(take_n);
                for _ in 0..take_n {
                    let Some((_, p)) = q.pop_front() else {
                        break;
                    };
                    out.push(p);
                }
            }
            let drained = out.len() - start;
            if let Some(slice) = out.get(start..) {
                for p in slice {
                    self.forget(p);
                }
            }
            return drained;
        }
        let mut sole: Option<(u8, Arc<str>)> = None;
        let mut sole_seq = 0u64;
        let mut keys = std::mem::take(&mut self.scratch_keys);
        let mut heap = std::mem::take(&mut self.scratch_heap);
        keys.clear();
        heap.clear();
        let mut total_avail = 0usize;
        for ((ch, socket), q) in &self.queues {
            let Some((n, _)) = q.front() else {
                continue;
            };
            if !want(*ch, socket) {
                continue;
            }
            total_avail += q.len();
            if heap.is_empty() {
                if let Some(first) = sole.take() {
                    keys.push(first);
                    keys.push((*ch, Arc::clone(socket)));
                    heap.push(Reverse((sole_seq, 0)));
                    heap.push(Reverse((*n, 1)));
                } else {
                    sole = Some((*ch, Arc::clone(socket)));
                    sole_seq = *n;
                }
            } else {
                let idx = keys.len();
                keys.push((*ch, Arc::clone(socket)));
                heap.push(Reverse((*n, idx)));
            }
        }
        if let Some(key) = sole {
            let many = self.queues.len() > KEPT_EMPTY_QUEUES;
            let mut emptied = false;
            if let Some(q) = self.queues.get_mut(&key) {
                let take_n = limit.min(q.len());
                out.reserve(take_n);
                for _ in 0..take_n {
                    let Some((_, p)) = q.pop_front() else {
                        break;
                    };
                    out.push(p);
                }
                emptied = q.is_empty();
            }
            if emptied && many {
                self.queues.remove(&key);
            }
        } else if !heap.is_empty() {
            out.reserve(limit.min(total_avail));
            while out.len() - start < limit {
                let Some(Reverse((_, idx))) = heap.pop() else {
                    break;
                };
                let Some(key) = keys.get(idx) else {
                    continue;
                };
                let mut next_seq = None;
                let mut emptied = false;
                if let Some(q) = self.queues.get_mut(key) {
                    if let Some((_, p)) = q.pop_front() {
                        out.push(p);
                    }
                    if let Some((n, _)) = q.front() {
                        next_seq = Some(*n);
                    } else {
                        emptied = true;
                    }
                }
                if let Some(n) = next_seq {
                    heap.push(Reverse((n, idx)));
                } else if emptied && self.queues.len() > KEPT_EMPTY_QUEUES {
                    self.queues.remove(key);
                }
            }
        }
        keys.clear();
        heap.clear();
        self.scratch_keys = keys;
        self.scratch_heap = heap;
        let drained = out.len() - start;
        if let Some(slice) = out.get(start..) {
            for p in slice {
                self.forget(p);
            }
        }
        drained
    }

    /// Drains up to `limit` packets on sockets `want` accepts into `out` in arrival order.
    #[cfg(test)]
    pub(super) fn take_batch(
        &mut self,
        channel: Option<u8>,
        limit: usize,
        want: impl Fn(&str) -> bool,
        out: &mut Vec<Packet>,
    ) -> usize {
        self.take_batch_where(
            limit,
            |ch, socket| channel.is_none_or(|c| c == ch) && want(socket),
            out,
        )
    }

    /// Whether `peer` currently has any unread packet queued on `socket`.
    ///
    /// Checks `per_peer` first so peers with zero unread packets return `false` in O(1)
    /// without scanning every queue.
    pub(super) fn has_unread_from(&self, peer: PeerId, socket: &str) -> bool {
        if !self.per_peer.get(&peer).is_some_and(|&(n, _)| n > 0) {
            return false;
        }
        self.queues
            .iter()
            .any(|((_, sock), q)| sock.as_ref() == socket && q.iter().any(|(_, p)| p.peer == peer))
    }

    /// Drops queued packets from `peer` on `socket`.
    ///
    /// Checks `per_peer` first so peers with zero unread packets return in O(1) without
    /// scanning every queue.
    pub(super) fn drop_from_peer_socket(&mut self, peer: PeerId, socket: &str) {
        if !self.per_peer.get(&peer).is_some_and(|&(n, _)| n > 0) {
            return;
        }
        self.retain(|p| !(p.peer == peer && p.socket.as_ref() == socket));
    }

    /// Takes a packet that left the inbox off the counts.
    pub(super) fn forget(&mut self, p: &Packet) {
        self.len -= 1;
        self.bytes -= p.data.len();
        if let Some(e) = self.per_peer.get_mut(&p.peer) {
            e.0 -= 1;
            e.1 -= p.data.len();
            if e.0 == 0 {
                self.per_peer.remove(&p.peer);
            }
        }
    }

    pub(super) fn retain(&mut self, mut f: impl FnMut(&Packet) -> bool) {
        let Self {
            queues,
            len,
            bytes,
            per_peer,
            ..
        } = self;
        for q in queues.values_mut() {
            q.retain(|(_, p)| {
                let keep = f(p);
                if !keep {
                    *len -= 1;
                    *bytes -= p.data.len();
                    if let Some(e) = per_peer.get_mut(&p.peer) {
                        e.0 -= 1;
                        e.1 -= p.data.len();
                        if e.0 == 0 {
                            per_peer.remove(&p.peer);
                        }
                    }
                }
                keep
            });
        }
        queues.retain(|_, q| !q.is_empty());
    }

    /// Every packet, oldest first (tests).
    #[cfg(test)]
    pub(super) fn iter(&self) -> impl Iterator<Item = &Packet> {
        let mut all: Vec<&(u64, Packet)> = self.queues.values().flatten().collect();
        all.sort_by_key(|(n, _)| *n);
        all.into_iter().map(|(_, p)| p)
    }
}
