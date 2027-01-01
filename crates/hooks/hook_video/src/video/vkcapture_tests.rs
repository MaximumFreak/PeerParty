//! Unit tests for `video::vkcapture`.

use std::ffi::CStr;

use super::super::super::com;
use super::super::test_vk::{QueueInfo, TestInstance};
use super::super::{AllocInfo, Dev, Flagged, ImageBarrier, Swap, funcs_with};
use super::vkcapture_ext::{WIN32, has};
use super::*;

/// A device of the PC's own (skipped without a Vulkan driver that imports shared
/// textures): an image cleared green, presented through `capture`, arrives in the
/// Direct3D 11 texture of the slot published, read on another Direct3D 11 device.
#[test]
fn vulkan_frames_reach_a_d3d11_device() {
    let _turn = capture::tests::scoped_capture_test();
    let Some(vk) = TestInstance::open(1 << 22 | 1 << 12) else {
        return;
    };
    let (m, phys, family) = (vk.module, vk.phys, vk.family);
    let priority = 1.0f32;
    let qi = QueueInfo {
        s_type: 2,
        next: 0,
        flags: 0,
        family,
        count: 1,
        priorities: &priority,
    };
    let game = [c"VK_KHR_swapchain".as_ptr()];
    let given = DeviceCreateInfo {
        s_type: 3,
        next: 0,
        flags: 0,
        queue_count: 1,
        queues: &qi as *const QueueInfo as usize,
        layer_count: 0,
        layers: 0,
        ext_count: 1,
        exts: game.as_ptr(),
        features: 0,
    };
    let plan = extensions_for(phys, &given);
    if !plan.can_import {
        eprintln!("this Vulkan device can't import shared textures: skipped");
        return;
    }
    let list = plan.list.expect("the import extensions added");
    assert!(has(&list, WIN32) && has(&list, c"VK_KHR_swapchain"));
    let mut tl = TimelineSemaphoreFeatures {
        s_type: 1000207000,
        next: 0,
        timeline_semaphore: 1,
    };
    let di = DeviceCreateInfo {
        next: if plan.can_timeline {
            &mut tl as *mut _ as usize
        } else {
            0
        },
        ext_count: list.len() as u32,
        exts: list.as_ptr(),
        ..given
    };
    let (dev, queue, gdpa, fx) = vk.create_device(&di);
    let dp = |n: &CStr| {
        // SAFETY: `dev` is live and `n` is a NUL-terminated Vulkan function name.
        unsafe { gdpa(dev, n.as_ptr()) }
    };

    // The "swap chain image": 64x32 BGRA, cleared green, left in PRESENT_SRC.
    let (w, h) = (64u32, 32u32);
    let ii = ImageInfo {
        s_type: 14,
        next: 0,
        flags: 0,
        image_type: 1,
        format: 44,
        extent: [w, h, 1],
        mips: 1,
        layers: 1,
        samples: 1,
        tiling: 0,
        usage: 0x1 | 0x2,
        sharing: 0,
        family_count: 0,
        families: 0,
        initial_layout: 0,
    };
    let mut image = 0u64;
    // SAFETY: `dev`, `ii`, and `image` are valid for `vkCreateImage`.
    assert_eq!(unsafe { (fx.create_image)(dev, &ii, 0, &mut image) }, 0);
    let mut reqs = [0u64; 3];
    // SAFETY: `image` is a live `VkImage` on `dev`.
    unsafe { (fx.image_reqs)(dev, image, &mut reqs) };
    let ma = MemAlloc {
        s_type: 5,
        next: 0,
        size: reqs[0],
        type_index: super::super::memory_type(&fx, phys, reqs[2], 0x1).unwrap(),
    };
    let mut mem = 0u64;
    // SAFETY: `ma` matches `reqs` for `image`.
    assert_eq!(unsafe { (fx.alloc_mem)(dev, &ma, 0, &mut mem) }, 0);
    // SAFETY: `image` and `mem` are live handles on `dev`.
    assert_eq!(unsafe { (fx.bind_image)(dev, image, mem, 0) }, 0);
    let pool_info = Flagged {
        s_type: 39,
        next: 0,
        flags: 0x2,
        extra: family,
    };
    let mut pool = 0u64;
    assert_eq!(
        // SAFETY: `pool_info` and `pool` are valid locals.
        unsafe { (fx.create_pool)(dev, &pool_info, 0, &mut pool) },
        0
    );
    let ai = AllocInfo {
        s_type: 40,
        next: 0,
        pool,
        level: 0,
        count: 1,
    };
    let mut cmd = 0usize;
    // SAFETY: `pool` is valid and `cmd` receives one allocated command buffer.
    assert_eq!(unsafe { (fx.alloc_cmd)(dev, &ai, &mut cmd) }, 0);
    let bar = |old, new, src, dst| ImageBarrier {
        s_type: 45,
        next: 0,
        src_access: src,
        dst_access: dst,
        old_layout: old,
        new_layout: new,
        src_family: IGNORED,
        dst_family: IGNORED,
        image,
        aspect: 1,
        base_mip: 0,
        mips: 1,
        base_layer: 0,
        layers: 1,
    };
    type Clear = unsafe extern "system" fn(usize, u64, u32, *const [f32; 4], u32, *const [u32; 5]);
    // SAFETY: `vkCmdClearColorImage` matches `Clear`.
    let clear: Clear = unsafe { std::mem::transmute(dp(c"vkCmdClearColorImage")) };
    // SAFETY: Recording valid barriers and clear into `cmd` for `image`.
    unsafe {
        (fx.begin)(
            cmd,
            &BeginInfo {
                s_type: 42,
                next: 0,
                flags: 0x1,
                inheritance: 0,
            },
        );
        (fx.barrier)(
            cmd,
            0x1,
            0x1000,
            0,
            0,
            0,
            0,
            0,
            1,
            &bar(0, TRANSFER_DST, 0, 0x1000),
        );
        clear(
            cmd,
            image,
            TRANSFER_DST,
            &[0.0, 1.0, 0.0, 1.0],
            1,
            &[1, 0, 1, 0, 1],
        );
        (fx.barrier)(
            cmd,
            0x1000,
            0x2000,
            0,
            0,
            0,
            0,
            0,
            1,
            &bar(TRANSFER_DST, PRESENT_SRC, 0x1000, 0),
        );
        (fx.end)(cmd);
    }
    let submit = SubmitInfo {
        s_type: 4,
        next: 0,
        wait_count: 0,
        waits: std::ptr::null(),
        stages: std::ptr::null(),
        cmd_count: 1,
        cmds: &cmd,
        signal_count: 0,
        signals: std::ptr::null(),
    };
    // SAFETY: `queue` and `submit` reference live handles.
    assert_eq!(unsafe { (fx.submit)(queue, 1, &submit, 0) }, 0);
    type WaitIdle = unsafe extern "system" fn(usize) -> i32;
    // SAFETY: `vkQueueWaitIdle` matches `WaitIdle`.
    let idle: WaitIdle = unsafe { std::mem::transmute(dp(c"vkQueueWaitIdle")) };
    // SAFETY: `queue` is a live `VkQueue`.
    unsafe { idle(queue) };

    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);
    let luid = luid(phys);
    let swap_id = 0x7777u64;
    {
        let mut world = crate::sys::lock(&STATE.world);
        let mut cap = VkCapture::new(luid, true, plan.can_timeline);
        cap.more = more(dp);
        let mut d = Dev::new(phys, Some(cap));
        d.funcs = funcs_with(dp, m);
        super::super::register_queue_wait_lock(queue, Arc::clone(&d.fence_wait_lock));
        world.devices.insert(dev, d);
        world.queues.insert(queue, (dev, family));
        world.swaps.insert(
            swap_id,
            Swap {
                dev,
                format: 44,
                color_space: 0,
                width: w,
                height: h,
                drawable: true,
                capturable: true,
                images: vec![image],
                targets: vec![(0, 0)],
            },
        );
    }
    let index = 0u32;
    let info = PresentInfo {
        s_type: 1000001001,
        next: 0,
        wait_count: 0,
        waits: std::ptr::null(),
        swap_count: 1,
        swaps: &swap_id,
        indices: &index,
        results: std::ptr::null_mut(),
    };
    assert!(
        capture(queue, &info, None).is_some(),
        "the frame was copied"
    );
    let start = std::time::Instant::now();
    let p = loop {
        if let Some(p) = capture::published() {
            break p;
        }
        assert!(start.elapsed().as_secs() < 5, "published within 5 s");
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    let (has_timeline, has_worker) = {
        let world = crate::sys::lock(&STATE.world);
        let cap = world.devices[&dev].capture.as_ref().unwrap();
        (cap.content_sem.is_some(), cap.thread.is_some())
    };
    assert_eq!(p.slot, 0, "published into slot 0");
    if has_timeline {
        assert_eq!(p.ready, 1, "GPU timeline fence value published immediately");
        assert!(
            !has_worker,
            "GPU-to-GPU timeline fence skips spawning peerparty-vkframes worker"
        );
    } else {
        assert_eq!(p.ready, 0, "published once finished on CPU worker fallback");
    }
    // SAFETY: `queue` is a live `VkQueue`.
    unsafe { idle(queue) };
    if has_timeline {
        let done = crate::sys::lock(&STATE.world).devices[&dev]
            .capture
            .as_ref()
            .unwrap()
            .ring
            .as_ref()
            .unwrap()
            .content_done();
        assert!(
            done >= p.ready,
            "D3D11 content fence signalled by Vulkan queue (done={done}, ready={})",
            p.ready
        );
    } else {
        let start = std::time::Instant::now();
        while crate::sys::lock(&STATE.world).devices[&dev]
            .capture
            .as_ref()
            .unwrap()
            .in_flight
            .iter()
            .any(|g| g.load(Ordering::Acquire) != 0)
        {
            assert!(
                start.elapsed().as_secs() < 5,
                "the published slot is let go"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    let handle = crate::sys::lock(&STATE.world).devices[&dev]
        .capture
        .as_ref()
        .unwrap()
        .ring
        .as_ref()
        .unwrap()
        .handle(p.slot);
    let (other_raw, octx_raw) = private_device(luid).expect("a Direct3D 11 device on the adapter");
    // SAFETY: `private_device` returns newly created owned COM pointers.
    let other = unsafe { ComPtr::<ID3D11Device>::from_raw(other_raw) }.unwrap();
    // SAFETY: `private_device` returns newly created owned COM pointers.
    let octx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(octx_raw) }.unwrap();
    let dev1 = other.query::<com::ID3D11Device1>().unwrap();
    let tex =
        com::D3d11Device1Ext::open_shared_texture_2d(&dev1, handle).expect("OpenSharedResource1");
    let px =
        super::super::super::d3d11::read_pixels(other.as_raw(), octx.as_raw(), tex.as_raw(), w, h);
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0x00ff00,
        "green arrived"
    );
    capture::configure(false, None, None);

    // Asked for pixels: read back into the pixel file instead.
    let (ring, dir) = capture::tests::session_ring_file();
    capture::configure_as(true, Some(&ring), None, None, true);
    assert!(
        capture(queue, &info, None).is_some(),
        "the frame was read back"
    );
    let start = std::time::Instant::now();
    let p = loop {
        if let Some(p) = capture::published() {
            break p;
        }
        assert!(start.elapsed().as_secs() < 5, "published within 5 s");
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    // SAFETY: `queue` is a live `VkQueue`.
    unsafe { idle(queue) };
    let bytes = capture::tests::pixel_slot(
        &dir.0,
        p.slot,
        peerparty_protocol::frame_ring::slot_bytes(w * 4, h).unwrap(),
        (w * h * 4) as usize,
    );
    let mid = ((h / 2 * w + w / 2) * 4) as usize;
    assert_eq!(
        &bytes[mid..mid + 4],
        &[0, 0xff, 0, 0xff],
        "green (BGRA) in the pixel file"
    );

    capture::configure(false, None, None);
    // The game destroys its device: PeerParty's objects on it go first, its copies'
    // thread ends, and nothing of the device is kept.
    super::super::forget_device(dev);
    {
        let world = crate::sys::lock(&STATE.world);
        assert!(
            !world.devices.contains_key(&dev)
                && !world.queues.contains_key(&queue)
                && !world.swaps.contains_key(&swap_id)
        );
    }
    // SAFETY: Queue is idle; destroying test Vulkan objects we created.
    unsafe {
        (fx.destroy_pool)(dev, pool, 0);
        (fx.destroy_image)(dev, image, 0);
        (fx.free_mem)(dev, mem, 0);
    }
    // SAFETY: `vkDestroyDevice` matches `fn(usize, usize)`.
    let destroy_dev: unsafe extern "system" fn(usize, usize) =
        unsafe { std::mem::transmute(dp(c"vkDestroyDevice")) };
    // SAFETY: All child objects on `dev` have been destroyed above.
    unsafe { destroy_dev(dev, 0) };
}

#[test]
fn timeline_feature_chain_detection() {
    #[repr(C)]
    struct Dummy {
        s_type: u32,
        next: usize,
    }
    assert!(!has_timeline_feature_struct(0));

    let other = Dummy {
        s_type: 999,
        next: 0,
    };
    assert!(!has_timeline_feature_struct(
        &other as *const Dummy as usize
    ));

    let tl = TimelineSemaphoreFeatures {
        s_type: 1000207000,
        next: 0,
        timeline_semaphore: 1,
    };
    let head_tl = Dummy {
        s_type: 999,
        next: &tl as *const TimelineSemaphoreFeatures as usize,
    };
    assert!(has_timeline_feature_struct(
        &head_tl as *const Dummy as usize
    ));

    let vk12 = Dummy {
        s_type: 51,
        next: 0,
    };
    let head_vk12 = Dummy {
        s_type: 999,
        next: &vk12 as *const Dummy as usize,
    };
    assert!(has_timeline_feature_struct(
        &head_vk12 as *const Dummy as usize
    ));
}

#[test]
fn vulkan_timeline_struct_layouts() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<TimelineSemaphoreFeatures>(), 24);
        assert_eq!(std::mem::size_of::<SemaphoreTypeInfo>(), 32);
        assert_eq!(std::mem::size_of::<ImportSemaphoreWin32>(), 48);
        assert_eq!(std::mem::size_of::<TimelineSubmitInfo>(), 48);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(std::mem::size_of::<TimelineSemaphoreFeatures>(), 12);
        assert_eq!(std::mem::size_of::<SemaphoreTypeInfo>(), 24);
        assert_eq!(std::mem::size_of::<ImportSemaphoreWin32>(), 32);
        assert_eq!(std::mem::size_of::<TimelineSubmitInfo>(), 24);
    }
}

