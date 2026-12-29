//! Unit tests for `hid`.

use super::io::ex_take;
use super::*;

/// Files aren't devices, and aren't remembered: a game reading thousands of files
/// never fills `KNOWN`, pushing its controllers out.
#[test]
fn files_are_not_devices_and_not_kept() {
    use std::os::windows::io::AsRawHandle;
    let path = std::env::temp_dir().join(format!("peerparty-hid-test-{}.bin", std::process::id()));
    std::fs::write(&path, b"not a controller").unwrap();
    let files: Vec<std::fs::File> = (0..KNOWN_MAX + 8)
        .map(|_| std::fs::File::open(&path).unwrap())
        .collect();
    for f in &files {
        assert!(device_of(f.as_raw_handle() as usize).is_none());
    }
    let known = STATE.known.lock();
    assert!(
        !files
            .iter()
            .any(|f| known.iter().any(|(k, _)| *k == f.as_raw_handle() as usize)),
        "no file handle is kept"
    );
    drop(known);
    drop(files);
    let _ = std::fs::remove_file(&path);
}

/// While the overlay holds the controllers, a read of a held device gets the report
/// kept for it, the same each time, and only one that fits; a device with none kept
/// yet gets none (its first real read is kept).
#[test]
fn a_held_device_reads_its_kept_report() {
    let h = 0x7000_1234usize;
    let mut buf = [0u8; 8];
    assert_eq!(
        // SAFETY: `buf` is a valid writable 8-byte stack buffer.
        unsafe { serve_held(h, buf.as_mut_ptr(), 8) },
        None,
        "nothing kept yet"
    );
    let first = [1u8, 2, 3, 4];
    let mut got = first;
    hold(h, got.as_mut_ptr(), 4);
    // A later report is overwritten with the kept one.
    let mut later = [9u8, 9, 9, 9];
    hold(h, later.as_mut_ptr(), 4);
    assert_eq!(later, first);
    // SAFETY: `buf` is a valid writable 8-byte stack buffer.
    assert_eq!(unsafe { serve_held(h, buf.as_mut_ptr(), 8) }, Some(4));
    assert_eq!(&buf[..4], &first);
    let mut small = [0u8; 2];
    assert_eq!(
        // SAFETY: `small` is a valid writable 2-byte stack buffer.
        unsafe { serve_held(h, small.as_mut_ptr(), 2) },
        None,
        "doesn't fit"
    );
    // A larger completed read buffer gets the held report and zeroes trailing bytes.
    let mut larger = [7u8; 6];
    hold(h, larger.as_mut_ptr(), 6);
    assert_eq!(larger, [1, 2, 3, 4, 0, 0]);
    reopened(h);
    assert_eq!(
        // SAFETY: `buf` is a valid writable 8-byte stack buffer.
        unsafe { serve_held(h, buf.as_mut_ptr(), 8) },
        None,
        "cleared on reopen"
    );
}

