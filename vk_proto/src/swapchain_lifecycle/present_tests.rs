use super::tests::{MockAcquireDriver, MockPoolBackend, MockPresentBackend};
use super::*;
use crate::vk_ffi::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
use peerparty_protocol::frame_ring::SLOTS;

#[test]
fn drive_present_batch_handles_virtual_only_mixed_and_wait_consumption() {
    let waits = [100u64, 101u64];

    // 1. Virtual-only batch with two virtual swapchains: first consumes waits and signals
    // a chaining semaphore, second receives that 1 semaphore.
    let mut backend = MockPresentBackend {
        virtual_outcomes: vec![
            (
                1,
                PresentVirtualOutcome {
                    result: VK_SUCCESS,
                    consumed_waits: true,
                    next_semaphore: Some(500),
                },
            ),
            (
                2,
                PresentVirtualOutcome {
                    result: VK_SUBOPTIMAL_KHR,
                    consumed_waits: true,
                    next_semaphore: None,
                },
            ),
        ],
        virtual_calls: Vec::new(),
        real_calls: Vec::new(),
        real_result: VK_SUCCESS,
    };
    let scs = [1u64, 2u64];
    let imgs = [0u32, 1u32];
    let mut per_results = [0i32; 2];
    let v_items = [
        PresentBatchItem {
            batch_index: 0,
            swapchain: 1,
            image_index: 0,
        },
        PresentBatchItem {
            batch_index: 1,
            swapchain: 2,
            image_index: 1,
        },
    ];
    // SAFETY: Mock pointers are valid test arrays matching `swapchain_count`.
    let res = unsafe {
        drive_present_batch(
            &v_items,
            &[],
            scs.as_ptr(),
            imgs.as_ptr(),
            per_results.as_mut_ptr(),
            waits.len() as u32,
            waits.as_ptr(),
            &mut backend,
        )
    };
    assert_eq!(res, VK_SUBOPTIMAL_KHR);
    assert_eq!(per_results, [VK_SUCCESS, VK_SUBOPTIMAL_KHR]);
    assert!(backend.real_calls.is_empty());
    assert_eq!(backend.virtual_calls[0].1, 2);
    assert!(backend.virtual_calls[0].2);
    assert_eq!(backend.virtual_calls[1].1, 1);
    assert!(!backend.virtual_calls[1].2);

    // 2. Mixed batch where virtual fails without consuming waits -> real swapchain
    // receives the original wait semaphores.
    let mut mixed = MockPresentBackend {
        virtual_outcomes: vec![(
            10,
            PresentVirtualOutcome {
                result: VK_ERROR_OUT_OF_DATE_KHR,
                consumed_waits: false,
                next_semaphore: None,
            },
        )],
        virtual_calls: Vec::new(),
        real_calls: Vec::new(),
        real_result: VK_SUCCESS,
    };
    let mixed_scs = [10u64, 20u64];
    let mixed_imgs = [0u32, 3u32];
    let mut mixed_results = [0i32; 2];
    let mixed_v = [PresentBatchItem {
        batch_index: 0,
        swapchain: 10,
        image_index: 0,
    }];
    // SAFETY: Mock pointers are valid test arrays matching `swapchain_count`.
    let res = unsafe {
        drive_present_batch(
            &mixed_v,
            &[1],
            mixed_scs.as_ptr(),
            mixed_imgs.as_ptr(),
            mixed_results.as_mut_ptr(),
            waits.len() as u32,
            waits.as_ptr(),
            &mut mixed,
        )
    };
    assert_eq!(res, VK_ERROR_OUT_OF_DATE_KHR);
    assert_eq!(mixed_results, [VK_ERROR_OUT_OF_DATE_KHR, VK_SUCCESS]);
    assert_eq!(mixed.real_calls.len(), 1);
    assert_eq!(mixed.real_calls[0], (vec![20], vec![3], 2));

    // 3. Mixed batch where virtual consumes waits without next_semaphore -> real swapchain
    // receives 0 wait semaphores.
    let mut consumed = MockPresentBackend {
        virtual_outcomes: vec![(
            10,
            PresentVirtualOutcome {
                result: VK_SUCCESS,
                consumed_waits: true,
                next_semaphore: None,
            },
        )],
        virtual_calls: Vec::new(),
        real_calls: Vec::new(),
        real_result: VK_SUBOPTIMAL_KHR,
    };
    let consumed_imgs = [1u32, 2u32];
    // SAFETY: Mock pointers are valid test arrays matching `swapchain_count`.
    let res = unsafe {
        drive_present_batch(
            &mixed_v,
            &[1],
            mixed_scs.as_ptr(),
            consumed_imgs.as_ptr(),
            std::ptr::null_mut(),
            waits.len() as u32,
            waits.as_ptr(),
            &mut consumed,
        )
    };
    assert_eq!(res, VK_SUBOPTIMAL_KHR);
    assert_eq!(consumed.real_calls.len(), 1);
    assert_eq!(consumed.real_calls[0], (vec![20], vec![2], 0));
}

