//! A reliable, ordered byte stream over the tunnel's datagrams: the mesh's TCP connection
//! rides on it. Numbered segments, cumulative acknowledgements with a 64-segment
//! selective bitmap, retransmission on a timer (RFC 6298's estimate) or when later
//! segments are acknowledged first, and a congestion window that halves on loss.
//! Time comes from the caller, so all of it is tested without a network.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bytes in one segment: with the headers, a packet stays under 1200 bytes.
pub const MAX_SEG: usize = 1100;
/// The biggest segment we take. Ours are MAX_SEG; a peer may hold RECV_WINDOW segments
/// ahead of a gap it never fills, so their size is what bounds that memory (4 MiB at
/// this size, where 64 KiB segments would be 128 MiB a session).
pub const MAX_SEG_IN: usize = 2048;
/// Bytes the sender queues before the writer is told to wait.
pub const MAX_QUEUED: usize = 4 << 20;
const MAX_IN_FLIGHT: usize = 1024;
/// Segments the receiver holds ahead of a gap.
const RECV_WINDOW: u32 = 2048;
/// Reusable out-of-order RX buffers kept per stream.
const RX_POOL_CAP: usize = 64;
const MIN_RTO: Duration = Duration::from_millis(150);
const MAX_RTO: Duration = Duration::from_secs(4);
const INITIAL_RTO: Duration = Duration::from_millis(500);
const INITIAL_CWND: f64 = 16.0;

struct Sent {
    data: Vec<u8>,
    at: Instant,
    tries: u32,
    /// Marked lost by fast retransmit: due on the next poll.
    fast: bool,
}

/// One segment or acknowledgement to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    /// Reliable stream data segment.
    Seg {
        /// Sequence number of this segment.
        seq: u32,
        /// Segment payload bytes.
        data: Arc<[u8]>,
    },
    /// Cumulative and selective acknowledgement.
    Ack {
        /// Next expected in-order sequence number.
        next: u32,
        /// 64-bit selective acknowledgement bitmap starting at `next + 1`.
        sack: u64,
    },
}

/// Lightweight poll output referencing in-flight segment buffers without cloning or allocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxItem {
    /// Reference to an in-flight segment buffer by sequence number.
    Seg {
        /// Sequence number of the segment to transmit.
        seq: u32,
    },
    /// Cumulative and selective acknowledgement.
    Ack {
        /// Next expected in-order sequence number.
        next: u32,
        /// 64-bit selective acknowledgement bitmap starting at `next + 1`.
        sack: u64,
    },
}

/// Reliable, ordered byte-stream state machine layered over tunnel datagrams.
pub struct Stream {
    queued: VecDeque<u8>,
    next_seq: u32,
    /// Sequence-indexed ring of in-flight segments (`tx_ring[i]` = `tx_base + i`).
    /// Leading `None` entries are always trimmed so `tx_ring.front()` is `Some(_)` when non-empty.
    tx_ring: VecDeque<Option<Sent>>,
    tx_base: u32,
    in_flight_count: usize,
    fast_count: usize,
    /// Recycled fixed-capacity TX segment buffers returned on acknowledgement.
    tx_pool: Vec<Vec<u8>>,
    cwnd: f64,
    ssthresh: f64,
    srtt: Option<Duration>,
    rttvar: Duration,
    rto: Duration,
    /// Earliest retransmit deadline across in-flight segments in `tx_ring`.
    /// Always `Some(_)` when `tx_ring` is non-empty and never later than any segment's
    /// true deadline so retransmits are never delayed.
    next_rto: Option<Instant>,
    /// No more halving until this sequence is acknowledged (one cut per loss event).
    recovery: Option<u32>,
    expected: u32,
    /// Sequence-indexed ring of out-of-order RX segments (`ahead[i]` = `ahead_base + i`).
    /// Leading `None` entries are always trimmed so `ahead.front()` is `Some(_)` when non-empty.
    ahead: VecDeque<Option<Vec<u8>>>,
    ahead_base: u32,
    ahead_count: usize,
    /// Recycled out-of-order RX segment buffers returned once gaps fill.
    rx_pool: Vec<Vec<u8>>,
    ack_due: bool,
    /// Segments sent again: a measure of the path's loss.
    pub resent: u64,
}

