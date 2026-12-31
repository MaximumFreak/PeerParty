use super::*;

fn block() -> Box<RingHeader> {
    // SAFETY: `RingHeader` contains only atomic integer fields; all-zero bytes are valid.
    let b: Box<RingHeader> = Box::new(unsafe { std::mem::zeroed() });
    b.init();
    b
}

#[test]
fn nothing_until_published() {
    let r = block();
    assert!(r.valid());
    assert_eq!(r.published(), None);
    assert_eq!(r.take(1), None);
    assert_eq!(r.reading.load(Ordering::SeqCst), NONE);
    assert_eq!(r.pick(1, |_| true), Some(0));
    assert!(!r.sync_active());
    assert!(!r.set_flag(FLAG_SYNC_WANTED, true));
    assert!(!r.sync_active(), "needs compositor live too");
    assert!(!r.set_flag(FLAG_COMPOSITOR_LIVE, true));
    assert!(r.sync_active());
    assert!(r.pace_active());
    assert!(r.set_flag(FLAG_COMPOSITOR_LIVE, false));
    assert!(!r.sync_active());
    assert!(!r.pace_active());
    assert!(!r.hidden());
    assert!(!r.set_flag(FLAG_HIDDEN, true));
    assert!(r.hidden() && r.pace_active());
    assert!(r.set_flag(FLAG_HIDDEN, false));
    assert!(!r.pace_active());
    r.set_pace_us(16_667);
    assert_eq!(r.pace_us(), 16_667);
    assert!(r.pace_active());
    r.set_pace_us(0);
    assert!(!r.pace_active());
    assert_eq!(r.sync_divisor(), 1);
    r.set_sync_divisor(2);
    assert_eq!(r.sync_divisor(), 2);
    r.set_sync_divisor(3);
    assert_eq!(r.sync_divisor(), 3);
    r.set_sync_divisor(0);
    assert_eq!(r.sync_divisor(), 1);
}

/// The hook never writes the slot published last or the one sampled, and moves on to
/// the free one.
#[test]
fn the_hook_writes_around_the_compositor() {
    let r = block();
    assert_eq!(r.publish(1, 0, 10), 0);
    assert_eq!(r.pick(1, |_| true), Some(1), "not the newest");
    let p = r.take(1).unwrap();
    assert_eq!((p.slot, p.seq, p.ready), (0, 0, 10));
    assert_eq!(r.publish(1, 1, 11), 1);
    // Slot 0 is sampled, slot 1 is newest: slot 2 is the one left.
    assert_eq!(r.pick(1, |_| true), Some(2));
    r.release(1, 0, 5);
    let p = r.take(1).unwrap();
    assert_eq!(p.slot, 1);
    // Slot 0's release isn't done on the compositor's GPU yet: slot 2.
    assert_eq!(r.pick(1, |v| v < 5), Some(2));
    r.publish(1, 2, 12);
    // 1 sampled, 2 newest, 0 still in use on the GPU: skip the frame.
    assert_eq!(r.pick(1, |v| v < 5), None);
    assert_eq!(r.pick(1, |v| v <= 5), Some(0));
}

/// A new generation's slots don't collide with the old one's sampling.
#[test]
fn generations_stand_apart() {
    let r = block();
    r.publish(1, 2, 0);
    r.take(1).unwrap();
    assert_eq!(r.take(2), None, "no frame of generation 2 yet");
    // Generation 2: the compositor samples slot 2 of generation 1, which is free here.
    assert_eq!(r.pick(2, |_| true), Some(0));
    r.publish(2, 0, 3);
    assert_eq!(r.pick(2, |_| true), Some(1));
    assert_eq!(
        r.take(2).map(|p| (p.generation, p.slot, p.ready)),
        Some((2, 0, 3))
    );
    assert_eq!(r.take(1), None, "the newest is generation 2's");
}

