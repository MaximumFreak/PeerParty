//! Lock-free per-slot seqlock cache for `real_xinput`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

/// Lock-free per-slot seqlock cache for `real_xinput` so 1000+ Hz WGI/DirectInput/GameInput
/// polling threads across multiple split-screen copies don't hammer the XInput kernel driver
/// or contend on a mutex.
pub(super) struct RealXInputCache {
    seq: AtomicU64,
    at_us: AtomicU64,
    present: AtomicBool,
    lo: AtomicU64,
    hi: AtomicU64,
}

impl RealXInputCache {
    pub(super) const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            at_us: AtomicU64::new(0),
            present: AtomicBool::new(false),
            lo: AtomicU64::new(0),
            hi: AtomicU64::new(0),
        }
    }

    /// Reads the cached state if `at_us` is non-zero and within `ttl_us` of `now_us`.
    /// Returns `None` on miss, expiry, or concurrent writer.
    pub(super) fn read(&self, now_us: u64, ttl_us: u64) -> Option<Option<[u8; 16]>> {
        let s1 = self.seq.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            return None;
        }
        let at_us = self.at_us.load(Ordering::Relaxed);
        let present = self.present.load(Ordering::Relaxed);
        let lo = self.lo.load(Ordering::Relaxed);
        let hi = self.hi.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let s2 = self.seq.load(Ordering::Relaxed);
        if s1 != s2 || at_us == 0 || now_us.saturating_sub(at_us) >= ttl_us {
            return None;
        }
        if !present {
            return Some(None);
        }
        let mut out = [0u8; 16];
        if let Some((a, b)) = out.split_at_mut_checked(8) {
            a.copy_from_slice(&lo.to_le_bytes());
            b.copy_from_slice(&hi.to_le_bytes());
        }
        Some(Some(out))
    }

    /// Publishes a new reading if no other writer holds the slot.
    pub(super) fn write(&self, at_us: u64, state: Option<[u8; 16]>) {
        let cur = self.seq.load(Ordering::Acquire);
        if cur & 1 != 0 {
            return;
        }
        if self
            .seq
            .compare_exchange(
                cur,
                cur.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        self.at_us.store(at_us, Ordering::Relaxed);
        match state {
            Some(buf) => {
                let lo = buf
                    .first_chunk::<8>()
                    .copied()
                    .map_or(0, u64::from_le_bytes);
                let hi = buf.last_chunk::<8>().copied().map_or(0, u64::from_le_bytes);
                self.lo.store(lo, Ordering::Relaxed);
                self.hi.store(hi, Ordering::Relaxed);
                self.present.store(true, Ordering::Relaxed);
            }
            None => {
                self.present.store(false, Ordering::Relaxed);
            }
        }
        self.seq.store(cur.wrapping_add(2), Ordering::Release);
    }

    /// Clears `at_us` to `0`, waiting briefly if another writer is mid-update.
    pub(super) fn invalidate(&self) {
        let mut cur = self.seq.load(Ordering::Acquire);
        loop {
            if cur & 1 != 0 {
                std::hint::spin_loop();
                cur = self.seq.load(Ordering::Acquire);
                continue;
            }
            match self.seq.compare_exchange_weak(
                cur,
                cur.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.at_us.store(0, Ordering::Relaxed);
                    self.present.store(false, Ordering::Relaxed);
                    self.seq.store(cur.wrapping_add(2), Ordering::Release);
                    return;
                }
                Err(actual) => cur = actual,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_xinput_cache_seqlock_read_write_invalidate() {
        let cache = RealXInputCache::new();
        assert_eq!(cache.read(100, 2_000), None);

        let sample: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        cache.write(1_000, Some(sample));
        assert_eq!(cache.read(1_500, 2_000), Some(Some(sample)));
        assert_eq!(cache.read(3_000, 2_000), None);

        cache.write(4_000, None);
        assert_eq!(cache.read(4_100, 2_000), Some(None));

        cache.invalidate();
        assert_eq!(cache.read(4_100, 2_000), None);

        // Odd seq simulates a concurrent writer: read misses and write skips without tearing.
        cache.seq.store(1, Ordering::Release);
        cache.write(5_000, Some(sample));
        assert_eq!(cache.seq.load(Ordering::Acquire), 1);
        assert_eq!(cache.read(5_000, 2_000), None);
    }
}
