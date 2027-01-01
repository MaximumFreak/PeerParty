use super::*;
use std::sync::Barrier;
use std::thread;
use std::time::Duration;

#[test]
fn fast_handle_map_inline_overflow_eviction_and_reuse() {
    let map = FastHandleMap::<4>::new();
    assert_eq!(map.get(0x10), None);
    assert_eq!(map.get(0), None);

    // Fill inline slots (4) plus overflow (3) plus sentinel key 0.
    for i in 1..=7usize {
        map.insert(0x100 + i, 0xA00 + (i % 2));
    }
    map.insert(0, 0x999);
    assert_eq!(map.get(0), Some(0x999));
    assert!(!map.is_in_fast_table(0));

    let fast_count = (1..=7usize)
        .filter(|i| map.is_in_fast_table(0x100 + i))
        .count();
    assert_eq!(fast_count, 4);
    for i in 1..=7usize {
        assert_eq!(map.get(0x100 + i), Some(0xA00 + (i % 2)));
    }

    // Update existing inline and overflow entries in place.
    map.insert(0x101, 0xBEEF);
    map.insert(0x107, 0xCAFE);
    assert_eq!(map.get(0x101), Some(0xBEEF));
    assert_eq!(map.get(0x107), Some(0xCAFE));

    // Evict one device's entries via retain_values and verify slot reuse.
    map.retain_values(|v| v != 0xA00);
    assert_eq!(map.get(0x102), None);
    assert_eq!(map.get(0x104), None);
    assert_eq!(map.get(0x106), None);
    assert_eq!(map.get(0x101), Some(0xBEEF));
    assert_eq!(map.get(0x107), Some(0xCAFE));

    map.insert(0x200, 0xD00);
    assert!(map.is_in_fast_table(0x200));
    assert_eq!(map.get(0x200), Some(0xD00));

    map.remove(0x200);
    assert_eq!(map.get(0x200), None);
    assert!(!map.is_in_fast_table(0x200));

    map.clear();
    assert_eq!(map.get(0), None);
    assert_eq!(map.get(0x101), None);
    assert_eq!(map.get(0x107), None);
}

#[test]
fn fast_handle_map_concurrent_readers_never_see_torn_pairs() {
    let map = Arc::new(FastHandleMap::<4>::new());
    let stop = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(5));

    let mut handles = Vec::new();
    for _ in 0..4 {
        let m = Arc::clone(&map);
        let s = Arc::clone(&stop);
        let b = Arc::clone(&start);
        handles.push(thread::spawn(move || {
            b.wait();
            while !s.load(Ordering::Relaxed) {
                for k in 1..=8usize {
                    if let Some(v) = m.get(k) {
                        // Writer always stores `k * 1000` for key `k`.
                        assert_eq!(v, k * 1000, "torn read for key {k}: got {v}");
                    }
                }
            }
        }));
    }

    start.wait();
    for round in 0..200usize {
        let k = (round % 8) + 1;
        map.insert(k, k * 1000);
        if round % 3 == 0 {
            map.remove(((round + 4) % 8) + 1);
        }
    }
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.join().expect("reader thread");
    }
}

#[test]
fn fast_dispatch_table_device_override_global_fallback_overflow_and_eviction() {
    let table = FastDispatchTable::<2, 4>::new();
    table.set_global(0, 0x1000);
    table.set_global(1, 0x1001);

    // No device -> global fallback.
    assert_eq!(table.get(None, 0), 0x1000);
    assert_eq!(table.get(Some(0xD1), 0), 0x1000);

    // Device 1 overrides slot 0 only; slot 1 falls back to global.
    table.set(Some(0xD1), 0, 0x2000);
    assert!(table.is_in_fast_table(0xD1));
    assert_eq!(table.get(Some(0xD1), 0), 0x2000);
    assert_eq!(table.get(Some(0xD1), 1), 0x1001);
    // `set(Some(_), ..)` does not clobber an already-populated global fallback.
    assert_eq!(table.get(None, 0), 0x1000);

    // Fill second inline slot and spill third device into overflow.
    table.set(Some(0xD2), 0, 0x3000);
    table.set(Some(0xD3), 0, 0x4000);
    assert!(table.is_in_fast_table(0xD2));
    assert!(!table.is_in_fast_table(0xD3));
    assert_eq!(table.get(Some(0xD1), 0), 0x2000);
    assert_eq!(table.get(Some(0xD2), 0), 0x3000);
    assert_eq!(table.get(Some(0xD3), 0), 0x4000);
    assert_eq!(table.get(Some(0xD3), 1), 0x1001);

    // Evict inline device 0xD1 and reuse its slot for 0xD4.
    table.remove_device(0xD1);
    assert!(!table.is_in_fast_table(0xD1));
    // Removed device falls back to global.
    assert_eq!(table.get(Some(0xD1), 0), 0x1000);

    table.set(Some(0xD4), 2, 0x5002);
    assert!(table.is_in_fast_table(0xD4));
    assert_eq!(table.get(Some(0xD4), 2), 0x5002);

    // Evict overflow device 0xD3.
    table.remove_device(0xD3);
    assert_eq!(table.get(Some(0xD3), 0), 0x1000);

    table.clear();
    assert_eq!(table.get(None, 0), 0);
    assert_eq!(table.get(Some(0xD4), 2), 0);
}