/// A resize makes a new set whose release fence starts again at 0: the old set's high
/// release values don't hold its slots (they did, forever: the pane froze on the old
/// set's last frame).
#[test]
fn a_new_generation_isnt_held_by_the_old_ones_releases() {
    let r = block();
    for (slot, value) in [(0, 598), (1, 599), (2, 600)] {
        r.publish(1, slot, 0);
        r.take(1).unwrap();
        r.release(1, slot, value);
    }
    assert_eq!(
        r.pick(1, |v| v == 0),
        None,
        "generation 1 still waits on its own fence"
    );
    assert_eq!(
        r.pick(2, |v| v == 0),
        Some(0),
        "generation 2 isn't held by generation 1's values"
    );
    r.publish(2, 0, 1);
    r.take(2).unwrap();
    r.release(2, 0, 1);
    r.publish(2, 1, 2);
    r.take(2).unwrap();
    r.release(2, 1, 2);
    // Slot 0 waits on generation 2's fence now (value 1), slot 1 is sampled, slot 2
    // only holds a generation-1 release.
    assert_eq!(r.pick(2, |v| v == 0), Some(2));
    r.publish(2, 2, 3);
    r.take(2).unwrap();
    r.release(2, 2, 3);
    assert_eq!(
        r.pick(2, |v| v == 0),
        None,
        "both other slots wait on generation 2's fence"
    );
    assert_eq!(r.pick(2, |v| v <= 1), Some(0));
}

/// A copy published later (by another thread) still holds its slot: the next frame
/// doesn't pick it again while it's being written.
#[test]
fn a_slot_still_being_copied_isnt_picked_again() {
    let r = block();
    assert_eq!(r.pick(1, |_| true), Some(0));
    assert_eq!(
        r.pick(1, |_| true),
        Some(0),
        "plain pick doesn't know the copy is under way"
    );
    assert_eq!(r.pick_except(1, |_| true, |s| s == 0), Some(1));
    assert_eq!(r.pick_except(1, |_| true, |s| s <= 1), Some(2));
    r.publish(1, 0, 0);
    assert_eq!(
        r.pick_except(1, |_| true, |s| s == 1),
        Some(2),
        "not the newest, not the one in flight"
    );
    assert_eq!(
        r.pick_except(1, |_| true, |s| s >= 1),
        None,
        "every slot busy: the frame isn't copied"
    );
}

#[test]
fn pixel_files_are_whole_pages_per_slot() {
    assert_eq!(slot_bytes(1920 * 4, 1080), Some(1920 * 4 * 1080));
    assert_eq!(slot_bytes(64 * 4, 3), Some(4096));
    assert_eq!(pixels_size(64 * 4, 17), Some(3 * 8192));
    assert_eq!(slot_bytes(0, 1080), None, "an empty frame");
    assert_eq!(slot_bytes(64, 0), None);
    if usize::BITS == 32 {
        assert_eq!(slot_bytes(u32::MAX, 2), None, "too big to address");
    } else {
        assert_eq!(pixels_size(u32::MAX, u32::MAX), None, "too big to address");
    }
    assert_eq!(bytes_per_pixel(87), Some(4));
    assert_eq!(bytes_per_pixel(10), Some(8));
    assert_eq!(bytes_per_pixel(90), None, "pixels are typed");
}

#[test]
fn sequences_wrap_in_24_bits() {
    let r = block();
    r.published.store(pack(7, 0xff_ffff, 1), Ordering::SeqCst);
    assert_eq!(r.publish(7, 2, 0), 0);
    assert_eq!(unpack(pack(u32::MAX, 5, 2)), Some((u32::MAX, 5, 2)));
    assert_eq!(unpack(pack(0, 5, 2)), None, "generation 0 is nothing");
    assert_eq!(unpack(pack(1, 5, 3)), None, "slot out of the ring");
}

/// Both sides racing on real threads: while the compositor holds a slot it took, the
/// hook never writes into it (each write bumps that slot's counter, which the
/// compositor checks stayed put until it lets the slot go).
#[test]
fn racing_sides_never_share_a_slot() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    let r: Arc<Box<RingHeader>> = Arc::new(block());
    let writes: Arc<[AtomicU64; SLOTS]> = Arc::new(Default::default());
    let stop = Arc::new(AtomicBool::new(false));
    let (r2, w2, s2) = (r.clone(), writes.clone(), stop.clone());
    let compositor = std::thread::spawn(move || {
        let mut frames = 0u32;
        while !s2.load(Ordering::SeqCst) {
            let Some(p) = r2.take(1) else { continue };
            let before = w2[p.slot].load(Ordering::SeqCst);
            for _ in 0..50 {
                std::hint::spin_loop();
            }
            assert_eq!(
                w2[p.slot].load(Ordering::SeqCst),
                before,
                "slot {} written while sampled",
                p.slot
            );
            frames += 1;
        }
        frames
    });
    let mut written = 0u32;
    for _ in 0..if cfg!(miri) { 64 } else { 200_000 } {
        if let Some(s) = r.pick(1, |_| true) {
            writes[s].fetch_add(1, Ordering::SeqCst);
            r.publish(1, s, 0);
            written += 1;
        }
    }
    stop.store(true, Ordering::SeqCst);
    assert!(compositor.join().unwrap() > 0);
    assert!(written > 0);
}