impl Default for Stream {
    fn default() -> Self {
        Stream {
            queued: VecDeque::new(),
            next_seq: 0,
            tx_ring: VecDeque::new(),
            tx_base: 0,
            in_flight_count: 0,
            fast_count: 0,
            tx_pool: Vec::new(),
            cwnd: INITIAL_CWND,
            ssthresh: f64::INFINITY,
            srtt: None,
            rttvar: Duration::ZERO,
            rto: INITIAL_RTO,
            next_rto: None,
            recovery: None,
            expected: 0,
            ahead: VecDeque::new(),
            ahead_base: 0,
            ahead_count: 0,
            rx_pool: Vec::new(),
            ack_due: false,
            resent: 0,
        }
    }
}

impl Stream {
    /// Appends `data` to the outbound stream send queue.
    pub fn write(&mut self, data: &[u8]) {
        self.queued.extend(data);
    }

    /// Bytes waiting to be sent or acknowledged.
    pub fn backlog(&self) -> usize {
        self.queued.len() + self.in_flight_count * MAX_SEG
    }

    /// Whether `poll` has segments to send now (written data the window may take, or a
    /// resend the acknowledgements asked for), not just an acknowledgement.
    pub fn wants_send(&self) -> bool {
        !self.queued.is_empty() || self.fast_count > 0
    }

    /// Returns `true` when no bytes are queued or awaiting acknowledgement.
    pub fn idle(&self) -> bool {
        self.queued.is_empty() && self.in_flight_count == 0
    }

    /// Returns the current smoothed round-trip time estimate, if any.
    pub fn rtt(&self) -> Option<Duration> {
        self.srtt
    }

    /// Borrows the payload bytes of an in-flight segment emitted by `poll_into`.
    pub fn segment_data(&self, seq: u32) -> Option<&[u8]> {
        let off = seq.wrapping_sub(self.tx_base) as usize;
        self.tx_ring
            .get(off)
            .and_then(Option::as_ref)
            .map(|s| s.data.as_slice())
    }

    fn trim_tx_front(&mut self) {
        while matches!(self.tx_ring.front(), Some(None)) {
            self.tx_ring.pop_front();
            self.tx_base = self.tx_base.wrapping_add(1);
        }
        if self.tx_ring.is_empty() {
            self.tx_base = self.next_seq;
        }
    }

    fn trim_ahead_front(&mut self) {
        while matches!(self.ahead.front(), Some(None)) {
            self.ahead.pop_front();
            self.ahead_base = self.ahead_base.wrapping_add(1);
        }
    }

    fn recycle_tx_buf(tx_pool: &mut Vec<Vec<u8>>, mut buf: Vec<u8>) {
        if tx_pool.len() < MAX_IN_FLIGHT
            && buf.capacity() >= MAX_SEG
            && buf.capacity() <= MAX_SEG * 2
        {
            buf.clear();
            tx_pool.push(buf);
        }
    }

    fn segment_deadline(at: Instant, tries: u32, rto: Duration) -> Instant {
        at + rto * (1u32 << tries.min(4))
    }

    fn note_rto(&mut self, deadline: Instant) {
        self.next_rto = Some(self.next_rto.map_or(deadline, |cur| cur.min(deadline)));
    }

