use super::*;

#[test]
fn fast_queue_table_register_lookup_hit_miss_and_submit_hooks() {
    let mut env = VirtualHookTestGuard::new();
    let dev_key: usize = 0xFEED_1000_0001;
    let mut fake_dev_obj: usize = dev_key;
    let mut fake_q1_obj: usize = dev_key;
    let mut fake_q2_obj: usize = dev_key;
    let mut fake_q_unreg_obj: usize = dev_key;
    let fake_dev = (&mut fake_dev_obj as *mut usize).cast::<c_void>();
    let fake_q1 = (&mut fake_q1_obj as *mut usize).cast::<c_void>();
    let fake_q2 = (&mut fake_q2_obj as *mut usize).cast::<c_void>();
    let fake_q_unreg = (&mut fake_q_unreg_obj as *mut usize).cast::<c_void>();

    env.set_mock_queues(fake_q1, fake_q2);

    let state = make_submit_test_device(fake_dev as usize, dev_key);
    env.register_device(dev_key, Arc::clone(&state));

    // Register via get_device_queue and get_device_queue2.
    let mut out_q1: vk::VkQueue = ptr::null_mut();
    // SAFETY: Calling hook with valid mock device and output pointer.
    unsafe { get_device_queue(fake_dev, 0, 0, &mut out_q1) };
    assert_eq!(out_q1, fake_q1);
    assert!(is_in_fast_queue_table(fake_q1 as usize));

    let q2_info = vk::VkDeviceQueueInfo2 {
        s_type: 0,
        p_next: ptr::null(),
        flags: 0,
        queue_family_index: 1,
        queue_index: 0,
    };
    let mut out_q2: vk::VkQueue = ptr::null_mut();
    // SAFETY: Calling hook with valid mock device, info, and output pointer.
    unsafe { get_device_queue2(fake_dev, &q2_info, &mut out_q2) };
    assert_eq!(out_q2, fake_q2);
    assert!(is_in_fast_queue_table(fake_q2 as usize));
    assert!(!is_in_fast_queue_table(fake_q_unreg as usize));

    // Virtual swapchain flag propagates to fast slots and queue families are cached.
    state.set_has_virtual_swapchain(true);
    let slot1 = fast_queue_slot(fake_q1 as usize).expect("q1 in fast table");
    assert!(slot1.is_active());
    assert_eq!(slot1.queue_family(), Some(0));
    assert_eq!(
        fast_queue_slot(fake_q2 as usize)
            .and_then(peerparty_vk_proto::vk_dispatch::FastQueueSlot::queue_family),
        Some(1)
    );

    // Temporarily remove device from DEVICES to prove queue_submit* hits the fast table
    // without touching DEVICES.
    devices().write().remove(&dev_key);
    assert_eq!(
        // SAFETY: Calling submit hooks with valid mock queues and zero submits.
        unsafe { queue_submit(fake_q1, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        // SAFETY: Calling submit2 hook with valid mock queue and zero submits.
        unsafe { queue_submit2(fake_q1, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(
        // SAFETY: Calling submit2_khr hook with valid mock queue and zero submits.
        unsafe { queue_submit2_khr(fake_q2, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(env.submit_calls(), 1);
    assert_eq!(env.submit2_calls(), 1);
    assert_eq!(env.submit2_khr_calls(), 1);

    // Unregistered queue misses the fast table and fails when absent from DEVICES,
    // then succeeds via DEVICES fallback once restored.
    assert_eq!(
        // SAFETY: Calling submit hook with valid mock queue and zero submits.
        unsafe { queue_submit(fake_q_unreg, 0, ptr::null(), 0) },
        vk::VK_ERROR_INITIALIZATION_FAILED
    );
    devices().write().insert(dev_key, Arc::clone(&state));
    assert_eq!(
        // SAFETY: Calling submit hook with valid mock queue and zero submits.
        unsafe { queue_submit(fake_q_unreg, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(env.submit_calls(), 2);

    // destroy_device clears all fast slots owned by this device.
    // SAFETY: Destroying mock device registered in this test.
    unsafe { destroy_device(fake_dev, ptr::null()) };
    assert!(!is_in_fast_queue_table(fake_q1 as usize));
    assert!(!is_in_fast_queue_table(fake_q2 as usize));
    assert!(!is_in_fast_queue_table(fake_q_unreg as usize));
}

#[test]
fn fast_queue_table_overflow_fallback_and_slot_reuse() {
    let mut env = VirtualHookTestGuard::new();
    let dev_key: usize = 0xFEED_2000_0001;
    let total = FAST_QUEUE_SLOTS + 4;
    let mut queue_objs = vec![dev_key; total];
    let queues: Vec<vk::VkQueue> = queue_objs
        .iter_mut()
        .map(|o| (o as *mut usize).cast::<c_void>())
        .collect();

    let state = make_submit_test_device(0, dev_key);
    state.set_has_virtual_swapchain(true);
    env.register_device(dev_key, Arc::clone(&state));

    for &q in &queues {
        state.ensure_queue_lock(q);
    }

    let fast_count = queues
        .iter()
        .filter(|&&q| is_in_fast_queue_table(q as usize))
        .count();
    let overflow_count = total - fast_count;
    assert!(fast_count > 0, "expected queues to claim fast table slots");
    assert!(
        fast_count <= FAST_QUEUE_SLOTS,
        "cannot exceed fixed fast slot count"
    );
    assert!(
        overflow_count >= 4,
        "queues beyond FAST_QUEUE_SLOTS must spill into overflow map"
    );

    // Overflow queue still works via DEVICES fallback and serializes concurrent submits.
    let overflow_q = *queues
        .iter()
        .find(|&&q| !is_in_fast_queue_table(q as usize))
        .expect("at least one overflow queue");
    assert_eq!(
        // SAFETY: Calling submit hook with valid mock queue and zero submits.
        unsafe { queue_submit(overflow_q, 0, ptr::null(), 0) },
        vk::VK_SUCCESS
    );
    assert_eq!(env.submit_calls(), 1);

    let overflow_addr = overflow_q as usize;
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let start = Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let s = Arc::clone(&state);
        let active = Arc::clone(&active);
        let max_active = Arc::clone(&max_active);
        let start = Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            start.wait();
            for _ in 0..20 {
                let qlock = s.queue_lock(overflow_addr as vk::VkQueue);
                let _g = qlock.lock();
                let prev = active.fetch_add(1, Ordering::SeqCst);
                max_active.fetch_max(prev + 1, Ordering::SeqCst);
                std::thread::yield_now();
                active.fetch_sub(1, Ordering::SeqCst);
            }
        }));
    }
    for h in handles {
        h.join().expect("overflow worker completed");
    }
    assert_eq!(max_active.load(Ordering::SeqCst), 1);

    // Clearing the device frees all its fast slots for immediate reuse.
    devices().write().remove(&dev_key);
    clear_fast_queues_for_device(dev_key);
    for &q in &queues {
        assert!(!is_in_fast_queue_table(q as usize));
    }

    let reused_key: usize = 0xFEED_2000_0002;
    env.track_device_key(reused_key);
    let reused_state = make_submit_test_device(0, reused_key);
    let reused_q = 0xFEED_2999usize as vk::VkQueue;
    reused_state.ensure_queue_lock(reused_q);
    assert!(
        is_in_fast_queue_table(reused_q as usize),
        "freed fast slot must be reusable after device cleanup"
    );
}

#[test]
fn fast_queue_table_destroy_device_clears_only_owning_device() {
    let mut env = VirtualHookTestGuard::new();
    let key_a: usize = 0xFEED_3000_0001;
    let key_b: usize = 0xFEED_3000_0002;
    let mut dev_a_obj: usize = key_a;
    let mut dev_b_obj: usize = key_b;
    let dev_a = (&mut dev_a_obj as *mut usize).cast::<c_void>();
    let dev_b = (&mut dev_b_obj as *mut usize).cast::<c_void>();

    let state_a = make_submit_test_device(dev_a as usize, key_a);
    let state_b = make_submit_test_device(dev_b as usize, key_b);
    env.register_device(key_a, Arc::clone(&state_a));
    env.register_device(key_b, Arc::clone(&state_b));

    let qa = 0xFEED_3101usize as vk::VkQueue;
    let qb = 0xFEED_3201usize as vk::VkQueue;
    state_a.ensure_queue_lock(qa);
    state_b.ensure_queue_lock(qb);
    assert!(is_in_fast_queue_table(qa as usize));
    assert!(is_in_fast_queue_table(qb as usize));

    // SAFETY: Destroying mock device A registered in this test.
    unsafe { destroy_device(dev_a, ptr::null()) };
    assert!(!is_in_fast_queue_table(qa as usize));
    assert!(
        is_in_fast_queue_table(qb as usize),
        "destroying device A must not clear device B's fast queue slots"
    );

    // SAFETY: Destroying mock device B registered in this test.
    unsafe { destroy_device(dev_b, ptr::null()) };
    assert!(!is_in_fast_queue_table(qb as usize));
}