#[test]
fn take_ready_keeps_previous_reading_slot_pinned_when_unready() {
    let r = block();
    r.publish(1, 0, 1);
    let first = r
        .take_ready(1, |ready| ready <= 1)
        .expect("ready frame taken");
    assert_eq!(first.slot, 0);
    assert_eq!(r.reading.load(Ordering::SeqCst), 1 << 32);

    r.publish(1, 1, 2);
    let still = r
        .take_ready(1, |ready| ready <= 1)
        .expect("keeps already-ready slot 0");
    assert_eq!(still.slot, 0);
    assert_eq!(
        r.reading.load(Ordering::SeqCst),
        1 << 32,
        "unready frame must not unpin slot 0"
    );
    assert_ne!(
        r.pick(1, |_| true),
        Some(0),
        "hook must not overwrite still-pinned slot 0"
    );

    let second = r
        .take_ready(1, |ready| ready <= 2)
        .expect("now-ready frame taken");
    assert_eq!(second.slot, 1);
    assert_eq!(r.reading.load(Ordering::SeqCst), (1 << 32) | 1);
}

#[test]
fn pipelined_in_flight_frame_does_not_starve_completed_slot() {
    let r = block();
    // Frame 1 in slot 0 completes and is taken by the compositor.
    assert_eq!(r.pick_ready(1, |_| true, |v| v == 0, |_| false), Some(0));
    r.publish(1, 0, 1);
    let f1 = r.take_ready(1, |v| v <= 1).expect("frame 1");
    assert_eq!((f1.slot, f1.seq), (0, 0));

    // Frame 2 in slot 1 and Frame 3 in slot 2 are both pipelined in flight (done == 1).
    assert_eq!(r.pick_ready(1, |_| true, |v| v <= 1, |_| false), Some(1));
    r.publish(1, 1, 2);
    assert_eq!(r.pick_ready(1, |_| true, |v| v <= 1, |_| false), Some(2));
    r.publish(1, 2, 3);
    // All 3 slots are busy (slot 0 displayed, slots 1 & 2 in flight).
    assert_eq!(r.pick_ready(1, |_| true, |v| v <= 1, |_| false), None);
    assert_eq!(
        r.inspect_slots(1, 1),
        (Some((0, 0)), Some(2)),
        "earliest pending is 2, not 3"
    );

    // Frame 2 finishes while Frame 3 is STILL in flight (done == 2):
    // hook protects slot 1 until compositor takes it, and compositor takes slot 1!
    assert_eq!(r.pick_ready(1, |_| true, |v| v <= 2, |_| false), None);
    assert_eq!(r.inspect_slots(1, 2), (Some((1, 1)), Some(3)));
    let f2 = r
        .take_ready(1, |v| v <= 2)
        .expect("frame 2 taken despite frame 3 in flight");
    assert_eq!((f2.slot, f2.seq, f2.ready), (1, 1, 2));
    assert_eq!(r.reading.load(Ordering::SeqCst), (1 << 32) | 1);

    // Old slot 0 is now free for Frame 4!
    assert_eq!(r.pick_ready(1, |_| true, |v| v <= 2, |_| false), Some(0));

    // Frame 3 finishes (done == 3) -> compositor takes slot 2.
    assert_eq!(r.inspect_slots(1, 3), (Some((2, 2)), None));
    let f3 = r.take_ready(1, |v| v <= 3).expect("frame 3 taken");
    assert_eq!((f3.slot, f3.seq, f3.ready), (2, 2, 3));
}