#[test]
fn fast_dispatch_table_multi_device_set_seeds_empty_global_without_clobbering() {
    let table = FastDispatchTable::<2, 2>::new();
    // First device lazily seeds the empty global fallback.
    table.set(Some(0xD1), 0, 0x2000);
    assert_eq!(table.get(None, 0), 0x2000);
    assert_eq!(table.get(Some(0xD1), 0), 0x2000);

    // Second device gets its own entry and does not clobber the global fallback.
    table.set(Some(0xD2), 0, 0x3000);
    assert_eq!(table.get(None, 0), 0x2000);
    assert_eq!(table.get(Some(0xD1), 0), 0x2000);
    assert_eq!(table.get(Some(0xD2), 0), 0x3000);

    // Explicit `None` update still overwrites the global fallback unconditionally.
    table.set(None, 0, 0x9000);
    assert_eq!(table.get(None, 0), 0x9000);
    assert_eq!(table.get(Some(0xD1), 0), 0x2000);
    assert_eq!(table.get(Some(0xD2), 0), 0x3000);
}

#[test]
fn fast_queue_submit_table_inline_overflow_owner_cleanup_and_locking() {
    let table = Arc::new(FastQueueSubmitTable::<3>::new());
    let fns_a = FastQueueFns {
        submit: 0xAA01,
        submit2: 0xAA02,
        submit2_khr: 0xAA03,
    };
    let fns_b = FastQueueFns {
        submit: 0xBB01,
        submit2: 0,
        submit2_khr: 0,
    };

    // 2 queues on owner A (inline), 1 queue on owner B (inline), 2 more on owner A (overflow).
    table.ensure(0x11, 0xA, false, fns_a);
    table.ensure(0x12, 0xA, false, fns_a);
    table.ensure(0x21, 0xB, false, fns_b);
    table.ensure(0x13, 0xA, false, fns_a);
    table.ensure(0x14, 0xA, false, fns_a);

    assert!(table.is_in_fast_table(0x11));
    assert!(table.is_in_fast_table(0x12));
    assert!(table.is_in_fast_table(0x21));
    assert!(!table.is_in_fast_table(0x13));
    assert!(!table.is_in_fast_table(0x14));

    // Cached function pointers and owner active flag propagate cleanly.
    let s11 = table.fast_slot(0x11).expect("0x11 in fast table");
    assert_eq!(s11.fn_submit_ptr() as usize, 0xAA01);
    assert_eq!(s11.fn_submit2_ptr() as usize, 0xAA02);
    assert_eq!(s11.fn_submit2_khr_ptr() as usize, 0xAA03);
    assert!(!s11.is_active());
    assert_eq!(s11.queue_family(), None);
    table.set_queue_family(0x11, 2);
    assert_eq!(s11.queue_family(), Some(2));
    table.set_queue_family(0x12, 0);
    assert_eq!(
        table.fast_slot(0x12).and_then(FastQueueSlot::queue_family),
        Some(0)
    );
    table.set_queue_family(0x13, 3);
    table.set_queue_family(0x999, 4);

    table.set_owner_active(0xA, true);
    assert!(s11.is_active());
    assert!(!table.fast_slot(0x21).expect("0x21").is_active());

    // `with_owner_locks` waits for an active per-queue lock on owner A (overflow queue too).
    let drained = Arc::new(AtomicBool::new(false));
    let t_clone = Arc::clone(&table);
    let d_clone = Arc::clone(&drained);
    let q13_lock = table.lock_for(0x13, 0xA, true, fns_a);
    let q13_guard = q13_lock.lock();
    let waiter = thread::spawn(move || {
        t_clone.with_owner_locks(0xA, || {
            d_clone.store(true, Ordering::Release);
        });
    });
    thread::sleep(Duration::from_millis(20));
    assert!(
        !drained.load(Ordering::Acquire),
        "with_owner_locks must wait for active overflow queue lock"
    );
    drop(q13_guard);
    waiter.join().expect("owner lock waiter");
    assert!(drained.load(Ordering::Acquire));

    // Clearing owner A frees A's inline & overflow slots without touching owner B.
    table.clear_owner(0xA);
    assert!(!table.is_in_fast_table(0x11));
    assert!(!table.is_in_fast_table(0x12));
    assert!(table.is_in_fast_table(0x21));

    // Freed inline slot is immediately reusable and does not retain stale queue_family.
    table.ensure(0x31, 0xC, false, FastQueueFns::default());
    assert!(table.is_in_fast_table(0x31));
    assert_eq!(
        table.fast_slot(0x31).and_then(FastQueueSlot::queue_family),
        None
    );

    // Zero sentinel never claims an inline slot.
    table.ensure(0, 0xC, false, FastQueueFns::default());
    assert!(!table.is_in_fast_table(0));
    table.remove_queues(&[0, 0x31]);
    assert!(!table.is_in_fast_table(0x31));
    assert!(table.is_in_fast_table(0x21));
    table.clear_owner(0xB);
    assert!(!table.is_in_fast_table(0x21));
}