    /// Populates `out` with what to send now (clearing `out` first): an acknowledgement
    /// if one is due, retransmissions whose timer ran out, and new segments while the
    /// window has room. Segment bytes stay in `tx_ring` and are borrowed via
    /// [`Self::segment_data`] with zero per-segment heap allocations in steady state.
    pub fn poll_into(&mut self, now: Instant, out: &mut Vec<TxItem>) {
        out.clear();
        if self.ack_due {
            self.ack_due = false;
            out.push(self.ack_item());
        }
        let mut timed_out = false;
        if self.fast_count > 0 || self.next_rto.is_some_and(|t| now >= t) {
            let mut min_next: Option<Instant> = None;
            let base = self.tx_base;
            let rto = self.rto;
            for (off, slot) in self.tx_ring.iter_mut().enumerate() {
                let Some(s) = slot.as_mut() else { continue };
                let seq = base.wrapping_add(off as u32);
                let seg_rto = rto * (1u32 << s.tries.min(4));
                if s.fast {
                    // Lost by the selective acknowledgements: resend now, once.
                    s.fast = false;
                    self.fast_count -= 1;
                    s.at = now;
                    s.tries += 1;
                    self.resent += 1;
                    out.push(TxItem::Seg { seq });
                } else if now.duration_since(s.at) >= seg_rto {
                    s.at = now;
                    s.tries += 1;
                    self.resent += 1;
                    timed_out = true;
                    out.push(TxItem::Seg { seq });
                }
                let deadline = Self::segment_deadline(s.at, s.tries, rto);
                min_next = Some(min_next.map_or(deadline, |cur| cur.min(deadline)));
            }
            self.next_rto = min_next;
        }
        if timed_out {
            self.ssthresh = (self.cwnd / 2.0).max(4.0);
            self.cwnd = self.ssthresh;
            self.recovery = Some(self.next_seq);
        }
        while !self.queued.is_empty()
            && (self.in_flight_count as f64) < self.cwnd
            && self.tx_ring.len() < MAX_IN_FLIGHT
        {
            let n = self.queued.len().min(MAX_SEG);
            let mut data = self
                .tx_pool
                .pop()
                .unwrap_or_else(|| Vec::with_capacity(MAX_SEG));
            data.clear();
            let (a, b) = self.queued.as_slices();
            if let Some(head) = a.get(..n) {
                data.extend_from_slice(head);
            } else {
                data.extend_from_slice(a);
                if let Some(tail) = b.get(..n.saturating_sub(a.len())) {
                    data.extend_from_slice(tail);
                }
            }
            self.queued.drain(..n);
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1);
            if self.tx_ring.is_empty() {
                self.tx_base = seq;
            }
            self.tx_ring.push_back(Some(Sent {
                data,
                at: now,
                tries: 0,
                fast: false,
            }));
            self.in_flight_count += 1;
            self.note_rto(Self::segment_deadline(now, 0, self.rto));
            out.push(TxItem::Seg { seq });
        }
    }

    /// What to send now: an acknowledgement if one is due, retransmissions whose timer
    /// ran out, and new segments while the window has room.
    pub fn poll(&mut self, now: Instant) -> Vec<Out> {
        let mut items = Vec::new();
        self.poll_into(now, &mut items);
        items
            .into_iter()
            .filter_map(|item| match item {
                TxItem::Seg { seq } => self.segment_data(seq).map(|d| Out::Seg {
                    seq,
                    data: Arc::from(d),
                }),
                TxItem::Ack { next, sack } => Some(Out::Ack { next, sack }),
            })
            .collect()
    }

    fn ack_item(&self) -> TxItem {
        let mut sack = 0u64;
        if !self.ahead.is_empty() {
            let start_off = self.ahead_base.wrapping_sub(self.expected).wrapping_sub(1);
            if start_off < 64 {
                let limit = (64 - start_off) as usize;
                for (i, slot) in self.ahead.iter().take(limit).enumerate() {
                    if slot.is_some() {
                        sack |= 1u64 << (start_off + i as u32);
                    }
                }
            }
        }
        TxItem::Ack {
            next: self.expected,
            sack,
        }
    }

    /// A segment arrived: passes in-order byte slices directly to `deliver` without
    /// allocating on the common in-order fast path, then drains any contiguous buffered
    /// out-of-order segments and recycles their buffers.
    pub fn on_segment_with<E>(
        &mut self,
        seq: u32,
        data: &[u8],
        mut deliver: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.ack_due = true;
        let off = seq.wrapping_sub(self.expected);
        if off >= RECV_WINDOW {
            return Ok(()); // old (a duplicate) or too far ahead
        }
        if off == 0 {
            self.expected = self.expected.wrapping_add(1);
            deliver(data)?;
            while !self.ahead.is_empty() && self.ahead_base == self.expected {
                if let Some(Some(mut d)) = self.ahead.pop_front() {
                    self.ahead_base = self.ahead_base.wrapping_add(1);
                    self.ahead_count -= 1;
                    self.trim_ahead_front();
                    self.expected = self.expected.wrapping_add(1);
                    let res = deliver(&d);
                    if self.rx_pool.len() < RX_POOL_CAP && d.capacity() <= MAX_SEG_IN {
                        d.clear();
                        self.rx_pool.push(d);
                    }
                    res?;
                } else {
                    self.ahead_base = self.ahead_base.wrapping_add(1);
                    self.trim_ahead_front();
                    break;
                }
            }
        } else {
            let make_buf = |rx_pool: &mut Vec<Vec<u8>>| {
                let mut buf = rx_pool
                    .pop()
                    .unwrap_or_else(|| Vec::with_capacity(data.len().min(MAX_SEG_IN)));
                buf.clear();
                buf.extend_from_slice(data);
                buf
            };
            if self.ahead.is_empty() {
                self.ahead_base = seq;
                let buf = make_buf(&mut self.rx_pool);
                self.ahead.push_back(Some(buf));
                self.ahead_count = 1;
            } else {
                let rel = seq.wrapping_sub(self.ahead_base);
                if rel < RECV_WINDOW {
                    let idx = rel as usize;
                    if let Some(slot) = self.ahead.get_mut(idx) {
                        if slot.is_none() {
                            *slot = Some(make_buf(&mut self.rx_pool));
                            self.ahead_count += 1;
                        }
                    } else {
                        self.ahead.resize_with(idx, || None);
                        self.ahead.push_back(Some(make_buf(&mut self.rx_pool)));
                        self.ahead_count += 1;
                    }
                } else {
                    // `expected < seq < ahead_base`: prepend into the front of the ring.
                    let back = self.ahead_base.wrapping_sub(seq) as usize;
                    for _ in 1..back {
                        self.ahead.push_front(None);
                    }
                    self.ahead.push_front(Some(make_buf(&mut self.rx_pool)));
                    self.ahead_base = seq;
                    self.ahead_count += 1;
                }
            }
        }
        Ok(())
    }

    /// A segment arrived: returns the bytes that are now in order.
    pub fn on_segment(&mut self, seq: u32, data: &[u8]) -> Vec<u8> {
        let mut ready = Vec::new();
        let Ok(()) = self.on_segment_with::<std::convert::Infallible>(seq, data, |chunk| {
            ready.extend_from_slice(chunk);
            Ok(())
        });
        ready
    }

    /// Processes a cumulative and selective acknowledgement, updating RTT and cwnd.
    pub fn on_ack(&mut self, next: u32, sack: u64, now: Instant) {
        let mut acked_new = 0usize;
        let mut sample = None;
        if !self.tx_ring.is_empty() {
            // Cumulative ACK: pop every leading slot strictly below `next` within the
            // valid wraparound window (`next - s in 1..=MAX_IN_FLIGHT * 4`).
            let cum = next.wrapping_sub(self.tx_base);
            if cum > 0 && cum <= MAX_IN_FLIGHT as u32 * 4 {
                let n = (cum as usize).min(self.tx_ring.len());
                for _ in 0..n {
                    self.tx_base = self.tx_base.wrapping_add(1);
                    if let Some(Some(sent)) = self.tx_ring.pop_front() {
                        acked_new += 1;
                        self.in_flight_count -= 1;
                        if sent.fast {
                            self.fast_count -= 1;
                        }
                        if sent.tries == 0 {
                            sample = Some(now.duration_since(sent.at));
                        }
                        Self::recycle_tx_buf(&mut self.tx_pool, sent.data);
                    }
                }
            }
            // Selective ACK bitmap: iterate only set bits in ascending sequence order.
            let mut bits = sack;
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let seq = next.wrapping_add(bit + 1);
                let off = seq.wrapping_sub(self.tx_base) as usize;
                if let Some(sent) = self.tx_ring.get_mut(off).and_then(Option::take) {
                    acked_new += 1;
                    self.in_flight_count -= 1;
                    if sent.fast {
                        self.fast_count -= 1;
                    }
                    if sent.tries == 0 {
                        sample = Some(now.duration_since(sent.at));
                    }
                    Self::recycle_tx_buf(&mut self.tx_pool, sent.data);
                }
            }
            self.trim_tx_front();
            if self.tx_ring.is_empty() {
                self.next_rto = None;
            }
        }
        if let Some(r) = sample {
            self.rtt_sample(r);
        }
        if let Some(r) = self.recovery
            && (self.tx_ring.is_empty()
                || r.wrapping_sub(self.tx_base).wrapping_sub(1) >= (1 << 30))
        {
            self.recovery = None;
        }
        // Growth: slow start, then about one segment per round trip.
        for _ in 0..acked_new {
            if self.cwnd < self.ssthresh {
                self.cwnd += 1.0;
            } else {
                self.cwnd += 1.0 / self.cwnd;
            }
        }
        self.cwnd = self.cwnd.min(MAX_IN_FLIGHT as f64);
        // Fast retransmit: a hole the peer has seen three later segments past, sent more
        // than a round trip and a quarter ago (the quarter allows for reordering, as
        // RACK does). Offset 0 is `next` itself; offset i + 1 is bit i of the bitmap.
        if sack.count_ones() >= 3 && !self.tx_ring.is_empty() {
            let srtt = self.srtt.unwrap_or(INITIAL_RTO);
            let srtt = srtt + srtt / 4;
            let mut lost = false;
            let mut above = 0;
            let highest = 64 - sack.leading_zeros();
            for off in (0..=highest).rev() {
                if off > 0 && sack & (1u64 << (off - 1)) != 0 {
                    above += 1;
                    continue;
                }
                if above >= 3 {
                    let seq = next.wrapping_add(off);
                    let idx = seq.wrapping_sub(self.tx_base) as usize;
                    if let Some(Some(s)) = self.tx_ring.get_mut(idx)
                        && !s.fast
                        && now.duration_since(s.at) >= srtt
                    {
                        s.fast = true;
                        self.fast_count += 1;
                        lost = true;
                    }
                }
            }
            if lost && self.recovery.is_none() {
                self.ssthresh = (self.cwnd / 2.0).max(4.0);
                self.cwnd = self.ssthresh;
                self.recovery = Some(self.next_seq);
            }
        }
    }

    #[cfg(test)]
    fn in_flight_seqs(&self) -> Vec<u32> {
        self.tx_ring
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_ref().map(|_| self.tx_base.wrapping_add(i as u32)))
            .collect()
    }

    #[cfg(test)]
    fn ahead_segment(&self, seq: u32) -> Option<&[u8]> {
        let off = seq.wrapping_sub(self.ahead_base) as usize;
        self.ahead
            .get(off)
            .and_then(Option::as_ref)
            .map(|v| v.as_slice())
    }

    fn rtt_sample(&mut self, r: Duration) {
        let s = match self.srtt {
            None => {
                self.srtt = Some(r);
                self.rttvar = r / 2;
                r
            }
            Some(s) => {
                let diff = s.abs_diff(r);
                self.rttvar = (self.rttvar * 3 + diff) / 4;
                let next = (s * 7 + r) / 8;
                self.srtt = Some(next);
                next
            }
        };
        let prev_rto = self.rto;
        self.rto = (s + (self.rttvar * 4).max(Duration::from_millis(10))).clamp(MIN_RTO, MAX_RTO);
        if self.rto < prev_rto {
            let rto = self.rto;
            self.next_rto = self
                .tx_ring
                .iter()
                .flatten()
                .map(|seg| Self::segment_deadline(seg.at, seg.tries, rto))
                .min();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny deterministic random source for the lossy link.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn chance(&mut self, pct: u64) -> bool {
            self.next() % 100 < pct
        }
    }

    /// Moves `total` bytes from a to b over a link with `loss`% loss, reordering and a
    /// 30 ms delay; returns what b got and the simulated time it took.
    fn transfer(total: usize, loss: u64, seed: u64) -> (Vec<u8>, Duration, u64) {
        let mut rng = Rng(seed);
        let (mut a, mut b) = (Stream::default(), Stream::default());
        let data: Vec<u8> = (0..total).map(|i| (i * 7 % 251) as u8).collect();
        let t0 = Instant::now();
        let mut now = t0;
        let delay = Duration::from_millis(30);
        let mut to_b: Vec<(Instant, Out)> = Vec::new();
        let mut to_a: Vec<(Instant, Out)> = Vec::new();
        let mut got = Vec::new();
        let mut written = 0;
        while got.len() < total {
            assert!(
                now - t0 < Duration::from_secs(600),
                "stalled at {} of {total}",
                got.len()
            );
            if written < total && a.backlog() < 256 * 1024 {
                let n = (total - written).min(50_000);
                a.write(&data[written..written + n]);
                written += n;
            }
            for o in a.poll(now) {
                if !rng.chance(loss) {
                    let jitter = Duration::from_millis(rng.next() % 10);
                    to_b.push((now + delay + jitter, o));
                }
            }
            for o in b.poll(now) {
                if !rng.chance(loss) {
                    to_a.push((now + delay, o));
                }
            }
            let (due, rest): (Vec<_>, Vec<_>) = to_b.drain(..).partition(|(t, _)| *t <= now);
            to_b = rest;
            for (_, o) in due {
                if let Out::Seg { seq, data } = o {
                    got.extend(b.on_segment(seq, &data));
                }
            }
            let (due, rest): (Vec<_>, Vec<_>) = to_a.drain(..).partition(|(t, _)| *t <= now);
            to_a = rest;
            for (_, o) in due {
                if let Out::Ack { next, sack } = o {
                    a.on_ack(next, sack, now);
                }
            }
            now += Duration::from_millis(5);
        }
        assert_eq!(got, data, "bytes arrived in order and intact");
        (got, now - t0, a.resent)
    }

    #[test]
    fn clean_link() {
        let (_, took, resent) = transfer(2_000_000, 0, 1);
        assert_eq!(resent, 0);
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    #[test]
    fn lossy_link_still_delivers_everything_in_order() {
        for (loss, seed) in [(2, 7), (10, 11), (30, 13)] {
            let (_, took, resent) = transfer(300_000, loss, seed);
            assert!(resent > 0, "{loss}%");
            println!("{loss}% loss: {took:?}, {resent} resent");
        }
    }

    #[test]
    fn duplicates_and_old_segments_are_dropped() {
        let mut b = Stream::default();
        assert_eq!(b.on_segment(1, &[2]), Vec::<u8>::new());
        assert_eq!(b.poll(Instant::now()), vec![Out::Ack { next: 0, sack: 1 }]);
        assert_eq!(b.on_segment(0, &[1]), vec![1, 2]);
        assert_eq!(b.on_segment(0, &[9]), Vec::<u8>::new());
        assert_eq!(b.on_segment(1, &[9]), Vec::<u8>::new());
        assert_eq!(b.on_segment(5000, &[9]), Vec::<u8>::new());
        assert_eq!(b.on_segment(2, &[3]), vec![3]);
    }

    /// An ack frees what's below its `next` and what its bits name, nothing else.
    #[test]
    fn an_ack_frees_only_what_it_names() {
        let mut a = Stream::default();
        let now = Instant::now();
        a.write(&vec![1u8; MAX_SEG * 4]);
        let sent: Vec<u32> = a
            .poll(now)
            .into_iter()
            .filter_map(|o| {
                if let Out::Seg { seq, .. } = o {
                    Some(seq)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(sent, [0, 1, 2, 3]);
        // 0 in order, 2 selectively (bit 0 is next + 1).
        a.on_ack(1, 0b1, now);
        assert_eq!(a.in_flight_seqs(), [1, 3]);
        a.on_ack(4, 0, now);
        assert!(a.idle());
    }

    #[test]
    fn sequence_numbers_wrap() {
        let mut a = Stream {
            next_seq: u32::MAX - 2,
            ..Default::default()
        };
        let mut b = Stream {
            expected: u32::MAX - 2,
            ..Default::default()
        };
        let now = Instant::now();
        a.write(&vec![5u8; MAX_SEG * 6]);
        let mut got = Vec::new();
        for o in a.poll(now) {
            if let Out::Seg { seq, data } = o {
                got.extend(b.on_segment(seq, &data));
            }
        }
        assert_eq!(got.len(), MAX_SEG * 6);
        let Some(Out::Ack { next, sack }) = b.poll(now).into_iter().next() else {
            panic!()
        };
        assert_eq!(next, 3);
        a.on_ack(next, sack, now);
        assert!(a.idle());
    }

    #[test]
    fn retransmits_share_segment_buffer_without_cloning() {
        let mut a = Stream::default();
        let mut out = Vec::new();
        let t0 = Instant::now();
        a.write(&vec![42u8; MAX_SEG]);
        a.poll_into(t0, &mut out);
        assert_eq!(out, [TxItem::Seg { seq: 0 }]);
        let seg0_ptr = a.segment_data(0).unwrap().as_ptr();

        // Send 3 later segments at t1 so SACKing them at t2 establishes a 20 ms SRTT
        // while seq 0 is 120 ms old (>= 1.25 * 20 ms), triggering fast retransmit.
        let t1 = t0 + Duration::from_millis(100);
        a.write(&vec![43u8; MAX_SEG * 3]);
        a.poll_into(t1, &mut out);
        assert_eq!(out.len(), 3);

        let t2 = t1 + Duration::from_millis(20);
        a.on_ack(0, 0b111, t2);
        a.poll_into(t2, &mut out);
        assert_eq!(out, [TxItem::Seg { seq: 0 }]);
        assert_eq!(
            a.segment_data(0).unwrap().as_ptr(),
            seg0_ptr,
            "fast retransmit must reuse the in-flight segment buffer"
        );

        // Timeout retransmit of seq 0 after backed-off RTO (2 * rto).
        let t3 = t2 + MAX_RTO * 2;
        a.poll_into(t3, &mut out);
        assert_eq!(out, [TxItem::Seg { seq: 0 }]);
        assert_eq!(
            a.segment_data(0).unwrap().as_ptr(),
            seg0_ptr,
            "timeout retransmit must reuse the in-flight segment buffer"
        );

        // Once acknowledged, the buffer returns to the TX pool and is reused for new segments.
        a.on_ack(4, 0, t3);
        assert!(a.idle());
        assert!(!a.tx_pool.is_empty());
        let pooled_ptrs: Vec<*const u8> = a.tx_pool.iter().map(|b| b.as_ptr()).collect();
        a.write(&vec![99u8; MAX_SEG]);
        a.poll_into(t3, &mut out);
        assert_eq!(out, [TxItem::Seg { seq: 4 }]);
        let reused_ptr = a.segment_data(4).unwrap().as_ptr();
        assert!(
            pooled_ptrs.contains(&reused_ptr),
            "new segment must reuse a pooled TX buffer"
        );
    }

    #[test]
    fn on_segment_with_in_order_fast_path_and_rx_pool_reuse() {
        let mut s = Stream::default();
        let payload0 = [10u8, 20, 30, 40];
        let mut saw_ptr = None;
        let mut delivered = Vec::new();
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(0, &payload0, |chunk| {
            saw_ptr = Some(chunk.as_ptr());
            delivered.extend_from_slice(chunk);
            Ok(())
        });
        assert_eq!(
            saw_ptr,
            Some(payload0.as_ptr()),
            "in-order fast path must pass input slice directly"
        );
        assert_eq!(delivered, payload0);

        // Out-of-order segments (2, 3) buffered, then gap (1) fills and drains both,
        // recycling their buffers into `rx_pool`.
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(2, b"cc", |_| Ok(()));
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(3, b"dd", |_| Ok(()));
        assert_eq!(s.ahead_count, 2);
        let mut chunks = Vec::new();
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(1, b"bb", |c| {
            chunks.push(c.to_vec());
            Ok(())
        });
        assert_eq!(chunks, vec![b"bb".to_vec(), b"cc".to_vec(), b"dd".to_vec()]);
        assert!(s.ahead.is_empty());
        assert_eq!(s.ahead_count, 0);
        assert_eq!(s.rx_pool.len(), 2);

        // Next out-of-order segment reuses a pooled buffer without allocating.
        let pooled_ptr = s.rx_pool.last().unwrap().as_ptr();
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(5, b"ff", |_| Ok(()));
        assert_eq!(s.ahead_segment(5).unwrap().as_ptr(), pooled_ptr);
    }

    #[test]
    fn poll_into_respects_max_in_flight_and_wraps_ring_queue() {
        let mut a = Stream {
            cwnd: (MAX_IN_FLIGHT * 2) as f64,
            next_seq: u32::MAX - 2,
            ..Default::default()
        };
        let mut b = Stream {
            expected: u32::MAX - 2,
            ..Default::default()
        };
        let now = Instant::now();
        let mut out = Vec::new();

        // Prime and drain the VecDeque so its internal ring buffer wraps across two slices.
        a.write(&vec![0xAAu8; MAX_SEG * 3]);
        a.poll_into(now, &mut out);
        assert_eq!(out.len(), 3);
        let mut got = Vec::new();
        for &item in &out {
            if let TxItem::Seg { seq } = item {
                let data = a.segment_data(seq).unwrap();
                let Ok(()) = b.on_segment_with::<std::convert::Infallible>(seq, data, |c| {
                    got.extend_from_slice(c);
                    Ok(())
                });
            }
        }
        assert_eq!(got.len(), MAX_SEG * 3);
        a.on_ack(b.expected, 0, now);
        assert!(a.idle());

        // Queue more than MAX_IN_FLIGHT segments; poll_into must cap at MAX_IN_FLIGHT.
        a.write(&vec![0x55u8; MAX_SEG * (MAX_IN_FLIGHT + 5)]);
        a.poll_into(now, &mut out);
        assert_eq!(out.len(), MAX_IN_FLIGHT);
        assert_eq!(a.in_flight_count, MAX_IN_FLIGHT);
        assert_eq!(a.queued.len(), MAX_SEG * 5);
    }

    #[test]
    fn ahead_ring_handles_reverse_out_of_order_prepend_and_wrap() {
        let mut s = Stream {
            expected: u32::MAX - 1,
            ..Default::default()
        };
        // Arrive in reverse order across u32 wrap: 2, 1, 0, u32::MAX, then fill u32::MAX - 1.
        assert!(s.on_segment(2, b"e").is_empty());
        assert!(s.on_segment(1, b"d").is_empty());
        assert!(s.on_segment(0, b"c").is_empty());
        assert!(s.on_segment(u32::MAX, b"b").is_empty());
        assert_eq!(s.ahead_count, 4);
        assert_eq!(
            s.poll(Instant::now()),
            vec![Out::Ack {
                next: u32::MAX - 1,
                sack: 0b1111
            }]
        );
        assert_eq!(s.on_segment(u32::MAX - 1, b"a"), b"abcde");
        assert!(s.ahead.is_empty());
        assert_eq!(s.ahead_count, 0);
        assert_eq!(s.expected, 3);
    }

    #[test]
    fn tx_ring_handles_stale_ack_and_fast_retransmit_count() {
        let mut a = Stream::default();
        let mut out = Vec::new();
        let t0 = Instant::now();
        a.write(&vec![7u8; MAX_SEG * 5]);
        a.poll_into(t0, &mut out);
        assert_eq!(out.len(), 5);
        assert!(!a.wants_send());

        // Advance cumulative ACK to 2, then send a stale ACK with next=0 and SACK bit 3 (seq 4).
        a.on_ack(2, 0, t0 + Duration::from_millis(20));
        assert_eq!(a.in_flight_seqs(), [2, 3, 4]);
        a.on_ack(0, 1u64 << 3, t0 + Duration::from_millis(25));
        assert_eq!(a.in_flight_seqs(), [2, 3]);

        // Trigger fast retransmit on seq 2 by SACKing 3, 4, 5, 6 after > 1.25 * SRTT.
        a.write(&vec![8u8; MAX_SEG * 3]);
        a.poll_into(t0 + Duration::from_millis(30), &mut out);
        a.on_ack(2, 0b1111, t0 + Duration::from_millis(100));
        assert!(a.wants_send(), "fast retransmit flips wants_send in O(1)");
        assert_eq!(a.fast_count, 1);
        a.poll_into(t0 + Duration::from_millis(100), &mut out);
        assert_eq!(out, [TxItem::Seg { seq: 2 }]);
        assert_eq!(a.fast_count, 0);
        assert!(!a.wants_send());
    }
}
