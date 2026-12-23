//! Lightweight lock-free-reader sequence lock ([`SeqLock`]) over [`AtomicU32`] or [`AtomicU64`].
//!
//! Uses standard release/acquire fence ordering (`Relaxed` odd store + `fence(Release)` before
//! payload writes, `Release` even store after; `Acquire` load + `fence(Acquire)` before the
//! trailing sequence check) so readers never observe torn multi-word snapshots without taking
//! a mutex.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

mod sealed {
    pub trait Sealed {}
}

/// An atomic unsigned integer counter usable as a [`SeqLock`] sequence word
/// ([`AtomicU32`] or [`AtomicU64`]).
pub trait SeqCounter: sealed::Sealed {
    /// Unsigned integer value stored in the atomic counter.
    type Value: Copy + Eq;

    /// Loads the sequence word with `order`.
    fn load(&self, order: Ordering) -> Self::Value;
    /// Stores `val` into the sequence word with `order`.
    fn store(&self, val: Self::Value, order: Ordering);
    /// Atomically replaces `current` with `new` using `success`/`failure` orderings.
    fn compare_exchange(
        &self,
        current: Self::Value,
        new: Self::Value,
        success: Ordering,
        failure: Ordering,
    ) -> Result<Self::Value, Self::Value>;

    /// Returns `true` if `val` is zero (uninitialized).
    fn is_zero(val: Self::Value) -> bool;
    /// Returns `true` if `val` is odd (write in progress).
    fn is_odd(val: Self::Value) -> bool;
    /// Returns the next odd sequence number after `val`.
    fn next_odd(val: Self::Value) -> Self::Value;
    /// Returns the next non-zero even sequence number after `odd`.
    fn next_even_nonzero(odd: Self::Value) -> Self::Value;
}

impl sealed::Sealed for AtomicU32 {}

impl SeqCounter for AtomicU32 {
    type Value = u32;

    #[inline]
    fn load(&self, order: Ordering) -> u32 {
        AtomicU32::load(self, order)
    }

    #[inline]
    fn store(&self, val: u32, order: Ordering) {
        AtomicU32::store(self, val, order);
    }

    #[inline]
    fn compare_exchange(
        &self,
        current: u32,
        new: u32,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u32, u32> {
        AtomicU32::compare_exchange(self, current, new, success, failure)
    }

    #[inline]
    fn is_zero(val: u32) -> bool {
        val == 0
    }

    #[inline]
    fn is_odd(val: u32) -> bool {
        (val & 1) != 0
    }

    #[inline]
    fn next_odd(val: u32) -> u32 {
        val.wrapping_add(1) | 1
    }

    #[inline]
    fn next_even_nonzero(odd: u32) -> u32 {
        let next = odd.wrapping_add(1);
        if next == 0 { 2 } else { next }
    }
}

impl sealed::Sealed for AtomicU64 {}

impl SeqCounter for AtomicU64 {
    type Value = u64;

    #[inline]
    fn load(&self, order: Ordering) -> u64 {
        AtomicU64::load(self, order)
    }

    #[inline]
    fn store(&self, val: u64, order: Ordering) {
        AtomicU64::store(self, val, order);
    }