/// `ex_pending` is bounded at 64 live entries without evicting already-armed `held_done`
/// callbacks: entries past 64 return `false` so `read_file_ex` passes the caller's routine
/// straight through, and forgetting a failed read frees its slot so its stale callback never fires.
#[test]
fn ex_pending_keeps_all_inflight_and_forgets_on_failure() {
    let _turn = crate::overlay::test_turn();
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    unsafe extern "system" fn count_done(_err: u32, _n: u32, _ol: *mut Overlapped) {
        CALLS.fetch_add(1, Ordering::Relaxed);
    }

    STATE.ex_pending.lock().clear();
    CALLS.store(0, Ordering::Relaxed);
    // SAFETY: `Overlapped` is a plain-old-data Win32 struct valid when zeroed.
    let mut ols: Vec<Overlapped> = (0..80).map(|_| unsafe { std::mem::zeroed() }).collect();
    for (i, ol) in ols[..64].iter_mut().enumerate() {
        assert!(ex_track(ol, 0x1000 + i, std::ptr::null_mut(), count_done));
    }
    // Entries beyond 64 must be refused rather than evicting any already-armed entry.
    for (i, ol) in ols[64..].iter_mut().enumerate() {
        assert!(!ex_track(ol, 0x1040 + i, std::ptr::null_mut(), count_done));
    }
    // Rejected entries were not tracked, so `held_done` does not run for them.
    for ol in &mut ols[64..] {
        // SAFETY: `ol` is a valid `Overlapped` pointer.
        unsafe { held_done(1, 0, ol) };
    }
    assert_eq!(CALLS.load(Ordering::Relaxed), 0);

    // Simulates `real.call(...) == 0`: forgetting a retained entry removes it so `held_done` won't fire.
    ex_forget(&mut ols[0]);
    // SAFETY: `&mut ols[0]` is a valid `Overlapped` pointer for this test callback.
    unsafe { held_done(1, 0, &mut ols[0]) };
    assert_eq!(CALLS.load(Ordering::Relaxed), 0);

    // Freed slot can be tracked again, and all 64 armed callbacks must fire.
    assert!(ex_track(
        &mut ols[0],
        0x1000,
        std::ptr::null_mut(),
        count_done
    ));
    for ol in &mut ols[..64] {
        // SAFETY: `ol` is a valid `Overlapped` pointer tracked above.
        unsafe { held_done(1, 0, ol) };
    }
    assert_eq!(CALLS.load(Ordering::Relaxed), 64);

    let p = STATE.ex_pending.lock();
    assert!(!ols.iter().any(|ol| {
        let ptr = ol as *const Overlapped as usize;
        p.iter().any(|(o, _, _, _)| *o == ptr)
    }));
}

#[test]
fn ex_track_rejects_overflow_and_allows_retrack_when_full() {
    let _turn = crate::overlay::test_turn();
    unsafe extern "system" fn noop(_err: u32, _bytes: u32, _ol: *mut Overlapped) {}

    STATE.ex_pending.lock().clear();
    // SAFETY: `Overlapped` is a plain-old-data Win32 struct valid when zeroed.
    let mut ols: Vec<Overlapped> = (0..66).map(|_| unsafe { std::mem::zeroed() }).collect();
    for (i, ol) in ols[..64].iter_mut().enumerate() {
        assert!(ex_track(ol, 0x2000 + i, std::ptr::null_mut(), noop));
    }

    // Re-tracking an already-present OVERLAPPED succeeds while at capacity.
    assert!(ex_track(&mut ols[0], 0x2100, std::ptr::null_mut(), noop));
    // A distinct OVERLAPPED is rejected without evicting slot 0 or slot 63.
    assert!(!ex_track(&mut ols[64], 0x2040, std::ptr::null_mut(), noop));

    // Completing slot 0 frees capacity for slot 64 while slot 63 remains tracked.
    let taken = ex_take(&mut ols[0]).expect("slot 0 must not be evicted");
    assert_eq!(taken.1, 0x2100);
    assert!(ex_track(&mut ols[64], 0x2040, std::ptr::null_mut(), noop));
    assert!(!ex_track(&mut ols[65], 0x2041, std::ptr::null_mut(), noop));

    assert!(ex_take(&mut ols[63]).is_some());
    assert!(ex_take(&mut ols[64]).is_some());
    assert!(ex_take(&mut ols[65]).is_none());
    STATE.ex_pending.lock().clear();
}