#[test]
fn peek_and_peek_ready_do_not_mutate_reading() {
    let r = block();
    r.publish(1, 0, 1);
    let owner = r.take_ready(1, |v| v <= 1).expect("owner took slot 0");
    assert_eq!((owner.slot, owner.seq), (0, 0));
    let pinned = r.reading.load(Ordering::SeqCst);
    assert_eq!(pinned, 1 << 32);

    // Newer frame published in slot 1 (ready = 2).
    r.publish(1, 1, 2);
    let p_ready = r.peek_ready(1, |v| v <= 1).expect("peek_ready sees slot 0");
    assert_eq!((p_ready.slot, p_ready.seq), (0, 0));
    assert_eq!(
        r.reading.load(Ordering::SeqCst),
        pinned,
        "peek_ready must not mutate reading"
    );

    let p_latest = r
        .peek_published(1)
        .expect("peek_published sees newest slot 1");
    assert_eq!((p_latest.slot, p_latest.seq), (1, 1));
    assert_eq!(
        r.reading.load(Ordering::SeqCst),
        pinned,
        "peek_published must not mutate reading"
    );
}

#[test]
fn perf_summary_packs_and_unpacks_with_zero_default() {
    let r = block();
    assert_eq!(r.perf_summary(), None);
    r.set_perf_summary(16_667, 22_400, 31_800, 1_250);
    let s = r.perf_summary().expect("summary populated");
    assert!((s.avg_ms - 16.7).abs() < 0.15, "{s:?}");
    assert!((s.p99_ms - 22.4).abs() < 0.15, "{s:?}");
    assert!((s.max_ms - 31.8).abs() < 0.15, "{s:?}");
    assert!((s.jitter_ms - 1.3).abs() < 0.15, "{s:?}");
}

#[test]
fn dmabuf_active_flag_round_trips() {
    let r = block();
    assert!(!r.dmabuf_active());
    assert!(!r.set_flag(FLAG_DMABUF_ACTIVE, true));
    assert!(r.dmabuf_active());
    assert!(
        !r.pace_active(),
        "DMA-BUF capture flag does not enable pacing"
    );
    assert!(r.set_flag(FLAG_DMABUF_ACTIVE, true));
    assert!(r.set_flag(FLAG_DMABUF_ACTIVE, false));
    assert!(!r.dmabuf_active());
}

#[test]
fn take_ready_does_not_repin_previous_slot_after_unpinning_on_race() {
    let r = block();
    r.publish(1, 0, 1);
    let f0 = r.take_ready(1, |v| v <= 1).expect("slot 0 taken");
    assert_eq!(f0.slot, 0);
    r.publish(1, 1, 2);

    // Simulate a concurrent resize (generation 2) happening right as `take_ready`
    // switches `reading` from slot 0 to slot 1: `take_ready` must clear `reading`
    // to `NONE` rather than re-pinning the unpinned previous slot.
    let mut fired = false;
    let got = r.take_ready(1, |v| {
        if v == 2 && !fired {
            fired = true;
            // Invalidate slot 1 and advance to generation 2 before the Dekker re-check.
            r.slot_frame[1].store(0, Ordering::SeqCst);
            r.publish(2, 0, 1);
        }
        v <= 2
    });
    assert_eq!(got, None);
    assert_eq!(r.reading.load(Ordering::SeqCst), NONE);
}

#[test]
fn pick_ready_restores_slot_frame_when_reading_races_onto_slot() {
    let r = block();
    // Publish all three slots so `start = (2 + 1) % 3 = 0` picks slot 0 first.
    r.publish(1, 0, 1);
    r.publish(1, 1, 2);
    r.publish(1, 2, 3);
    r.release(1, 0, 5);
    let orig_s0 = r.slot_frame[0].load(Ordering::SeqCst);
    assert_ne!(orig_s0, 0);

    // Pin `reading` onto slot 0 inside `released_done` (after `find_free_slot` loaded
    // `sampled == None`) to simulate a compositor racing onto slot 0 before
    // `pick_ready`'s Dekker re-check.
    let raced = std::sync::atomic::AtomicBool::new(false);
    let picked = r.pick_ready(
        1,
        |_| {
            if !raced.swap(true, Ordering::SeqCst) {
                r.reading.store(1u64 << 32, Ordering::SeqCst);
            }
            true
        },
        |_| true,
        |_| false,
    );
    assert!(raced.load(Ordering::SeqCst));
    assert_eq!(picked, Some(1));
    assert_eq!(
        r.slot_frame[0].load(Ordering::SeqCst),
        orig_s0,
        "slot_frame[0] must be restored when reading races onto slot 0"
    );
}