#[test]
fn fast_queue_submit_table_serializes_same_queue_and_allows_distinct_queues() {
    let table = Arc::new(FastQueueSubmitTable::<4>::new());
    table.ensure(0x100, 1, true, FastQueueFns::default());
    table.ensure(0x200, 1, true, FastQueueFns::default());

    // Distinct queues run concurrently without blocking each other.
    let both = Arc::new(Barrier::new(2));
    let t1 = Arc::clone(&table);
    let b1 = Arc::clone(&both);
    let j1 = thread::spawn(move || {
        t1.with_lock(0x100, || {
            b1.wait();
        });
    });
    table.with_lock(0x200, || {
        both.wait();
    });
    j1.join().expect("distinct queue thread");

    // Same queue serializes across threads.
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let mut threads = Vec::new();
    for _ in 0..4 {
        let t = Arc::clone(&table);
        let a = Arc::clone(&active);
        let m = Arc::clone(&max_active);
        threads.push(thread::spawn(move || {
            for _ in 0..25 {
                t.with_lock(0x100, || {
                    let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = m.fetch_max(cur, Ordering::SeqCst);
                    thread::yield_now();
                    a.fetch_sub(1, Ordering::SeqCst);
                });
            }
        }));
    }
    for h in threads {
        h.join().expect("same queue thread");
    }
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
}

unsafe extern "C" fn dummy_c_fn() {}

unsafe extern "system" fn dummy_sys_fn() {}