#[test]
fn track_pending_evicts_oldest_and_allows_retrack_when_full() {
    let _turn = crate::overlay::test_turn();
    {
        let mut p = STATE.pending.lock();
        p.clear();
        STATE.pending_any.store(false, Ordering::Release);
    }
    // SAFETY: `Overlapped` is a plain-old-data Win32 struct valid when zeroed.
    let mut ols: Vec<Overlapped> = (0..66).map(|_| unsafe { std::mem::zeroed() }).collect();
    for (i, ol) in ols[..64].iter_mut().enumerate() {
        track_pending(ol, 0x3000 + i, 0x4000 + i, true);
    }
    assert!(STATE.pending_any.load(Ordering::Acquire));

    // Re-tracking an already-present OVERLAPPED moves it to the back without growing or evicting.
    track_pending(&mut ols[0], 0x3100, 0x4100, false);
    // A distinct OVERLAPPED evicts the oldest entry (slot 1) instead of wedging the table.
    track_pending(&mut ols[64], 0x3040, 0x4040, true);

    {
        let p = STATE.pending.lock();
        assert_eq!(p.len(), 64);
        assert!(
            p.iter()
                .any(|&(o, h, b, s)| o == &ols[0] as *const Overlapped as usize
                    && h == 0x3100
                    && b == 0x4100
                    && !s)
        );
        assert!(
            !p.iter()
                .any(|&(o, _, _, _)| o == &ols[1] as *const Overlapped as usize)
        );
        assert!(
            p.iter()
                .any(|&(o, h, _, _)| o == &ols[63] as *const Overlapped as usize && h == 0x303F)
        );
        assert!(
            p.iter()
                .any(|&(o, h, _, _)| o == &ols[64] as *const Overlapped as usize && h == 0x3040)
        );
    }

    // Forgetting slot 0 frees capacity for slot 65 without evicting slot 2.
    super::io::forget(&mut ols[0]);
    track_pending(&mut ols[65], 0x3041, 0x4041, true);
    {
        let p = STATE.pending.lock();
        assert_eq!(p.len(), 64);
        assert!(
            p.iter()
                .any(|&(o, _, _, _)| o == &ols[2] as *const Overlapped as usize)
        );
        assert!(
            p.iter()
                .any(|&(o, h, _, _)| o == &ols[65] as *const Overlapped as usize && h == 0x3041)
        );
    }

    {
        let mut p = STATE.pending.lock();
        p.clear();
        STATE.pending_any.store(false, Ordering::Release);
    }
}

/// Closing the overlay clears overlay-held overlapped reads while keeping in-flight
/// cloaked standby reads tracked so they still receive resting bytes on completion.
#[test]
fn hidden_preserves_standby_pending_reads_and_devices_changed_clears_flags() {
    let _turn = crate::overlay::test_turn();
    {
        let mut p = STATE.pending.lock();
        p.clear();
        p.push_back((0x1111, 0xAAAA, 0x2000, false));
        p.push_back((0x2222, 0xBBBB, 0x3000, true));
        STATE.pending_any.store(true, Ordering::Release);
    }
    hidden();
    assert!(STATE.pending_any.load(Ordering::Acquire));
    {
        let mut p = STATE.pending.lock();
        assert!(p.iter().copied().eq([(0x2222, 0xBBBB, 0x3000, true)]));
        p.clear();
        STATE.pending_any.store(false, Ordering::Release);
    }

    STATE.gone.lock().push(0xCCCC);
    STATE.gone_any.store(true, Ordering::Release);
    STATE.known.lock().push_back((0xCCCC, None));
    STATE.known_any.store(true, Ordering::Release);
    devices_changed();
    assert!(!STATE.gone_any.load(Ordering::Acquire));
    assert!(!STATE.known_any.load(Ordering::Acquire));
}

#[test]
fn pending_vecdeque_evicts_oldest_and_swap_removes_back() {
    let _turn = crate::overlay::test_turn();
    let mut p = STATE.pending.lock();
    p.clear();
    for i in 0..65usize {
        if p.len() >= 64 {
            p.pop_front();
        }
        p.push_back((i, i + 100, i + 200, false));
    }
    assert_eq!(p.len(), 64);
    assert_eq!(p.front().copied(), Some((1, 101, 201, false)));
    assert_eq!(p.back().copied(), Some((64, 164, 264, false)));
    assert_eq!(p.swap_remove_back(0), Some((1, 101, 201, false)));
    assert_eq!(p.front().copied(), Some((64, 164, 264, false)));
    p.clear();
    STATE.pending_any.store(false, Ordering::Release);
}