#[test]
fn double_present_and_invalid_index_guards_reject_unacquired_slots() {
    let mut core: VirtualSwapchainCore<u64, u64, u64> = VirtualSwapchainCore::with_extent(
        vec![100, 200, 300],
        SwapchainExtent::new(1280, 720),
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        false,
    );
    let mut backend = MockPoolBackend::new();

    // Presenting before acquiring is rejected.
    assert!(!core.check_presentable(0, false));
    assert!(
        core.prepare_present(&mut backend, 0, 0, 0x1, false)
            .is_none()
    );
    assert!(backend.created.is_empty());

    // Out-of-bounds indices are rejected without mutating present_seq.
    assert!(!core.check_presentable(3, false));
    assert!(
        core.prepare_present(&mut backend, 99, 0, 0x1, false)
            .is_none()
    );
    core.complete_present(99, true, true, true);
    assert_eq!(core.present_seq(), 0);

    // Normal acquire -> present succeeds, then immediate double-present fails.
    let s0 = core.try_acquire(false, |_| false, |_| false).unwrap();
    assert!(core.check_presentable(s0, false));
    let plan = core
        .prepare_present(&mut backend, s0, 0, 0x1, false)
        .expect("acquired slot is presentable");
    assert_eq!(plan.slot_idx, s0);
    core.complete_present(s0, true, false, false);
    assert_eq!(core.present_seq(), 1);

    // Double-present on s0 without re-acquiring is rejected.
    assert!(!core.check_presentable(s0, false));
    assert!(
        core.prepare_present(&mut backend, s0, 0, 0x1, false)
            .is_none()
    );
    assert_eq!(core.present_seq(), 1);
}

#[test]
fn extent_clamping_image_count_clamping_and_resize_transition() {
    assert!(!SwapchainExtent::new(0, 720).is_valid());
    assert!(!SwapchainExtent::new(1280, 0).is_valid());
    assert!(!SwapchainExtent::new(MAX_VIRTUAL_SWAPCHAIN_DIMENSION + 1, 720).is_valid());
    assert!(SwapchainExtent::new(1920, 1080).is_valid());

    let min = SwapchainExtent::new(320, 240);
    let max = SwapchainExtent::new(3840, 2160);
    assert_eq!(
        SwapchainExtent::new(100, 5000).clamp(min, max),
        SwapchainExtent::new(320, 2160)
    );
    // Reversed min/max never panics.
    assert_eq!(SwapchainExtent::new(500, 500).clamp(max, min), max);
    assert_eq!(
        SwapchainExtent::new(0, MAX_VIRTUAL_SWAPCHAIN_DIMENSION + 50).clamped_to_virtual_bounds(),
        SwapchainExtent::new(1, MAX_VIRTUAL_SWAPCHAIN_DIMENSION)
    );

    assert_eq!(clamp_virtual_image_count(0, SLOTS), Some(SLOTS));
    assert_eq!(clamp_virtual_image_count(2, SLOTS), Some(SLOTS));
    assert_eq!(clamp_virtual_image_count(SLOTS as u32, SLOTS), Some(SLOTS));
    assert_eq!(clamp_virtual_image_count(SLOTS as u32 + 1, SLOTS), None);
    assert_eq!(clamp_virtual_image_count(1, 0), None);

    // Resize transition retires when extent changes, ignores matching extent.
    let mut core: VirtualSwapchainCore<u64, u64, u64> = VirtualSwapchainCore::with_extent(
        vec![1, 2, 3],
        SwapchainExtent::new(1280, 720),
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        false,
    );
    assert!(core.matches_extent(SwapchainExtent::new(1280, 720)));
    assert!(!core.on_resize(SwapchainExtent::new(1280, 720)));
    assert_eq!(core.status(), SwapchainStatus::Optimal);
    assert_eq!(core.present_result(true), VK_SUCCESS);
    assert_eq!(core.present_result(false), VK_ERROR_OUT_OF_DATE_KHR);

    core.mark_suboptimal();
    assert_eq!(core.present_result(true), VK_SUBOPTIMAL_KHR);
    assert_eq!(core.present_result(false), VK_ERROR_OUT_OF_DATE_KHR);

    assert!(core.on_resize(SwapchainExtent::new(1920, 1080)));
    assert!(core.is_retired());
    assert_eq!(core.status(), SwapchainStatus::OutOfDate);
    assert_eq!(core.present_result(true), VK_ERROR_OUT_OF_DATE_KHR);
}