#[test]
fn capture_ignores_null_swapchain_or_index_pointers() {
    let swap = 0x1234u64;
    let index = 0u32;
    let both_null = PresentInfo {
        s_type: 1000001001,
        next: 0,
        wait_count: 0,
        waits: std::ptr::null(),
        swap_count: 1,
        swaps: std::ptr::null(),
        indices: std::ptr::null(),
        results: std::ptr::null_mut(),
    };
    let null_indices = PresentInfo {
        swaps: &swap,
        ..both_null
    };
    let null_swaps = PresentInfo {
        indices: &index,
        ..both_null
    };
    assert_eq!(capture(0xdead_0004, &both_null, None), None);
    assert_eq!(capture(0xdead_0004, &null_indices, None), None);
    assert_eq!(capture(0xdead_0004, &null_swaps, None), None);
}

#[test]
fn drop_joins_worker_thread_before_returning() {
    let mut cap = VkCapture::new(None, true, true);
    let exited = Arc::new(AtomicBool::new(false));
    let exited_worker = Arc::clone(&exited);
    let stop = Arc::clone(&cap.stop);
    cap.thread = Some(std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
        exited_worker.store(true, Ordering::Release);
    }));
    drop(cap);
    assert!(
        exited.load(Ordering::Acquire),
        "VkCapture::drop must join its worker thread before returning"
    );
}

#[test]
fn pending_for_idle_and_mark_completed_track_gpu_entries() {
    let mut cap = VkCapture::new(None, true, true);
    let busy = Arc::new(AtomicBool::new(true));
    let idle = Arc::new(AtomicBool::new(false));
    cap.entries.push(Entry {
        cmd: 1,
        fence: 101,
        sem: 201,
        busy: Arc::clone(&busy),
        gpu_pending: true,
    });
    cap.entries.push(Entry {
        cmd: 2,
        fence: 102,
        sem: 202,
        busy: Arc::clone(&idle),
        gpu_pending: false,
    });
    let (fences, busy_flags) = cap.pending_for_idle();
    assert_eq!(fences, vec![101]);
    assert_eq!(busy_flags.len(), 1);
    assert!(busy_flags[0].load(Ordering::Acquire));

    cap.mark_idle_completed(&[101]);
    let (fences_after, _) = cap.pending_for_idle();
    assert!(fences_after.is_empty());
}