/// Lock-free handle cache hits, misses, bucket eviction preferring `NonHid` over `Hid`,
/// sentinel rejection, and invalidation on `invalidate_handle`, `reopened`, and `devices_changed`.
#[test]
fn handle_cache_hit_miss_eviction_and_invalidation() {
    let _turn = crate::overlay::test_turn();
    handle_cache_clear();

    // Sentinel handles are never cached.
    handle_cache_put(0, HandleKind::NonHid);
    handle_cache_put(usize::MAX, HandleKind::Hid);
    assert_eq!(handle_cache_get(0), None);
    assert_eq!(handle_cache_get(usize::MAX), None);

    let h_file = 0x5100_0004usize;
    let h_pad = 0x5100_0008usize;
    assert_eq!(handle_cache_get(h_file), None);
    assert_eq!(handle_cache_get(h_pad), None);

    handle_cache_put(h_file, HandleKind::NonHid);
    handle_cache_put(h_pad, HandleKind::Hid);
    assert_eq!(handle_cache_get(h_file), Some(HandleKind::NonHid));
    assert_eq!(handle_cache_get(h_pad), Some(HandleKind::Hid));

    // Reclassifying the same handle updates in place.
    handle_cache_put(h_file, HandleKind::Hid);
    assert_eq!(handle_cache_get(h_file), Some(HandleKind::Hid));

    // Closing a handle drops its classification and bumps the cache epoch.
    let epoch_before = STATE.handle_cache.epoch.load(Ordering::Acquire);
    let verdict_epoch_before = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    invalidate_handle(h_file);
    assert_eq!(handle_cache_get(h_file), None);
    assert_ne!(
        STATE.handle_cache.epoch.load(Ordering::Acquire),
        epoch_before
    );
    // Invalidating a Hid entry also bumps STATE.verdict_cache.epoch.
    assert_ne!(
        STATE.verdict_cache.epoch.load(Ordering::Acquire),
        verdict_epoch_before
    );

    // `reopened` drops both handle cache and verdict epoch.
    let ve = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    reopened(h_pad);
    assert_eq!(handle_cache_get(h_pad), None);
    assert_ne!(STATE.verdict_cache.epoch.load(Ordering::Acquire), ve);

    // Fill a single bucket with 1 Hid handle + 16 NonHid handles: the Hid handle must
    // survive eviction because NonHid slots are evicted first.
    let target_bucket = handle_cache_bucket(0x5200_0004);
    let mut same_bucket = Vec::new();
    let mut cand = 0x5200_0004usize;
    while same_bucket.len() < HANDLE_CACHE_WAYS * 2 + 2 {
        if handle_cache_bucket(cand) == target_bucket {
            same_bucket.push(cand);
        }
        cand += 4;
    }
    let pinned_hid = same_bucket[0];
    handle_cache_put(pinned_hid, HandleKind::Hid);
    for &h in &same_bucket[1..] {
        handle_cache_put(h, HandleKind::NonHid);
    }
    assert_eq!(
        handle_cache_get(pinned_hid),
        Some(HandleKind::Hid),
        "active Hid handle should not be evicted by NonHid churn"
    );

    // `devices_changed` clears the entire handle cache.
    devices_changed();
    assert_eq!(handle_cache_get(pinned_hid), None);
}

/// Real disk file handles are classified as `NonHid`, cached in `HANDLE_CACHE`,
/// preserve `GetLastError()`, and clear cleanly on invalidation.
#[test]
fn classify_handle_caches_real_file_and_preserves_last_error() {
    use std::os::windows::io::AsRawHandle;
    let _turn = crate::overlay::test_turn();
    handle_cache_clear();

    let path = std::env::temp_dir().join(format!(
        "peerparty-hid-cache-test-{}.bin",
        std::process::id()
    ));
    std::fs::write(&path, b"cache test").unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let h = file.as_raw_handle() as usize;

    set_last_error(0x1234);
    assert_eq!(classify_handle(h), HandleKind::NonHid);
    assert_eq!(last_error(), 0x1234);
    assert_eq!(handle_cache_get(h), Some(HandleKind::NonHid));

    invalidate_handle(h);
    assert_eq!(handle_cache_get(h), None);
    assert_eq!(classify_handle(h), HandleKind::NonHid);
    assert_eq!(handle_cache_get(h), Some(HandleKind::NonHid));

    drop(file);
    invalidate_handle(h);
    let _ = std::fs::remove_file(&path);
}