#[test]
fn generation_wait_timeouts_and_idempotent_teardown_bookkeeping() {
    let mut next_gen = 0u32;
    assert_eq!(next_swapchain_generation(&mut next_gen), 1);
    assert_eq!(next_gen, 2);
    let mut wrap_gen = u32::MAX;
    assert_eq!(next_swapchain_generation(&mut wrap_gen), u32::MAX);
    assert_eq!(wrap_gen, 1);

    assert!(!should_allow_busy_fallback(0, Duration::from_millis(100)));
    assert!(!should_allow_busy_fallback(
        1_000_000,
        Duration::from_millis(SLOT_WAIT_CAP_MS - 1)
    ));
    assert!(should_allow_busy_fallback(
        1_000_000,
        Duration::from_millis(SLOT_WAIT_CAP_MS)
    ));

    let now = Instant::now();
    assert_eq!(capped_poll_timeout_ms(None, now, 5), Some(5));
    assert_eq!(
        capped_poll_timeout_ms(Some(now + Duration::from_millis(50)), now, 5),
        Some(5)
    );
    assert_eq!(
        capped_poll_timeout_ms(Some(now + Duration::from_micros(100)), now, 5),
        Some(1)
    );
    assert_eq!(capped_poll_timeout_ms(Some(now), now, 5), None);
    assert_eq!(
        capped_poll_timeout_ms(now.checked_sub(Duration::from_millis(1)), now, 5),
        None
    );

    let cap = now + Duration::from_millis(20);
    assert_eq!(capped_wait_timeout_ns(None, cap, now), 20_000_000);
    assert_eq!(
        capped_wait_timeout_ns(Some(now + Duration::from_millis(5)), cap, now),
        5_000_000
    );
    assert_eq!(
        capped_wait_timeout_ns(Some(now + Duration::from_millis(50)), cap, now),
        20_000_000
    );
    assert_eq!(capped_wait_timeout_ns(Some(now), cap, now), 0);

    // In-flight counts and idempotent destroy_with.
    let mut sc: VirtualSwapchainCore<u64, u64, u64> = VirtualSwapchainCore::with_extent(
        vec![10, 20, 30],
        SwapchainExtent::new(800, 600),
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        false,
    );
    let mut pool_backend = MockPoolBackend::new();
    let s0 = sc.try_acquire(false, |_| false, |_| false).unwrap();
    let _ = sc
        .prepare_present(&mut pool_backend, s0, 0, 0x1, false)
        .unwrap();
    sc.complete_present(s0, true, true, true);
    let s1 = sc.try_acquire(false, |_| false, |_| false).unwrap();
    let counts = sc.in_flight_counts();
    assert!(counts.any());
    assert_eq!(
        counts,
        InFlightCounts {
            acquired: 1,
            gpu_pending: 1,
            host_busy: 1,
        }
    );
    assert_eq!(s1, 1);

    let mut destroy_calls = 0usize;
    sc.destroy_with(&mut pool_backend, |imgs| {
        destroy_calls += 1;
        assert_eq!(imgs, &[10, 20, 30]);
    });
    assert!(sc.is_destroyed());
    assert!(sc.is_retired());
    assert!(!sc.in_flight_counts().any());
    assert_eq!(sc.try_acquire(false, |_| false, |_| true), None);
    assert!(!sc.check_presentable(s1, false));

    // Second destroy_with is a no-op.
    sc.destroy_with(&mut pool_backend, |_| {
        destroy_calls += 1;
    });
    assert_eq!(destroy_calls, 1);
}

