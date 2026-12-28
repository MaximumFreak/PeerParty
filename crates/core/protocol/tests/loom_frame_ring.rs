//! Deterministic `loom` model-checking tests for `peerparty_protocol::frame_ring`.
//!
//! Run with:
//! `RUSTFLAGS="--cfg loom" cargo test --locked -p peerparty_protocol --test loom_frame_ring`

#![cfg(loom)]

use loom::sync::Arc;
use loom::thread;
use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN, RingHeader, SLOTS};

#[test]
fn publish_take_pick_never_reuses_actively_sampled_slot() {
    loom::model(|| {
        let hdr = Arc::new(RingHeader::new_for_loom());
        let generation = 1u32;

        // Seed slot 0 as published so the compositor has a valid frame to sample.
        let _ = hdr.publish(generation, 0, 0);

        let h_comp = Arc::clone(&hdr);
        let compositor = thread::spawn(move || {
            let taken = h_comp.take(generation);
            if let Some(p) = taken {
                assert_eq!(p.generation, generation);
                assert!(p.slot < SLOTS);
                // While `reading` holds `p.slot`, hook `pick` must never select it.
                Some(p.slot)
            } else {
                None
            }
        });

        let h_hook = Arc::clone(&hdr);
        let hook = thread::spawn(move || h_hook.pick(generation, |_| true));

        let sampled = compositor.join().unwrap_or(None);
        let picked = hook.join().unwrap_or(None);

        if let (Some(s), Some(p)) = (sampled, picked) {
            assert_ne!(
                s, p,
                "hook must not pick the slot the compositor is actively sampling"
            );
        }
    });
}

#[test]
fn concurrent_set_flag_preserves_independent_bits() {
    loom::model(|| {
        let hdr = Arc::new(RingHeader::new_for_loom());

        let h1 = Arc::clone(&hdr);
        let t1 = thread::spawn(move || {
            let _ = h1.set_flag(FLAG_COMPOSITOR_LIVE, true);
        });

        let h2 = Arc::clone(&hdr);
        let t2 = thread::spawn(move || {
            let _ = h2.set_flag(FLAG_HIDDEN, true);
        });

        let _ = t1.join();
        let _ = t2.join();

        assert!(hdr.hidden(), "FLAG_HIDDEN update must not be lost");
        assert!(
            hdr.set_flag(FLAG_COMPOSITOR_LIVE, false),
            "FLAG_COMPOSITOR_LIVE update must not be lost"
        );
    });
}

#[test]
fn concurrent_pace_seq_increments_are_atomic() {
    loom::model(|| {
        let hdr = Arc::new(RingHeader::new_for_loom());

        let h1 = Arc::clone(&hdr);
        let t1 = thread::spawn(move || h1.bump_pace_seq());

        let h2 = Arc::clone(&hdr);
        let t2 = thread::spawn(move || h2.bump_pace_seq());

        let _ = t1.join();
        let _ = t2.join();

        assert_eq!(hdr.pace_seq(), 2);
    });
}
