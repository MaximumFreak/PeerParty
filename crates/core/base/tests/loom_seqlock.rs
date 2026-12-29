//! Deterministic `loom` model-checking tests for the release/acquire fence protocol
//! used by `peerparty_base::seqlock::SeqLock`.
//!
//! Run with:
//! `RUSTFLAGS="--cfg loom" cargo test --locked -p peerparty_base --test loom_seqlock --release`

#![cfg(loom)]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicU32, AtomicUsize, Ordering, fence};
use loom::thread;

#[inline]
fn next_odd(val: u32) -> u32 {
    val.wrapping_add(1) | 1
}

#[inline]
fn next_even_nonzero(odd: u32) -> u32 {
    let next = odd.wrapping_add(1);
    if next == 0 { 2 } else { next }
}

/// Mirrors `peerparty_base::seqlock::SeqLock` using `loom` atomics and fences.
struct ModelSeqLock {
    seq: AtomicU32,
    a: AtomicU32,
    b: AtomicU32,
}

impl ModelSeqLock {
    fn new(seq: u32, a: u32, b: u32) -> Self {
        Self {
            seq: AtomicU32::new(seq),
            a: AtomicU32::new(a),
            b: AtomicU32::new(b),
        }
    }

    fn begin_write(&self) -> u32 {
        let odd = next_odd(self.seq.load(Ordering::Relaxed));
        self.seq.store(odd, Ordering::Relaxed);
        fence(Ordering::Release);
        odd
    }

    fn try_begin_write(&self) -> Option<u32> {
        let s = self.seq.load(Ordering::Acquire);
        if (s & 1) != 0 {
            return None;
        }
        let odd = next_odd(s);
        self.seq
            .compare_exchange(s, odd, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        fence(Ordering::Release);
        Some(odd)
    }

    fn end_write(&self, odd: u32) {
        self.seq.store(next_even_nonzero(odd), Ordering::Release);
    }

    fn read_once(&self, require_nonzero: bool) -> Option<(u32, u32)> {
        let seq = self.seq.load(Ordering::Acquire);
        if (require_nonzero && seq == 0) || (seq & 1) != 0 {
            return None;
        }
        let a = self.a.load(Ordering::Relaxed);
        let b = self.b.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        (self.seq.load(Ordering::Relaxed) == seq).then_some((a, b))
    }
}

#[test]
fn single_writer_and_reader_never_observe_torn_snapshot() {
    loom::model(|| {
        let lock = Arc::new(ModelSeqLock::new(0, 0, 0));

        let writer_lock = Arc::clone(&lock);
        let writer = thread::spawn(move || {
            let odd = writer_lock.begin_write();
            writer_lock.a.store(1, Ordering::Relaxed);
            writer_lock.b.store(1, Ordering::Relaxed);
            writer_lock.end_write(odd);
        });

        let reader_lock = Arc::clone(&lock);
        let reader = thread::spawn(move || reader_lock.read_once(true));

        let _ = writer.join();
        if let Ok(Some((a, b))) = reader.join() {
            assert_eq!((a, b), (1, 1), "reader must not observe torn write");
        }

        assert_eq!(lock.read_once(true), Some((1, 1)));
    });
}

#[test]
fn overwrite_never_tears_existing_snapshot() {
    loom::model(|| {
        let lock = Arc::new(ModelSeqLock::new(2, 1, 1));

        let writer_lock = Arc::clone(&lock);
        let writer = thread::spawn(move || {
            let odd = writer_lock.begin_write();
            writer_lock.a.store(2, Ordering::Relaxed);
            writer_lock.b.store(2, Ordering::Relaxed);
            writer_lock.end_write(odd);
        });

        let reader_lock = Arc::clone(&lock);
        let reader = thread::spawn(move || reader_lock.read_once(true));

        let _ = writer.join();
        if let Ok(Some((a, b))) = reader.join() {
            assert_eq!(a, b, "reader must observe consistent pair, got ({a}, {b})");
            assert!(a == 1 || a == 2, "unexpected value {a}");
        }

        assert_eq!(lock.read_once(true), Some((2, 2)));
    });
}

#[test]
fn concurrent_try_begin_write_provides_mutual_exclusion() {
    loom::model(|| {
        let lock = Arc::new(ModelSeqLock::new(0, 0, 0));
        let active = Arc::new(AtomicUsize::new(0));

        let l1 = Arc::clone(&lock);
        let a1 = Arc::clone(&active);
        let t1 = thread::spawn(move || {
            if let Some(odd) = l1.try_begin_write() {
                let prev = a1.fetch_add(1, Ordering::SeqCst);
                assert_eq!(prev, 0, "two writers entered critical section concurrently");
                l1.a.store(10, Ordering::Relaxed);
                l1.b.store(10, Ordering::Relaxed);
                a1.fetch_sub(1, Ordering::SeqCst);
                l1.end_write(odd);
                true
            } else {
                false
            }
        });

        let l2 = Arc::clone(&lock);
        let a2 = Arc::clone(&active);
        let t2 = thread::spawn(move || {
            if let Some(odd) = l2.try_begin_write() {
                let prev = a2.fetch_add(1, Ordering::SeqCst);
                assert_eq!(prev, 0, "two writers entered critical section concurrently");
                l2.a.store(20, Ordering::Relaxed);
                l2.b.store(20, Ordering::Relaxed);
                a2.fetch_sub(1, Ordering::SeqCst);
                l2.end_write(odd);
                true
            } else {
                false
            }
        });

        let w1 = t1.join().unwrap_or(false);
        let w2 = t2.join().unwrap_or(false);

        assert!(w1 || w2, "at least one writer must acquire the seqlock");
        let seq = lock.seq.load(Ordering::Acquire);
        assert_eq!(
            seq & 1,
            0,
            "sequence number must be even after writers exit"
        );
        let expected_seq = if w1 && w2 { 4 } else { 2 };
        assert_eq!(seq, expected_seq);
        if let Some((a, b)) = lock.read_once(true) {
            assert_eq!(a, b);
            assert!(a == 10 || a == 20);
        }
    });
}

#[test]
fn wraparound_end_write_skips_zero_and_remains_readable() {
    loom::model(|| {
        let lock = Arc::new(ModelSeqLock::new(u32::MAX - 1, 3, 3));

        let writer_lock = Arc::clone(&lock);
        let writer = thread::spawn(move || {
            let odd = writer_lock.begin_write();
            writer_lock.a.store(7, Ordering::Relaxed);
            writer_lock.b.store(7, Ordering::Relaxed);
            writer_lock.end_write(odd);
        });

        let reader_lock = Arc::clone(&lock);
        let reader = thread::spawn(move || reader_lock.read_once(true));

        let _ = writer.join();
        if let Ok(Some((a, b))) = reader.join() {
            assert_eq!(a, b, "reader must not observe torn wraparound write");
            assert!(a == 3 || a == 7);
        }

        assert_eq!(lock.seq.load(Ordering::Acquire), 2);
        assert_eq!(lock.read_once(true), Some((7, 7)));
    });
}
