//! A reliable, ordered byte stream over the tunnel's datagrams: the mesh's TCP connection
//! rides on it. Numbered segments, cumulative acknowledgements with a 64-segment
//! selective bitmap, retransmission on a timer (RFC 6298's estimate) or when later
//! segments are acknowledged first, and a congestion window that halves on loss.
//! Time comes from the caller, so all of it is tested without a network.

use std::collections::{BTreeMap, VecDeque};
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
    Seg { seq: u32, data: Arc<[u8]> },
    Ack { next: u32, sack: u64 },
}

/// Lightweight poll output referencing in-flight segment buffers without cloning or allocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxItem {
    Seg { seq: u32 },
    Ack { next: u32, sack: u64 },
}

pub struct Stream {
    queued: VecDeque<u8>,
    next_seq: u32,
    in_flight: BTreeMap<u32, Sent>,
    /// Recycled fixed-capacity TX segment buffers returned on acknowledgement.
    tx_pool: Vec<Vec<u8>>,
    cwnd: f64,
    ssthresh: f64,
    srtt: Option<Duration>,
    rttvar: Duration,
    rto: Duration,
    /// No more halving until this sequence is acknowledged (one cut per loss event).
    recovery: Option<u32>,
    expected: u32,
    ahead: BTreeMap<u32, Vec<u8>>,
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
            in_flight: BTreeMap::new(),
            tx_pool: Vec::new(),
            cwnd: INITIAL_CWND,
            ssthresh: f64::INFINITY,
            srtt: None,
            rttvar: Duration::ZERO,
            rto: INITIAL_RTO,
            recovery: None,
            expected: 0,
            ahead: BTreeMap::new(),
            rx_pool: Vec::new(),
            ack_due: false,
            resent: 0,
        }
    }
}

impl Stream {
    pub fn write(&mut self, data: &[u8]) {
        self.queued.extend(data);
    }

    /// Bytes waiting to be sent or acknowledged.
    pub fn backlog(&self) -> usize {
        self.queued.len() + self.in_flight.len() * MAX_SEG
    }

    /// Whether `poll` has segments to send now (written data the window may take, or a
    /// resend the acknowledgements asked for), not just an acknowledgement.
    pub fn wants_send(&self) -> bool {
        !self.queued.is_empty() || self.in_flight.values().any(|s| s.fast)
    }

    pub fn idle(&self) -> bool {
        self.queued.is_empty() && self.in_flight.is_empty()
    }

    pub fn rtt(&self) -> Option<Duration> {
        self.srtt
    }

    /// Borrows the payload bytes of an in-flight segment emitted by `poll_into`.
    pub fn segment_data(&self, seq: u32) -> Option<&[u8]> {
        self.in_flight.get(&seq).map(|s| s.data.as_slice())
    }