    #[inline]
    fn compare_exchange(
        &self,
        current: u64,
        new: u64,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u64, u64> {
        AtomicU64::compare_exchange(self, current, new, success, failure)
    }

    #[inline]
    fn is_zero(val: u64) -> bool {
        val == 0
    }

    #[inline]
    fn is_odd(val: u64) -> bool {
        (val & 1) != 0
    }

    #[inline]
    fn next_odd(val: u64) -> u64 {
        val.wrapping_add(1) | 1
    }

    #[inline]
    fn next_even_nonzero(odd: u64) -> u64 {
        let next = odd.wrapping_add(1);
        if next == 0 { 2 } else { next }
    }
}

/// Lightweight lock-free-reader sequence lock over an [`AtomicU32`] or [`AtomicU64`].
///
/// Even sequence numbers indicate a stable payload (with `0` optionally reserved for
/// "uninitialized / empty"); odd sequence numbers indicate a write in progress.
///
/// Writers must either be externally serialized (using [`begin_write`](Self::begin_write) /
/// [`write`](Self::write)) or coordinate via CAS (using
/// [`try_begin_write`](Self::try_begin_write) / [`try_write`](Self::try_write)).
/// All payload accesses inside the write and read closures must use atomic operations
/// (typically [`Ordering::Relaxed`]) so concurrent readers never cause a Rust data race.
///
/// ```
/// use std::sync::atomic::{AtomicU32, Ordering};
/// use peerparty_base::seqlock::SeqLock;
///
/// let seq = AtomicU32::new(0);
/// let x = AtomicU32::new(0);
/// let y = AtomicU32::new(0);
/// let lock = SeqLock::new(&seq);
///
/// // Empty when require_nonzero is true.
/// assert_eq!(lock.read_once(true, |_| x.load(Ordering::Relaxed)), None);
///
/// lock.write(|| {
///     x.store(10, Ordering::Relaxed);
///     y.store(20, Ordering::Relaxed);
/// });
///
/// let snap = lock.read_once(true, |_| {
///     (x.load(Ordering::Relaxed), y.load(Ordering::Relaxed))
/// });
/// assert_eq!(snap, Some((10, 20)));
/// ```
pub struct SeqLock<'a, C>(&'a C);

impl<C> Clone for SeqLock<'_, C> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C> Copy for SeqLock<'_, C> {}

impl<'a, C> SeqLock<'a, C> {
    /// Wraps an atomic sequence counter in a `SeqLock` view.
    #[inline]
    pub const fn new(seq: &'a C) -> Self {
        Self(seq)
    }
}

impl<C: SeqCounter> SeqLock<'_, C> {
    /// Begins a single-writer update by publishing the next odd sequence number followed
    /// by a `Release` fence so subsequent relaxed payload stores cannot reorder before
    /// the odd marker.
    ///
    /// The caller must be the sole concurrent writer (e.g. holding a mutex) and must
    /// finish with [`end_write`](Self::end_write).
    #[inline]
    pub fn begin_write(&self) -> C::Value {
        let odd = C::next_odd(self.0.load(Ordering::Relaxed));
        self.0.store(odd, Ordering::Relaxed);
        fence(Ordering::Release);
        odd
    }

    /// Attempts to begin a multi-writer update via a single CAS from an even sequence
    /// number to the next odd sequence number, followed by a `Release` fence.
    ///
    /// Returns `Some(odd)` on success (caller must finish with [`end_write`](Self::end_write)),
    /// or `None` if another writer is active or raced with this thread.
    #[inline]
    pub fn try_begin_write(&self) -> Option<C::Value> {
        let s = self.0.load(Ordering::Acquire);
        if C::is_odd(s) {
            return None;
        }
        let odd = C::next_odd(s);
        self.0
            .compare_exchange(s, odd, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        fence(Ordering::Release);
        Some(odd)
    }

    /// Completes a write begun with [`begin_write`](Self::begin_write) or
    /// [`try_begin_write`](Self::try_begin_write), publishing the next even non-zero
    /// sequence number with `Release` ordering (skipping `0` on wrap-around so written
    /// slots never alias an empty `0` sentinel).
    #[inline]
    pub fn end_write(&self, odd: C::Value) {
        self.0.store(C::next_even_nonzero(odd), Ordering::Release);
    }

    /// Runs a single-writer update `f` bracketed by [`begin_write`](Self::begin_write)
    /// and [`end_write`](Self::end_write). Always restores an even sequence number even
    /// if `f` unwinds.
    #[inline]
    pub fn write<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = WriteGuard {
            lock: self,
            odd: self.begin_write(),
        };
        f()
    }

