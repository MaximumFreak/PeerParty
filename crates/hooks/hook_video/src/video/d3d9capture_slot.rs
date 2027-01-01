//! Active Direct3D 9 capture slot and key tracking.

/// Configuration key identifying a Direct3D 9 capture instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CaptureKey {
    pub(super) device: usize,
    pub(super) size: (u32, u32),
    pub(super) pixels: bool,
    pub(super) epoch: u64,
}

/// Active Direct3D 9 capture pipeline paired with the last failed `(device, size, pixels,
/// epoch)` key so a failed configuration isn't retried every frame.
pub(super) struct CaptureSlot<T> {
    pub(super) active: Option<T>,
    failed_for: Option<CaptureKey>,
    pub(super) seq: u64,
    pub(super) in_use_by: Option<std::thread::ThreadId>,
}

impl<T> CaptureSlot<T> {
    pub(super) const fn new() -> Self {
        Self {
            active: None,
            failed_for: None,
            seq: 0,
            in_use_by: None,
        }
    }

    pub(super) fn invalidate_if_stale(
        &mut self,
        key: CaptureKey,
        matches: impl FnOnce(CaptureKey, &T) -> bool,
    ) -> Option<T> {
        if self.active.as_ref().is_some_and(|c| !matches(key, c)) {
            self.active.take()
        } else {
            None
        }
    }

    pub(super) fn is_failed(&self, key: CaptureKey) -> bool {
        self.failed_for == Some(key)
    }

    pub(super) fn mark_failed(&mut self, key: CaptureKey) {
        self.failed_for = Some(key);
    }

    pub(super) fn clear_active_gen(&mut self) -> Option<T> {
        self.failed_for = None;
        self.seq = self.seq.wrapping_add(1);
        self.active.take()
    }

    pub(super) fn clear_active_gen_if(&mut self, predicate: impl FnOnce(&T) -> bool) -> Option<T> {
        if self.active.as_ref().is_some_and(predicate) {
            self.clear_active_gen()
        } else {
            None
        }
    }

    pub(super) fn clear_for_release(
        &mut self,
        wildcard: bool,
        other_in_use: bool,
        matches: impl FnOnce(&T) -> bool,
    ) -> Option<T> {
        if wildcard {
            return self.clear_active_gen();
        }
        let removed = self.clear_active_gen_if(matches);
        if removed.is_none() && self.active.is_none() && other_in_use {
            // An in-flight capture took `active` out; bump `seq` so it drops
            // its resources instead of re-inserting them before Reset.
            let _ = self.clear_active_gen();
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_active_gen_if_only_clears_matching_owner() {
        let mut slot = CaptureSlot::new();
        slot.active = Some(0x1000usize);
        let key = CaptureKey {
            device: 0x1000,
            size: (640, 480),
            pixels: false,
            epoch: 1,
        };
        slot.mark_failed(key);
        let seq_before = slot.seq;

        assert_eq!(slot.clear_active_gen_if(|&dev| dev == 0x2000), None);
        assert_eq!(slot.active, Some(0x1000));
        assert_eq!(slot.seq, seq_before);
        assert!(slot.is_failed(key));

        assert_eq!(slot.clear_active_gen_if(|&dev| dev == 0x1000), Some(0x1000));
        assert_eq!(slot.active, None);
        assert_eq!(slot.seq, seq_before.wrapping_add(1));
        assert!(!slot.is_failed(key));
    }

    #[test]
    fn clear_for_release_bumps_seq_when_in_flight_capture_is_taken() {
        let mut slot: CaptureSlot<usize> = CaptureSlot::new();
        let key = CaptureKey {
            device: 0x1000,
            size: (640, 480),
            pixels: false,
            epoch: 1,
        };
        slot.mark_failed(key);
        let seq_before = slot.seq;

        assert_eq!(
            slot.clear_for_release(false, true, |&dev| dev == 0x1000),
            None
        );
        assert_eq!(slot.seq, seq_before.wrapping_add(1));
        assert!(!slot.is_failed(key));
    }
}