    /// Populates `out` with what to send now (clearing `out` first): an acknowledgement
    /// if one is due, retransmissions whose timer ran out, and new segments while the
    /// window has room. Segment bytes stay in `in_flight` and are borrowed via
    /// [`Self::segment_data`] with zero per-segment heap allocations in steady state.
    pub fn poll_into(&mut self, now: Instant, out: &mut Vec<TxItem>) {
        out.clear();
        if self.ack_due {
            self.ack_due = false;
            out.push(self.ack_item());
        }
        let mut timed_out = false;
        for (&seq, s) in self.in_flight.iter_mut() {
            if s.fast {
                // Lost by the selective acknowledgements: resend now, once.
                s.fast = false;
                s.at = now;
                s.tries += 1;
                self.resent += 1;
                out.push(TxItem::Seg { seq });
            } else if now.duration_since(s.at) >= self.rto * (1u32 << s.tries.min(4)) {
                s.at = now;
                s.tries += 1;
                self.resent += 1;
                timed_out = true;
                out.push(TxItem::Seg { seq });
            }
        }
        if timed_out {
            self.ssthresh = (self.cwnd / 2.0).max(4.0);
            self.cwnd = self.ssthresh;
            self.recovery = Some(self.next_seq);
        }
        while !self.queued.is_empty()
            && (self.in_flight.len() as f64) < self.cwnd
            && self.in_flight.len() < MAX_IN_FLIGHT
        {
            let n = self.queued.len().min(MAX_SEG);
            let mut data = self.tx_pool.pop().unwrap_or_else(|| Vec::with_capacity(MAX_SEG));
            data.clear();
            let (a, b) = self.queued.as_slices();
            if a.len() >= n {
                data.extend_from_slice(&a[..n]);
            } else {
                data.extend_from_slice(a);
                data.extend_from_slice(&b[..n - a.len()]);
            }
            self.queued.drain(..n);
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1);
            self.in_flight.insert(seq, Sent { data, at: now, tries: 0, fast: false });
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
                TxItem::Seg { seq } => self.segment_data(seq).map(|d| Out::Seg { seq, data: Arc::from(d) }),
                TxItem::Ack { next, sack } => Some(Out::Ack { next, sack }),
            })
            .collect()
    }

    fn ack_item(&self) -> TxItem {
        let mut sack = 0u64;
        for &s in self.ahead.keys() {
            let off = s.wrapping_sub(self.expected).wrapping_sub(1);
            if off < 64 {
                sack |= 1u64 << off;
            }
        }
        TxItem::Ack { next: self.expected, sack }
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
            while let Some(mut d) = self.ahead.remove(&self.expected) {
                self.expected = self.expected.wrapping_add(1);
                let res = deliver(&d);
                if self.rx_pool.len() < RX_POOL_CAP && d.capacity() <= MAX_SEG_IN {
                    d.clear();
                    self.rx_pool.push(d);
                }
                res?;
            }
        } else if !self.ahead.contains_key(&seq) {
            let mut buf = self
                .rx_pool
                .pop()
                .unwrap_or_else(|| Vec::with_capacity(data.len().min(MAX_SEG_IN)));
            buf.clear();
            buf.extend_from_slice(data);
            self.ahead.insert(seq, buf);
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

    pub fn on_ack(&mut self, next: u32, sack: u64, now: Instant) {
        let mut acked_new = 0usize;
        let mut sample = None;
        // Everything below `next`, and the selectively acknowledged ones: one pass, with
        // no lists made for an ack.
        let acked = |s: u32| {
            let above = s.wrapping_sub(next).wrapping_sub(1);
            next.wrapping_sub(s).wrapping_sub(1) < MAX_IN_FLIGHT as u32 * 4 || (above < 64 && sack & (1u64 << above) != 0)
        };
        let tx_pool = &mut self.tx_pool;
        self.in_flight.retain(|&s, sent| {
            if !acked(s) {
                return true;
            }
            acked_new += 1;
            if sent.tries == 0 {
                sample = Some(now.duration_since(sent.at));
            }
            let mut buf = std::mem::take(&mut sent.data);
            if tx_pool.len() < MAX_IN_FLIGHT && buf.capacity() >= MAX_SEG && buf.capacity() <= MAX_SEG * 2 {
                buf.clear();
                tx_pool.push(buf);
            }
            false
        });
        if let Some(r) = sample {
            self.rtt_sample(r);
        }
        if let Some(r) = self.recovery
            && !self.in_flight.keys().any(|&s| r.wrapping_sub(s).wrapping_sub(1) < 1 << 30)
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
        if sack != 0 {
            let srtt = self.srtt.unwrap_or(INITIAL_RTO);
            let srtt = srtt + srtt / 4;
            let mut lost = false;
            let mut above = 0;
            for off in (0..=64u32).rev() {
                if off > 0 && sack & (1u64 << (off - 1)) != 0 {
                    above += 1;
                    continue;
                }
                if above >= 3
                    && let Some(s) = self.in_flight.get_mut(&next.wrapping_add(off))
                    && !s.fast
                    && now.duration_since(s.at) >= srtt
                {
                    s.fast = true;
                    lost = true;
                }
            }
            if lost && self.recovery.is_none() {
                self.ssthresh = (self.cwnd / 2.0).max(4.0);
                self.cwnd = self.ssthresh;
                self.recovery = Some(self.next_seq);
            }
        }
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
        self.rto = (s + (self.rttvar * 4).max(Duration::from_millis(10))).clamp(MIN_RTO, MAX_RTO);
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
            assert!(now - t0 < Duration::from_secs(600), "stalled at {} of {total}", got.len());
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
        let sent: Vec<u32> = a.poll(now).into_iter().filter_map(|o| if let Out::Seg { seq, .. } = o { Some(seq) } else { None }).collect();
        assert_eq!(sent, [0, 1, 2, 3]);
        // 0 in order, 2 selectively (bit 0 is next + 1).
        a.on_ack(1, 0b1, now);
        assert_eq!(a.in_flight.keys().copied().collect::<Vec<_>>(), [1, 3]);
        a.on_ack(4, 0, now);
        assert!(a.idle());
    }

    #[test]
    fn sequence_numbers_wrap() {
        let mut a = Stream { next_seq: u32::MAX - 2, ..Default::default() };
        let mut b = Stream { expected: u32::MAX - 2, ..Default::default() };
        let now = Instant::now();
        a.write(&vec![5u8; MAX_SEG * 6]);
        let mut got = Vec::new();
        for o in a.poll(now) {
            if let Out::Seg { seq, data } = o {
                got.extend(b.on_segment(seq, &data));
            }
        }
        assert_eq!(got.len(), MAX_SEG * 6);
        let Some(Out::Ack { next, sack }) = b.poll(now).into_iter().next() else { panic!() };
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
        assert!(pooled_ptrs.contains(&reused_ptr), "new segment must reuse a pooled TX buffer");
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
        assert_eq!(saw_ptr, Some(payload0.as_ptr()), "in-order fast path must pass input slice directly");
        assert_eq!(delivered, payload0);

        // Out-of-order segments (2, 3) buffered, then gap (1) fills and drains both,
        // recycling their buffers into `rx_pool`.
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(2, b"cc", |_| Ok(()));
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(3, b"dd", |_| Ok(()));
        assert_eq!(s.ahead.len(), 2);
        let mut chunks = Vec::new();
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(1, b"bb", |c| {
            chunks.push(c.to_vec());
            Ok(())
        });
        assert_eq!(chunks, vec![b"bb".to_vec(), b"cc".to_vec(), b"dd".to_vec()]);
        assert!(s.ahead.is_empty());
        assert_eq!(s.rx_pool.len(), 2);

        // Next out-of-order segment reuses a pooled buffer without allocating.
        let pooled_ptr = s.rx_pool.last().unwrap().as_ptr();
        let Ok(()) = s.on_segment_with::<std::convert::Infallible>(5, b"ff", |_| Ok(()));
        assert_eq!(s.ahead.get(&5).unwrap().as_ptr(), pooled_ptr);
    }

    #[test]
    fn poll_into_respects_max_in_flight_and_wraps_ring_queue() {
        let mut a = Stream { cwnd: (MAX_IN_FLIGHT * 2) as f64, next_seq: u32::MAX - 2, ..Default::default() };
        let mut b = Stream { expected: u32::MAX - 2, ..Default::default() };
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
        assert_eq!(a.in_flight.len(), MAX_IN_FLIGHT);
        assert_eq!(a.queued.len(), MAX_SEG * 5);
    }
}