    /// Attempts a multi-writer update `f` via [`try_begin_write`](Self::try_begin_write)
    /// and [`end_write`](Self::end_write). Returns `None` without running `f` if another
    /// writer is active or wins the CAS race. Always restores an even sequence number
    /// even if `f` unwinds.
    #[inline]
    pub fn try_write<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        let odd = self.try_begin_write()?;
        let _guard = WriteGuard { lock: self, odd };
        Some(f())
    }

    /// Reads once without spinning, returning `Some(out)` if the sequence number was
    /// even (and non-zero when `require_nonzero` is true) and unchanged across `f`.
    #[inline]
    pub fn read_once<T>(&self, require_nonzero: bool, f: impl FnOnce(C::Value) -> T) -> Option<T> {
        let seq = self.0.load(Ordering::Acquire);
        if (require_nonzero && C::is_zero(seq)) || C::is_odd(seq) {
            return None;
        }
        let out = f(seq);
        fence(Ordering::Acquire);
        (self.0.load(Ordering::Relaxed) == seq).then_some(out)
    }

    /// Like [`read_once`](Self::read_once), but short-circuits before the validation
    /// fence and sequence reload when `f` returns `None` (ideal for cache lookups that
    /// miss on the first key check).
    #[inline]
    pub fn try_read_once<T>(
        &self,
        require_nonzero: bool,
        f: impl FnOnce(C::Value) -> Option<T>,
    ) -> Option<T> {
        let seq = self.0.load(Ordering::Acquire);
        if (require_nonzero && C::is_zero(seq)) || C::is_odd(seq) {
            return None;
        }
        let out = f(seq)?;
        fence(Ordering::Acquire);
        (self.0.load(Ordering::Relaxed) == seq).then_some(out)
    }

    /// Spins up to `attempts` times while a writer is active or tears a read.
    ///
    /// Returns `None` immediately if `require_nonzero` is true and the sequence is `0`,
    /// or if `f` returns `None` during a consistent (untorn) read, or if `attempts` are
    /// exhausted.
    #[inline]
    pub fn read_retry<T>(
        &self,
        attempts: usize,
        require_nonzero: bool,
        mut f: impl FnMut(C::Value) -> Option<T>,
    ) -> Option<T> {
        for _ in 0..attempts {
            let seq = self.0.load(Ordering::Acquire);
            if require_nonzero && C::is_zero(seq) {
                return None;
            }
            if C::is_odd(seq) {
                std::hint::spin_loop();
                continue;
            }
            let out = f(seq);
            fence(Ordering::Acquire);
            if self.0.load(Ordering::Relaxed) == seq {
                return out;
            }
        }
        None
    }

    /// Returns `true` if `seq` is even and the counter still equals `seq` after an
    /// `Acquire` fence.
    #[inline]
    pub fn unchanged(&self, seq: C::Value) -> bool {
        fence(Ordering::Acquire);
        !C::is_odd(seq) && self.0.load(Ordering::Relaxed) == seq
    }
}

struct WriteGuard<'a, 'b, C: SeqCounter> {
    lock: &'b SeqLock<'a, C>,
    odd: C::Value,
}