/// Lock-free verdict cache hits, misses on stamp/epoch changes, and concurrent
/// read/write/invalidation stress without torn verdicts.
#[test]
fn verdict_cache_correctness_and_concurrency() {
    let _turn = crate::overlay::test_turn();
    handle_cache_clear();
    let epoch = STATE
        .verdict_cache
        .epoch
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    let h = 0x5300_0040usize;
    let stamp = 0xDEAD_BEEF_CAFE_0001u64;
    let hc_epoch = STATE.handle_cache.epoch.load(Ordering::Acquire);

    assert_eq!(verdict_cache_get(h, epoch, stamp), None);
    for (r, key) in [
        (Read::Real, 0x1111_2222_3333_4444u64),
        (Read::Held, 0),
        (Read::Standby, 0),
        (Read::Unplugged, 0),
    ] {
        verdict_cache_put(h, epoch, hc_epoch, stamp, r, key);
        assert_eq!(verdict_cache_get(h, epoch, stamp), Some((r, key)));
        assert_eq!(verdict_cache_get(h, epoch, stamp ^ 1), None);
        assert_eq!(verdict_cache_get(h, epoch.wrapping_add(1), stamp), None);
    }

    // Invalidating `h` must bump VERDICT_EPOCH even when `h` was evicted from HANDLE_CACHE.
    assert_eq!(handle_cache_get(h), None);
    let ve_before_close = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    invalidate_handle(h);
    let ve_after_close = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    assert_ne!(
        ve_before_close, ve_after_close,
        "invalidate_handle must bump verdict epoch when handle is in VERDICT_CACHE"
    );

    // Stale `hc_epoch` (e.g. concurrent CloseHandle during judge) must abort verdict_cache_put.
    let stale_hc_epoch = STATE
        .handle_cache
        .epoch
        .load(Ordering::Acquire)
        .wrapping_sub(1);
    verdict_cache_put(h, ve_after_close, stale_hc_epoch, stamp, Read::Real, 0x9999);
    assert_eq!(
        verdict_cache_get(h, ve_after_close, stamp),
        None,
        "stale hc_epoch must not publish into VERDICT_CACHE"
    );

    // `hidden()`, `reopened()`, and `devices_changed()` each bump STATE.verdict_cache.epoch.
    let e1 = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    hidden();
    let e2 = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    assert_ne!(e1, e2);
    reopened(h);
    let e3 = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    assert_ne!(e2, e3);
    devices_changed();
    let e4 = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    assert_ne!(e3, e4);

    // Concurrent writers, readers, and invalidators must never observe torn pairs.
    let stress_epoch = STATE
        .verdict_cache
        .epoch
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    let stress_stamp = 0xABCD_0123_4567_89EFu64;
    let handles: Vec<usize> = (0..16).map(|i| 0x5400_0004 + i * 4).collect();
    std::thread::scope(|s| {
        for t in 0..4usize {
            let hs = &handles;
            s.spawn(move || {
                for iter in 0..2000usize {
                    let h = hs[(iter + t) & 15];
                    let cur_hc = STATE.handle_cache.epoch.load(Ordering::Acquire);
                    if iter & 1 == 0 {
                        handle_cache_put(h, HandleKind::Hid);
                        verdict_cache_put(
                            h,
                            stress_epoch,
                            cur_hc,
                            stress_stamp,
                            Read::Real,
                            h as u64,
                        );
                    } else {
                        handle_cache_put(h, HandleKind::NonHid);
                        verdict_cache_put(
                            h,
                            stress_epoch,
                            cur_hc,
                            stress_stamp,
                            Read::Unplugged,
                            0,
                        );
                    }
                    if iter & 15 == 0 {
                        let _ = handle_cache_remove(h);
                    }
                    if let Some((r, key)) = verdict_cache_get(h, stress_epoch, stress_stamp) {
                        match r {
                            Read::Real => assert_eq!(key, h as u64, "torn own_key"),
                            Read::Unplugged => assert_eq!(key, 0, "torn unplugged own_key"),
                            _ => panic!("unexpected verdict {r:?}"),
                        }
                    }
                }
            });
        }
    });
    handle_cache_clear();
    STATE.verdict_cache.epoch.fetch_add(1, Ordering::AcqRel);
}
