//! Deterministic `loom` model-checking tests for the real production
//! `peerparty_base::seqlock::SeqLock` implementation.
//!
//! Run with:
//! `RUSTFLAGS="--cfg loom" cargo test --locked -p peerparty_base --test loom_seqlock --release`

#![cfg(loom)]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use loom::thread;
use peerparty_base::seqlock::SeqLock;

struct Shared {
    seq: AtomicU32,
    a: AtomicU32,
    b: AtomicU32,
}

impl Shared {
    fn new(seq: u32, a: u32, b: u32) -> Self {
        Self {
            seq: AtomicU32::new(seq),
            a: AtomicU32::new(a),
            b: AtomicU32::new(b),
        }
    }

    fn read_pair(&self) -> Option<(u32, u32)> {
        SeqLock::new(&self.seq).read_once(true, |_| {
            (
                self.a.load(Ordering::Relaxed),
                self.b.load(Ordering::Relaxed),
            )
        })
    }
}

#[test]
fn single_writer_and_reader_never_observe_torn_snapshot() {
    loom::model(|| {
        let shared = Arc::new(Shared::new(0, 0, 0));

        let w = Arc::clone(&shared);
        let writer = thread::spawn(move || {
            let lock = SeqLock::new(&w.seq);
            let odd = lock.begin_write();
            w.a.store(1, Ordering::Relaxed);
            w.b.store(1, Ordering::Relaxed);
            lock.end_write(odd);
        });

        let r = Arc::clone(&shared);
        let reader = thread::spawn(move || r.read_pair());

        let _ = writer.join();
        if let Ok(Some((a, b))) = reader.join() {
            assert_eq!((a, b), (1, 1), "reader must not observe torn write");
        }

        assert_eq!(shared.read_pair(), Some((1, 1)));
    });
}

#[test]
fn overwrite_never_tears_existing_snapshot() {
    loom::model(|| {
        let shared = Arc::new(Shared::new(2, 1, 1));

        let w = Arc::clone(&shared);
        let writer = thread::spawn(move || {
            let lock = SeqLock::new(&w.seq);
            let odd = lock.begin_write();
            w.a.store(2, Ordering::Relaxed);
            w.b.store(2, Ordering::Relaxed);
            lock.end_write(odd);
        });

        let r = Arc::clone(&shared);
        let reader = thread::spawn(move || r.read_pair());

        let _ = writer.join();
        if let Ok(Some((a, b))) = reader.join() {
            assert_eq!(a, b, "reader must observe consistent pair, got ({a}, {b})");
            assert!(a == 1 || a == 2, "unexpected value {a}");
        }

        assert_eq!(shared.read_pair(), Some((2, 2)));
    });
}

#[test]
fn concurrent_try_begin_write_provides_mutual_exclusion() {
    loom::model(|| {
        let shared = Arc::new(Shared::new(0, 0, 0));
        let active = Arc::new(AtomicUsize::new(0));

        let s1 = Arc::clone(&shared);
        let a1 = Arc::clone(&active);
        let t1 = thread::spawn(move || {
            let lock = SeqLock::new(&s1.seq);
            if let Some(odd) = lock.try_begin_write() {
                let prev = a1.fetch_add(1, Ordering::SeqCst);
                assert_eq!(prev, 0, "two writers entered critical section concurrently");
                s1.a.store(10, Ordering::Relaxed);
                s1.b.store(10, Ordering::Relaxed);
                a1.fetch_sub(1, Ordering::SeqCst);
                lock.end_write(odd);
                true
            } else {
                false
            }
        });

        let s2 = Arc::clone(&shared);
        let a2 = Arc::clone(&active);
        let t2 = thread::spawn(move || {
            let lock = SeqLock::new(&s2.seq);
            if let Some(odd) = lock.try_begin_write() {
                let prev = a2.fetch_add(1, Ordering::SeqCst);
                assert_eq!(prev, 0, "two writers entered critical section concurrently");
                s2.a.store(20, Ordering::Relaxed);
                s2.b.store(20, Ordering::Relaxed);
                a2.fetch_sub(1, Ordering::SeqCst);
                lock.end_write(odd);
                true
            } else {
                false
            }
        });

        let w1 = t1.join().unwrap_or(false);
        let w2 = t2.join().unwrap_or(false);

        assert!(w1 || w2, "at least one writer must acquire the seqlock");
        let seq = shared.seq.load(Ordering::Acquire);
        assert_eq!(
            seq & 1,
            0,
            "sequence number must be even after writers exit"
        );
        let expected_seq = if w1 && w2 { 4 } else { 2 };
        assert_eq!(seq, expected_seq);
        if let Some((a, b)) = shared.read_pair() {
            assert_eq!(a, b);
            assert!(a == 10 || a == 20);
        }
    });
}

#[test]
fn wraparound_end_write_skips_zero_and_remains_readable() {
    loom::model(|| {
        let shared = Arc::new(Shared::new(u32::MAX - 1, 3, 3));

        let w = Arc::clone(&shared);
        let writer = thread::spawn(move || {
            let lock = SeqLock::new(&w.seq);
            let odd = lock.begin_write();
            w.a.store(7, Ordering::Relaxed);
            w.b.store(7, Ordering::Relaxed);
            lock.end_write(odd);
        });

        let r = Arc::clone(&shared);
        let reader = thread::spawn(move || r.read_pair());

        let _ = writer.join();
        if let Ok(Some((a, b))) = reader.join() {
            assert_eq!(a, b, "reader must not observe torn wraparound write");
            assert!(a == 3 || a == 7);
        }

        assert_eq!(shared.seq.load(Ordering::Acquire), 2);
        assert_eq!(shared.read_pair(), Some((7, 7)));
    });
}