impl<C: SeqCounter> Drop for WriteGuard<'_, '_, C> {
    #[inline]
    fn drop(&mut self) {
        self.lock.end_write(self.odd);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    use super::SeqLock;

    #[test]
    fn single_writer_u32_and_u64_round_trip() {
        let seq32 = AtomicU32::new(0);
        let a = AtomicU32::new(0);
        let b = AtomicU32::new(0);
        let lock = SeqLock::new(&seq32);

        assert_eq!(lock.read_once(true, |s| s), None);
        assert_eq!(
            lock.read_once(false, |s| (s, a.load(Ordering::Relaxed))),
            Some((0, 0))
        );
        assert_eq!(lock.read_retry(4, true, Some), None);

        lock.write(|| {
            a.store(11, Ordering::Relaxed);
            b.store(22, Ordering::Relaxed);
        });

        assert_eq!(
            lock.read_once(true, |s| (
                s,
                a.load(Ordering::Relaxed),
                b.load(Ordering::Relaxed)
            )),
            Some((2, 11, 22))
        );
        assert_eq!(
            lock.try_read_once(true, |_| {
                (a.load(Ordering::Relaxed) == 11).then_some(b.load(Ordering::Relaxed))
            }),
            Some(22)
        );
        assert_eq!(
            lock.try_read_once(true, |_| {
                (a.load(Ordering::Relaxed) == 99).then_some(b.load(Ordering::Relaxed))
            }),
            None
        );
        assert_eq!(
            lock.read_retry(4, true, |_| Some(
                a.load(Ordering::Relaxed) + b.load(Ordering::Relaxed)
            )),
            Some(33)
        );
        assert!(lock.unchanged(2));
        assert!(!lock.unchanged(1));
        assert!(!lock.unchanged(4));

        let seq64 = AtomicU64::new(0);
        let v64 = AtomicU64::new(0);
        let lock64 = SeqLock::new(&seq64);
        assert_eq!(
            lock64.read_once(true, |_| v64.load(Ordering::Relaxed)),
            None
        );
        lock64.write(|| v64.store(0x1234_5678_9ABC_DEF0, Ordering::Relaxed));
        assert_eq!(
            lock64.read_once(true, |s| (s, v64.load(Ordering::Relaxed))),
            Some((2, 0x1234_5678_9ABC_DEF0))
        );
        assert!(lock64.unchanged(2));
    }

    #[test]
    fn begin_end_write_blocks_readers_and_competing_writers() {
        let seq = AtomicU32::new(0);
        let lock = SeqLock::new(&seq);

        let odd = lock.begin_write();
        assert_eq!(odd, 1);
        assert_eq!(lock.read_once(false, |s| s), None);
        assert_eq!(lock.try_read_once(false, Some), None);
        assert_eq!(lock.read_retry(4, false, Some), None);
        assert!(!lock.unchanged(0));
        assert!(!lock.unchanged(1));
        assert_eq!(lock.try_begin_write(), None);
        assert_eq!(lock.try_write(|| 42), None);

        lock.end_write(odd);
        assert_eq!(lock.read_once(true, |s| s), Some(2));
        assert!(lock.unchanged(2));
        assert_eq!(lock.try_write(|| 42), Some(42));
        assert_eq!(lock.read_once(true, |s| s), Some(4));
    }

    #[test]
    fn wraparound_skips_zero() {
        let seq32 = AtomicU32::new(u32::MAX - 1);
        let lock32 = SeqLock::new(&seq32);
        lock32.write(|| {});
        assert_eq!(seq32.load(Ordering::Acquire), 2);
        assert_eq!(lock32.read_once(true, |s| s), Some(2));

        let seq64 = AtomicU64::new(u64::MAX - 1);
        let lock64 = SeqLock::new(&seq64);
        lock64.write(|| {});
        assert_eq!(seq64.load(Ordering::Acquire), 2);
        assert_eq!(lock64.read_once(true, |s| s), Some(2));
    }

    #[test]
    fn multi_threaded_stress_no_torn_reads_u32() {
        struct Shared {
            seq: AtomicU32,
            a: AtomicU32,
            b: AtomicU32,
            done: AtomicBool,
        }

        let shared = Arc::new(Shared {
            seq: AtomicU32::new(0),
            a: AtomicU32::new(0),
            b: AtomicU32::new(0),
            done: AtomicBool::new(false),
        });

        let start = Arc::new(std::sync::Barrier::new(4));
        let mut readers = Vec::new();
        for tid in 0..3u32 {
            let s = Arc::clone(&shared);
            let start = Arc::clone(&start);
            readers.push(std::thread::spawn(move || {
                let lock = SeqLock::new(&s.seq);
                let mut observed = 0usize;
                start.wait();
                while !s.done.load(Ordering::Acquire) {
                    let pair = if tid == 0 {
                        lock.read_retry(16, true, |_| {
                            Some((s.a.load(Ordering::Relaxed), s.b.load(Ordering::Relaxed)))
                        })
                    } else {
                        lock.read_once(true, |_| {
                            (s.a.load(Ordering::Relaxed), s.b.load(Ordering::Relaxed))
                        })
                    };
                    if let Some((a, b)) = pair {
                        let expected_b = a.wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A;
                        assert_eq!(b, expected_b, "torn read: a={a:#x} b={b:#x}");
                        observed += 1;
                    }
                }
                if observed == 0
                    && let Some((a, b)) = lock.read_retry(16, true, |_| {
                        Some((s.a.load(Ordering::Relaxed), s.b.load(Ordering::Relaxed)))
                    })
                {
                    let expected_b = a.wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A;
                    assert_eq!(b, expected_b, "torn read: a={a:#x} b={b:#x}");
                    observed += 1;
                }
                observed
            }));
        }

        let lock = SeqLock::new(&shared.seq);
        start.wait();
        let writes: u32 = if cfg!(miri) { 64 } else { 50_000 };
        for i in 1..=writes {
            let b = i.wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A;
            lock.write(|| {
                shared.a.store(i, Ordering::Relaxed);
                shared.b.store(b, Ordering::Relaxed);
            });
        }
        shared.done.store(true, Ordering::Release);

        let total: usize = readers.into_iter().map(|h| h.join().expect("reader")).sum();
        assert!(total > 0, "expected at least one successful lock-free read");
    }

    #[test]
    fn multi_threaded_multi_writer_try_write_u64() {
        struct Shared {
            seq: AtomicU64,
            a: AtomicU64,
            b: AtomicU64,
            done: AtomicBool,
        }

        let shared = Arc::new(Shared {
            seq: AtomicU64::new(0),
            a: AtomicU64::new(0),
            b: AtomicU64::new(0),
            done: AtomicBool::new(false),
        });

        let mut readers = Vec::new();
        for _ in 0..2 {
            let s = Arc::clone(&shared);
            readers.push(std::thread::spawn(move || {
                let lock = SeqLock::new(&s.seq);
                let mut observed = 0usize;
                while !s.done.load(Ordering::Acquire) {
                    if let Some((a, b)) = lock.try_read_once(true, |_| {
                        Some((s.a.load(Ordering::Relaxed), s.b.load(Ordering::Relaxed)))
                    }) {
                        assert_eq!(b, a ^ 0xDEAD_BEEF_CAFE_BABE, "torn multi-writer read");
                        observed += 1;
                    }
                }
                observed
            }));
        }

        let mut writers = Vec::new();
        for tid in 1..=4u64 {
            let s = Arc::clone(&shared);
            writers.push(std::thread::spawn(move || {
                let lock = SeqLock::new(&s.seq);
                let mut writes = 0usize;
                let iters: u64 = if cfg!(miri) { 64 } else { 10_000 };
                for i in 1..=iters {
                    let val = (tid << 32) | i;
                    if lock
                        .try_write(|| {
                            s.a.store(val, Ordering::Relaxed);
                            s.b.store(val ^ 0xDEAD_BEEF_CAFE_BABE, Ordering::Relaxed);
                        })
                        .is_some()
                    {
                        writes += 1;
                    }
                }
                writes
            }));
        }

        let total_writes: usize = writers.into_iter().map(|h| h.join().expect("writer")).sum();
        shared.done.store(true, Ordering::Release);
        let total_reads: usize = readers.into_iter().map(|h| h.join().expect("reader")).sum();
        assert!(total_writes > 0);
        assert!(total_reads > 0 || seq_written(&shared.seq));
    }

    fn seq_written(seq: &AtomicU64) -> bool {
        seq.load(Ordering::Acquire) >= 2
    }

    #[test]
    fn write_and_try_write_restore_even_seq_on_panic() {
        let seq = AtomicU32::new(0);
        let lock = SeqLock::new(&seq);

        let r1 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lock.write(|| panic!("write boom"));
        }));
        assert!(r1.is_err());
        assert_eq!(seq.load(Ordering::Acquire) & 1, 0);
        assert!(lock.read_once(true, |s| s).is_some());

        let r2 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = lock.try_write(|| -> () { panic!("try_write boom") });
        }));
        assert!(r2.is_err());
        assert_eq!(seq.load(Ordering::Acquire) & 1, 0);
        assert_eq!(lock.try_write(|| 42u32), Some(42));
    }
}