#[test]
fn out_of_order_releases_stale_gpu_reclaim_and_interleaved_present_batch() {
    let mut sc: VirtualSwapchainCore<u64, u64, u64> = VirtualSwapchainCore::with_extent(
        vec![10, 20, 30],
        SwapchainExtent::new(1280, 720),
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        false,
    );
    let mut pool_backend = MockPoolBackend::new();

    // Reclaiming GPU slots before any command pool exists passes None for cmd_entry.
    let mut seen_pre_pool = Vec::new();
    sc.reclaim_gpu_slots(|idx, entry| {
        seen_pre_pool.push((idx, entry));
        true
    });
    assert!(seen_pre_pool.is_empty());

    // Acquire and present all 3 slots so all are Submitted (gpu_pending + host_busy).
    for expected in 0..3 {
        let slot = sc
            .try_acquire(false, |_| false, |_| false)
            .expect("free slot");
        assert_eq!(slot, expected);
        let plan = sc
            .prepare_present(&mut pool_backend, slot, 0, 0x11, false)
            .expect("present plan");
        assert_eq!(plan.slot_idx, expected);
        sc.complete_present(slot, true, true, true);
    }
    assert_eq!(
        sc.in_flight_counts(),
        InFlightCounts {
            acquired: 0,
            gpu_pending: 3,
            host_busy: 3,
        }
    );

    // Reclaim GPU only on slots 2 and 0 (out of order); cmd_entries are populated.
    let mut seen_entries = Vec::new();
    sc.reclaim_gpu_slots(|idx, entry| {
        seen_entries.push((idx, entry));
        idx != 1
    });
    assert_eq!(
        seen_entries,
        vec![(0, Some(100)), (1, Some(101)), (2, Some(102))]
    );
    assert_eq!(sc.phase(0), Some(SlotPhase::Presented));
    assert_eq!(sc.phase(1), Some(SlotPhase::Submitted));
    assert_eq!(sc.phase(2), Some(SlotPhase::Presented));

    // Out-of-order host releases: release slot 2 first, duplicate release is harmless.
    sc.mark_host_released(2);
    sc.mark_host_released(2);
    assert_eq!(sc.try_acquire(false, |_| false, |_| false), Some(2));
    // Next cursor wrapped to 0; releasing slot 0 makes it the immediate next acquire.
    sc.mark_host_released(0);
    assert_eq!(sc.try_acquire(false, |_| false, |_| false), Some(0));

    // Drive acquire with multi-wait recovery into VK_SUBOPTIMAL_KHR with both sem + fence.
    let mut out = u32::MAX;
    let mut driver = MockAcquireDriver::new(vec![
        AcquireAttempt::Wait(10),
        AcquireAttempt::Wait(20),
        AcquireAttempt::Acquired {
            slot_idx: 2,
            status: VK_SUBOPTIMAL_KHR,
            signal_ctx: 77,
        },
    ]);
    assert_eq!(
        // SAFETY: Test passes a valid writable `&mut out` stack variable.
        unsafe { drive_acquire(&mut driver, u64::MAX, 0xAA, 0xBB, &mut out) },
        VK_SUBOPTIMAL_KHR
    );
    assert_eq!(out, 2);
    assert_eq!(driver.wait_calls, vec![10, 20]);
    assert_eq!(driver.sync_calls, vec![(77, 0xAA, 0xBB)]);
    assert!(driver.cancelled.is_empty());

    // Interleaved 3-swapchain batch [virtual(0), real(1), virtual(2)] scatters results
    // to exact batch indices and propagates worst-case VkResult.
    let waits = [900u64];
    let scs = [1u64, 2u64, 3u64];
    let imgs = [0u32, 1u32, 2u32];
    let mut per_results = [0i32; 3];
    let v_items = [
        PresentBatchItem {
            batch_index: 0,
            swapchain: 1,
            image_index: 0,
        },
        PresentBatchItem {
            batch_index: 2,
            swapchain: 3,
            image_index: 2,
        },
    ];
    let mut batch_backend = MockPresentBackend {
        virtual_outcomes: vec![
            (
                1,
                PresentVirtualOutcome {
                    result: VK_SUBOPTIMAL_KHR,
                    consumed_waits: true,
                    next_semaphore: Some(901),
                },
            ),
            (
                3,
                PresentVirtualOutcome {
                    result: VK_ERROR_OUT_OF_DATE_KHR,
                    consumed_waits: true,
                    next_semaphore: Some(902),
                },
            ),
        ],
        virtual_calls: Vec::new(),
        real_calls: Vec::new(),
        real_result: VK_SUCCESS,
    };
    // SAFETY: Mock swapchain, index, and result pointers are valid test arrays.
    let batch_res = unsafe {
        drive_present_batch(
            &v_items,
            &[1],
            scs.as_ptr(),
            imgs.as_ptr(),
            per_results.as_mut_ptr(),
            waits.len() as u32,
            waits.as_ptr(),
            &mut batch_backend,
        )
    };
    assert_eq!(batch_res, VK_ERROR_OUT_OF_DATE_KHR);
    assert_eq!(
        per_results,
        [VK_SUBOPTIMAL_KHR, VK_SUCCESS, VK_ERROR_OUT_OF_DATE_KHR]
    );
    assert_eq!(batch_backend.virtual_calls.len(), 2);
    assert!(batch_backend.virtual_calls[0].2);
    assert!(batch_backend.virtual_calls[1].2);
    assert_eq!(batch_backend.real_calls, vec![(vec![2], vec![1], 1)]);
}