#[test]
fn raw_proc_and_device_table_loaders_handle_complete_and_missing_symbols() {
    let dummy = dummy_sys_fn as *const () as raw::Pfn;
    // SAFETY: Test exercises dummy function pointer conversion matching ABI.
    assert!(unsafe { load_raw_proc_ptr::<unsafe extern "system" fn()>(0) }.is_none());
    let resolved: unsafe extern "system" fn() =
        // SAFETY: Test exercises dummy function pointer conversion matching ABI.
        unsafe { load_raw_proc_ptr(dummy) }.expect("non-zero raw proc");
    assert_eq!(resolved as *const () as usize, dummy);

    let via_get: unsafe extern "system" fn() =
        // SAFETY: Test exercises dummy function pointer lookup matching ABI.
        unsafe { load_raw_proc(|n| if n == c"vkTest" { dummy } else { 0 }, c"vkTest") }
            .expect("resolved via get");
    assert_eq!(via_get as *const () as usize, dummy);
    assert!(
        // SAFETY: Test exercises dummy function pointer lookup matching ABI.
        unsafe { load_raw_proc::<unsafe extern "system" fn()>(|_| 0, c"vkMissing") }.is_none()
    );

    // SAFETY: Test loader returns dummy function pointers of matching ABI size.
    let core = unsafe { RawDeviceCoreFns::load(|_| dummy) }.expect("all core fns");
    assert_eq!(core.submit as *const () as usize, dummy);
    assert_eq!(core.device_wait_idle as *const () as usize, dummy);

    let missing_core =
        // SAFETY: Test loader returns dummy function pointers of matching ABI size.
        unsafe { RawDeviceCoreFns::load(|n| if n == c"vkQueueSubmit" { 0 } else { dummy }) };
    assert!(missing_core.is_none());

    // SAFETY: Test loader returns dummy function pointers of matching ABI size.
    let gfx = unsafe { RawGfxPipelineFns::load(|_| dummy) }.expect("all gfx fns");
    assert_eq!(gfx.draw as *const () as usize, dummy);
    assert_eq!(gfx.push_raw as *const () as usize, dummy);

    let missing_gfx =
        // SAFETY: Test loader returns dummy function pointers of matching ABI size.
        unsafe { RawGfxPipelineFns::load(|n| if n == c"vkCmdDraw" { 0 } else { dummy }) };
    assert!(missing_gfx.is_none());
}

#[test]
fn c_proc_and_capture_device_loaders_handle_required_and_optional_symbols() {
    unsafe extern "C" fn mock_gipa(
        _: VkInstance,
        name: *const std::ffi::c_char,
    ) -> PfnVkVoidFunction {
        // SAFETY: Mock loader receives static C string literals from loader functions.
        let s = unsafe { CStr::from_ptr(name) };
        if s == c"vkCreateDevice" {
            // SAFETY: Test passes a valid `extern "C"` dummy function pointer.
            unsafe { as_void_fn(dummy_c_fn as *const ()) }
        } else {
            None
        }
    }

    unsafe extern "C" fn mock_gdpa_all(
        _: VkDevice,
        _: *const std::ffi::c_char,
    ) -> PfnVkVoidFunction {
        // SAFETY: Test passes a valid `extern "C"` dummy function pointer.
        unsafe { as_void_fn(dummy_c_fn as *const ()) }
    }

    unsafe extern "C" fn mock_gdpa_no_opts(
        _: VkDevice,
        name: *const std::ffi::c_char,
    ) -> PfnVkVoidFunction {
        // SAFETY: Mock loader receives static C string literals from loader functions.
        let s = unsafe { CStr::from_ptr(name) };
        if s == c"vkGetImageDrmFormatModifierPropertiesEXT" || s == c"vkGetFenceFdKHR" {
            None
        } else {
            // SAFETY: Test passes a valid `extern "C"` dummy function pointer.
            unsafe { as_void_fn(dummy_c_fn as *const ()) }
        }
    }

    unsafe extern "C" fn mock_gdpa_missing_req(
        _: VkDevice,
        name: *const std::ffi::c_char,
    ) -> PfnVkVoidFunction {
        // SAFETY: Mock loader receives static C string literals from loader functions.
        let s = unsafe { CStr::from_ptr(name) };
        if s == c"vkGetMemoryFdKHR" {
            None
        } else {
            // SAFETY: Test passes a valid `extern "C"` dummy function pointer.
            unsafe { as_void_fn(dummy_c_fn as *const ()) }
        }
    }

    assert!(
        // SAFETY: Mock `gipa`/`gdpa` callbacks return dummy function pointers for this test.
        unsafe {
            load_instance_proc::<unsafe extern "C" fn()>(
                mock_gipa,
                std::ptr::null_mut(),
                c"vkCreateDevice",
            )
        }
        .is_some()
    );
    assert!(
        // SAFETY: Mock `gipa`/`gdpa` callbacks return dummy function pointers for this test.
        unsafe {
            load_instance_proc::<unsafe extern "C" fn()>(
                mock_gipa,
                std::ptr::null_mut(),
                c"vkMissing",
            )
        }
        .is_none()
    );

    let full =
        // SAFETY: Mock `gipa`/`gdpa` callbacks return dummy function pointers for this test.
        unsafe { VkCaptureDeviceFns::load(mock_gdpa_all, std::ptr::null_mut()) }.expect("full");
    assert!(full.get_image_drm_format_modifier_properties.is_some());
    assert!(full.get_fence_fd.is_some());

    // SAFETY: Mock `gipa`/`gdpa` callbacks return dummy function pointers for this test.
    let no_opts = unsafe { VkCaptureDeviceFns::load(mock_gdpa_no_opts, std::ptr::null_mut()) }
        .expect("optional extensions may be absent");
    assert!(no_opts.get_image_drm_format_modifier_properties.is_none());
    assert!(no_opts.get_fence_fd.is_none());

    assert!(
        // SAFETY: Mock `gipa`/`gdpa` callbacks return dummy function pointers for this test.
        unsafe { VkCaptureDeviceFns::load(mock_gdpa_missing_req, std::ptr::null_mut()) }.is_none()
    );
}

#[test]
fn fast_dispatch_table_concurrent_readers_and_writers_stay_consistent() {
    let table = Arc::new(FastDispatchTable::<3, 4>::new());
    let stop = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(5));

    for idx in 0..4usize {
        table.set_global(idx, 0x10_0000 + idx);
    }

    let mut handles = Vec::new();
    for _ in 0..4 {
        let t = Arc::clone(&table);
        let s = Arc::clone(&stop);
        let b = Arc::clone(&start);
        handles.push(thread::spawn(move || {
            b.wait();
            while !s.load(Ordering::Relaxed) {
                for dev in 1..=6usize {
                    let pfn = t.get(Some(dev), 0);
                    // `set(Some(dev), ..)` preserves the already-seeded global fallback, so a
                    // reader sees either the initial global value or a valid device pointer.
                    let is_valid_dev_ptr =
                        (0x1000..=6 * 0x1000).contains(&pfn) && pfn.is_multiple_of(0x1000);
                    assert!(
                        is_valid_dev_ptr || pfn == 0x10_0000,
                        "unexpected pfn {pfn:#x} for dev {dev}"
                    );
                }
            }
        }));
    }

    start.wait();
    for round in 0..200usize {
        let dev = (round % 6) + 1;
        table.set(Some(dev), 0, dev * 0x1000);
        if round % 2 == 0 {
            table.remove_device(((round + 3) % 6) + 1);
        }
    }
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.join().expect("dispatch reader thread");
    }
}

#[test]
fn fast_queue_submit_table_concurrent_owner_churn_has_no_deadlocks() {
    let table = Arc::new(FastQueueSubmitTable::<2>::new());
    let start = Arc::new(Barrier::new(4));
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));

    let mut threads = Vec::new();
    for tid in 0..4usize {
        let t = Arc::clone(&table);
        let b = Arc::clone(&start);
        let a = Arc::clone(&active);
        let m = Arc::clone(&max_active);
        threads.push(thread::spawn(move || {
            b.wait();
            let owner = (tid % 2) + 1;
            let q = 0x100 + tid;
            for i in 0..40usize {
                t.ensure(q, owner, i % 2 == 0, FastQueueFns::default());
                if tid == 0 {
                    t.with_lock(q, || {
                        let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                        let _ = m.fetch_max(cur, Ordering::SeqCst);
                        thread::yield_now();
                        a.fetch_sub(1, Ordering::SeqCst);
                    });
                } else {
                    t.with_lock(q, || {});
                }
                t.set_owner_active(owner, i % 3 == 0);
                if i % 10 == 9 {
                    t.with_owner_locks(owner, || {});
                }
            }
        }));
    }

    for h in threads {
        h.join().expect("queue churn thread");
    }
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    table.clear_owner(1);
    table.clear_owner(2);
}

#[test]
fn fast_handle_map_retain_values_preserves_zero_sentinel_and_mixed_entries() {
    let map = FastHandleMap::<2>::new();
    map.insert(0, 7);
    map.insert(1, 7);
    map.insert(2, 8);
    map.insert(3, 7);
    map.insert(4, 8);

    map.retain_values(|v| v == 7);
    assert_eq!(map.get(0), Some(7));
    assert_eq!(map.get(1), Some(7));
    assert_eq!(map.get(2), None);
    assert_eq!(map.get(3), Some(7));
    assert_eq!(map.get(4), None);

    map.retain_values(|_| false);
    assert_eq!(map.get(0), None);
    assert_eq!(map.get(1), None);
    assert_eq!(map.get(3), None);
}
