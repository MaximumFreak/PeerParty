use super::test_vk::{DeviceInfo, QueueInfo, TestInstance};
use super::*;

fn swapchain_info(surface: u64, old: u64) -> SwapchainInfo {
    SwapchainInfo {
        s_type: 1000001000,
        next: 0,
        flags: 0,
        surface,
        min_images: 2,
        format: 44,
        color_space: 0,
        width: 64,
        height: 32,
        layers: 1,
        usage: 0x10,
        sharing: 0,
        family_count: 0,
        families: 0,
        transform: 1,
        alpha: 1,
        mode: 2,
        clipped: 1,
        old,
    }
}

/// A swap chain handed an old one is tried once (a failed try retires the old one,
/// which can't be handed over again); without one, with less until the surface takes
/// it, and it's known with the usage it got.
#[test]
fn a_swap_chain_replacing_another_is_tried_once() {
    let calls = std::cell::RefCell::new(Vec::new());
    let failing = |_: usize, i: *const SwapchainInfo, _: usize, _: *mut u64| {
        calls
            .borrow_mut()
            .push((unsafe { (*i).usage }, unsafe { (*i).old }));
        -1000001004 // VK_ERROR_OUT_OF_DATE_KHR
    };
    let mut out = 0u64;
    let info = SwapchainInfo {
        usage: 0x1,
        ..swapchain_info(0x51, 0x77)
    };
    assert_eq!(
        creating_swapchain(&failing, 0xd1, &info, 0, &mut out),
        -1000001004
    );
    assert_eq!(
        *calls.borrow(),
        vec![(0x11, 0x77)],
        "one try, with COLOR_ATTACHMENT"
    );

    // A surface that takes only what the game asked for (how many tries before it
    // depends on whether capture is wanted, which another test may have turned on).
    calls.borrow_mut().clear();
    let exact = |_: usize, i: *const SwapchainInfo, _: usize, o: *mut u64| {
        let usage = unsafe { (*i).usage };
        calls.borrow_mut().push((usage, 0));
        if usage != 0x2 {
            return -3; // VK_ERROR_INITIALIZATION_FAILED
        }
        unsafe { *o = 0x5a5a };
        0
    };
    let info = SwapchainInfo {
        usage: 0x2,
        ..swapchain_info(0x52, 0)
    };
    assert_eq!(creating_swapchain(&exact, 0xd2, &info, 0, &mut out), 0);
    let usages: Vec<u32> = calls.borrow().iter().map(|c| c.0).collect();
    assert!(
        usages.len() >= 2 && usages[0] & 0x12 == 0x12,
        "with COLOR_ATTACHMENT first: {usages:x?}"
    );
    assert_eq!(
        *usages.last().unwrap(),
        0x2,
        "as the game asked, the last try"
    );
    let world = crate::sys::lock(&WORLD);
    let s = &world.swaps[&0x5a5a];
    assert!(
        !s.drawable && !s.capturable && s.dev == 0xd2,
        "known, and not drawn into"
    );
    drop(world);
    forget_swapchain(0xd2, 0x5a5a);
}

/// A swap chain made on a surface of a known window marks that window as presented
/// by Vulkan (the API above it leaves its frames alone) from the moment it's made,
/// until it's destroyed.
#[test]
fn a_vulkan_swap_chain_latches_its_window() {
    let hwnd = 0x7e57_0001usize;
    let mut surface = 0xabc0_0001u64;
    let si = SurfaceInfo {
        s_type: 1000009000,
        next: 0,
        flags: 0,
        instance: 0,
        hwnd,
    };
    note_surface(0, &si, &mut surface);
    assert!(!presents_to(hwnd));
    assert_eq!(surface_window(surface), hwnd);
    let swap = 0xabc0_0002u64;
    // What `note_swapchain` does, without reporting a made-up window as the game's.
    note_window(swap, surface_window(surface));
    assert!(presents_to(hwnd) && presents_anywhere());
    assert!(
        super::super::lower_layer_presents(|| hwnd),
        "latched, without a present yet"
    );
    assert!(!presents_to(hwnd + 1), "another window isn't");
    forget_swapchain(0xd3, swap);
    assert!(!presents_to(hwnd), "let go with the swap chain");
}

/// Draws a 64x32 `frame(x, y)` (premultiplied BGRA) the way a present draws it, over
/// an image of `format` (`bpp` bytes a pixel) cleared to `clear`, with the pipeline for
/// `enc`, on a device of the PC's own; the image's bytes after. None (skipped) without
/// a Vulkan driver, or one that can't blend into `format`.
fn draw_once(
    format: u32,
    bpp: u32,
    enc: Encoding,
    clear_to: [f32; 4],
    frame: impl Fn(usize, usize) -> u32,
) -> Option<Vec<u8>> {
    let vk = TestInstance::open(1 << 22)?;
    let (phys, family) = (vk.phys, vk.family);
    // optimalTilingFeatures: COLOR_ATTACHMENT_BLEND and TRANSFER_SRC.
    type FormatProps = unsafe extern "system" fn(usize, u32, *mut [u32; 3]);
    let format_props: FormatProps =
        unsafe { std::mem::transmute(vk.ip(c"vkGetPhysicalDeviceFormatProperties")) };
    let mut fp = [0u32; 3];
    unsafe { format_props(phys, format, &mut fp) };
    if fp[1] & 0x100 == 0 {
        eprintln!("this Vulkan device can't blend into format {format}: skipped");
        return None;
    }
    let priority = 1.0f32;
    let qi = QueueInfo {
        s_type: 2,
        next: 0,
        flags: 0,
        family,
        count: 1,
        priorities: &priority,
    };
    // The swap chain extension: PeerParty's drawing looks its functions up with the rest.
    let exts = [c"VK_KHR_swapchain".as_ptr()];
    let di = DeviceInfo {
        s_type: 3,
        next: 0,
        flags: 0,
        queue_count: 1,
        queues: &qi,
        layer_count: 0,
        layers: 0,
        ext_count: 1,
        exts: exts.as_ptr() as usize,
        features: 0,
    };
    let (dev, queue, gdpa, fx) = vk.create_device(&di);
    let dp = |n: &CStr| unsafe { gdpa(dev, n.as_ptr()) };

    // The target, standing in for a swap chain image.
    let (w, h) = (64u32, 32u32);
    let ii = ImageInfo {
        s_type: 14,
        next: 0,
        flags: 0,
        image_type: 1,
        format,
        extent: [w, h, 1],
        mips: 1,
        layers: 1,
        samples: 1,
        tiling: 0,
        usage: 0x10 | 0x1 | 0x2,
        sharing: 0,
        family_count: 0,
        families: 0,
        initial_layout: 0,
    };
    let mut target = 0u64;
    assert_eq!(unsafe { (fx.create_image)(dev, &ii, 0, &mut target) }, 0);
    let mut reqs = [0u64; 3];
    unsafe { (fx.image_reqs)(dev, target, &mut reqs) };
    let ma = MemAlloc {
        s_type: 5,
        next: 0,
        size: reqs[0],
        type_index: memory_type(&fx, phys, reqs[2], 0x1).unwrap(),
    };
    let mut tmem = 0u64;
    assert_eq!(unsafe { (fx.alloc_mem)(dev, &ma, 0, &mut tmem) }, 0);
    assert_eq!(unsafe { (fx.bind_image)(dev, target, tmem, 0) }, 0);
    let vi = ViewInfo {
        s_type: 15,
        next: 0,
        flags: 0,
        image: target,
        view_type: 1,
        format,
        components: [0; 4],
        range: [1, 0, 1, 0, 1],
    };
    let mut tview = 0u64;
    assert_eq!(unsafe { (fx.create_view)(dev, &vi, 0, &mut tview) }, 0);

    // The overlay's objects, with the frame put in staging by hand (copy_to reads the
    // shared block, which a test doesn't have).
    let mut g = Gfx::new(&fx, dev, phys).expect("pipeline objects");
    let wait = || {};
    assert!(g.ensure_frame_objects(&fx, dev, w, h, &wait));
    let (sbuf, smem, sptr) = host_buffer(&fx, dev, phys, (w * h * 4) as usize, 0x1).unwrap();
    let px = unsafe { std::slice::from_raw_parts_mut(sptr as *mut u32, (w * h) as usize) };
    for y in 0..h as usize {
        for x in 0..w as usize {
            px[y * w as usize + x] = frame(x, y);
        }
    }
    g.staging[0] = Some((sbuf, smem, sptr, (w * h * 4) as usize));
    g.staged = Some((2, 0));
    g.bind_view(&fx, dev, false, &wait);
    let general = 1;
    let pass = g
        .pass(&fx, dev, format, general, enc)
        .expect("render pass and pipeline");
    let fbi = FramebufferInfo {
        s_type: 37,
        next: 0,
        flags: 0,
        pass: pass.0,
        count: 1,
        attachments: &tview,
        width: w,
        height: h,
        layers: 1,
    };
    let mut fb = 0u64;
    assert_eq!(unsafe { (fx.create_framebuffer)(dev, &fbi, 0, &mut fb) }, 0);
    let size = (w * h * bpp) as usize;
    let (rbuf, _, rptr) = host_buffer(&fx, dev, phys, size, 0x2).unwrap();

    let pool_info = Flagged {
        s_type: 39,
        next: 0,
        flags: 0x2,
        extra: family,
    };
    let mut pool = 0u64;
    assert_eq!(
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
    assert_eq!(unsafe { (fx.alloc_cmd)(dev, &ai, &mut cmd) }, 0);
    let begin = BeginInfo {
        s_type: 42,
        next: 0,
        flags: 0x1,
        inheritance: 0,
    };
    let barrier = |old, new, src, dst| ImageBarrier {
        s_type: 45,
        next: 0,
        src_access: src,
        dst_access: dst,
        old_layout: old,
        new_layout: new,
        src_family: u32::MAX,
        dst_family: u32::MAX,
        image: target,
        aspect: 1,
        base_mip: 0,
        mips: 1,
        base_layer: 0,
        layers: 1,
    };
    type Clear = unsafe extern "system" fn(usize, u64, u32, *const [f32; 4], u32, *const [u32; 5]);
    let clear: Clear = unsafe { std::mem::transmute(dp(c"vkCmdClearColorImage")) };
    type CopyOut = unsafe extern "system" fn(usize, u64, u32, u64, u32, *const BufferImageCopy);
    let copy_out: CopyOut = unsafe { std::mem::transmute(dp(c"vkCmdCopyImageToBuffer")) };
    let region = BufferImageCopy {
        offset: 0,
        row_length: w,
        image_height: h,
        aspect: 1,
        mip: 0,
        base_layer: 0,
        layers: 1,
        x: 0,
        y: 0,
        z: 0,
        w,
        h,
        d: 1,
    };
    unsafe {
        (fx.begin)(cmd, &begin);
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
            &barrier(0, general, 0, 0x1000),
        );
        clear(cmd, target, general, &clear_to, 1, &[1, 0, 1, 0, 1]);
        (fx.barrier)(
            cmd,
            0x1000,
            0x400,
            0,
            0,
            0,
            0,
            0,
            1,
            &barrier(general, general, 0x1000, 0x80 | 0x100),
        );
    }
    g.record(&fx, cmd, pass, fb, w, h);
    unsafe {
        (fx.barrier)(
            cmd,
            0x400,
            0x1000,
            0,
            0,
            0,
            0,
            0,
            1,
            &barrier(general, general, 0x100, 0x800),
        );
        copy_out(cmd, target, general, rbuf, 1, &region);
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
    assert_eq!(unsafe { (fx.submit)(queue, 1, &submit, 0) }, 0);
    let idle: unsafe extern "system" fn(usize) -> i32 =
        unsafe { std::mem::transmute(dp(c"vkQueueWaitIdle")) };
    assert_eq!(unsafe { idle(queue) }, 0);
    let out = unsafe { std::slice::from_raw_parts(rptr as *const u8, size) }.to_vec();
    unsafe { (fx.device_wait_idle)(dev) };
    g.destroy(&fx, dev);
    let destroy_dev: unsafe extern "system" fn(usize, usize) =
        unsafe { std::mem::transmute(dp(c"vkDestroyDevice")) };
    unsafe { destroy_dev(dev, 0) };
    Some(out)
}

/// Pixel `(x, y)` of a 64-wide image read back, `bpp` bytes a pixel.
fn pixel(out: &[u8], x: usize, y: usize, bpp: usize) -> &[u8] {
    let at = (y * 64 + x) * bpp;
    &out[at..at + bpp]
}

fn half(b: &[u8]) -> f32 {
    let h = u16::from_le_bytes([b[0], b[1]]);
    let (sign, exp, frac) = (
        (h >> 15) as i32,
        ((h >> 10) & 0x1f) as i32,
        (h & 0x3ff) as f32,
    );
    let v = if exp == 0 {
        frac * 2f32.powi(-24)
    } else {
        (1.0 + frac / 1024.0) * 2f32.powi(exp - 15)
    };
    if sign == 1 { -v } else { v }
}

/// An image cleared blue, and a frame that is half clear (left) and half 50% red: the
/// blend leaves blue on the clear half and mixes the other.
#[test]
fn draws_a_blended_frame_over_an_image() {
    let Some(out) = draw_once(
        BGRA_UNORM,
        4,
        Encoding::Plain,
        [0.0, 0.0, 1.0, 1.0],
        |x, _| if x >= 32 { 0x8080_0000 } else { 0 },
    ) else {
        return;
    };
    let (left, right) = (pixel(&out, 4, 16, 4), pixel(&out, 60, 16, 4));
    eprintln!("Vulkan blend: left {left:?}, right {right:?} (BGRA)");
    assert_eq!(&left[..3], &[0xff, 0, 0], "left {left:?}");
    assert!(
        (right[2] as i32 - 128).abs() <= 2 && (right[0] as i32 - 127).abs() <= 2,
        "right {right:?}"
    );
}

/// An scRGB image (float, linear light) cleared to half blue: where the frame is 50%
/// red (the top half) it arrives as red at SDR white (2.5) times its coverage, blended
/// in linear light; where it's clear (the bottom) the image is as it was.
#[test]
fn draws_the_frame_into_an_scrgb_image_at_sdr_white() {
    let Some(out) = draw_once(97, 8, Encoding::ScRgb, [0.0, 0.0, 0.5, 1.0], |_, y| {
        if y < 16 { 0x8080_0000 } else { 0 }
    }) else {
        return;
    };
    let rgba = |x, y| {
        let p = pixel(&out, x, y, 8);
        [
            half(&p[0..2]),
            half(&p[2..4]),
            half(&p[4..6]),
            half(&p[6..8]),
        ]
    };
    let (top, bottom) = (rgba(32, 4), rgba(32, 28));
    eprintln!("Vulkan scRGB: top {top:?}, bottom {bottom:?}");
    let a = 128.0 / 255.0;
    let near = |v: f32, want: f32| (v - want).abs() < 0.01;
    assert!(
        near(top[0], 2.5 * a)
            && near(top[1], 0.0)
            && near(top[2], 0.5 * (1.0 - a))
            && near(top[3], 1.0),
        "top {top:?}"
    );
    assert!(
        near(bottom[0], 0.0) && near(bottom[2], 0.5) && near(bottom[3], 1.0),
        "bottom (not flipped) {bottom:?}"
    );
}

/// An HDR10 image (A2B10G10R10, PQ): the frame's opaque white (the top half) arrives
/// as SDR white (200 nits) PQ-encoded; its clear half (the bottom) leaves the image
/// black.
#[test]
fn draws_the_frame_into_an_hdr10_image_pq_encoded() {
    let Some(out) = draw_once(64, 4, Encoding::Pq, [0.0, 0.0, 0.0, 0.0], |_, y| {
        if y < 16 { 0xffff_ffff } else { 0 }
    }) else {
        return;
    };
    let rgb = |x, y| {
        let v = u32::from_le_bytes(pixel(&out, x, y, 4).try_into().unwrap());
        [v & 0x3ff, (v >> 10) & 0x3ff, (v >> 20) & 0x3ff]
    };
    let (top, bottom) = (rgb(32, 4), rgb(32, 28));
    // PQ of 200 / 10000 (BT.709 white is BT.2020 white).
    let y = (200.0f64 / 10000.0).powf(0.1593017578125);
    let want = (((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y)).powf(78.84375) * 1023.0)
        .round() as i32;
    eprintln!("Vulkan HDR10: top {top:?}, bottom {bottom:?}, white wanted {want}");
    assert!(
        top.iter().all(|c| (*c as i32 - want).abs() <= 2),
        "top {top:?}, want {want}"
    );
    assert_eq!(bottom, [0, 0, 0], "bottom (not flipped)");
}

#[test]
fn virtual_swapchain_env_toggle_parsing() {
    use super::virtual_swapchain::is_virtual_swapchain_enabled_val as enabled;
    assert!(enabled(None));
    assert!(enabled(Some("")));
    assert!(enabled(Some("   ")));
    assert!(enabled(Some("1")));
    assert!(enabled(Some("true")));
    assert!(enabled(Some("yes")));
    assert!(!enabled(Some("0")));
    assert!(!enabled(Some(" 0 ")));
    assert!(!enabled(Some("false")));
    assert!(!enabled(Some("FALSE")));
    assert!(!enabled(Some("off")));
    assert!(!enabled(Some("OFF")));
    assert!(!enabled(Some("no")));
    assert!(!enabled(Some("No")));
}

#[test]
fn virtual_swapchain_eligibility_gating() {
    use super::virtual_swapchain::is_eligible_info;
    use peerparty_protocol::frame_ring::SLOTS;

    let base = swapchain_info(0x100, 0);
    // Supported formats: BGRA8 (44/50), RGBA8 (37/43), A2B10G10R10 (64), RGBA16F (97).
    for fmt in [44u32, 50, 37, 43, 64, 97] {
        assert!(
            is_eligible_info(&SwapchainInfo {
                format: fmt,
                ..base
            }),
            "format {fmt} should be eligible"
        );
    }
    // Unsupported formats must fall back.
    for fmt in [0u32, 4, 58, 100, 122] {
        assert!(
            !is_eligible_info(&SwapchainInfo {
                format: fmt,
                ..base
            }),
            "format {fmt} must be rejected"
        );
    }

    // Zero or oversized dimensions must fall back.
    assert!(!is_eligible_info(&SwapchainInfo { width: 0, ..base }));
    assert!(!is_eligible_info(&SwapchainInfo { height: 0, ..base }));
    assert!(!is_eligible_info(&SwapchainInfo {
        width: 16_385,
        ..base
    }));
    assert!(!is_eligible_info(&SwapchainInfo {
        height: 16_385,
        ..base
    }));
    assert!(is_eligible_info(&SwapchainInfo {
        width: 16_384,
        height: 16_384,
        ..base
    }));

    // Multi-layer, min_images > SLOTS, or zero usage must fall back.
    assert!(!is_eligible_info(&SwapchainInfo { layers: 2, ..base }));
    assert!(!is_eligible_info(&SwapchainInfo {
        min_images: (SLOTS + 1) as u32,
        ..base
    }));
    assert!(is_eligible_info(&SwapchainInfo {
        min_images: SLOTS as u32,
        ..base
    }));
    assert!(!is_eligible_info(&SwapchainInfo { usage: 0, ..base }));

    // MUTABLE_FORMAT_BIT_KHR is supported; other swapchain create flags (e.g. protected) are not.
    assert!(is_eligible_info(&SwapchainInfo {
        flags: VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR,
        ..base
    }));
    assert!(!is_eligible_info(&SwapchainInfo { flags: 0x1, ..base }));
    assert!(!is_eligible_info(&SwapchainInfo { flags: 0x2, ..base }));

    // Sharing mode: EXCLUSIVE ok; CONCURRENT requires >= 2 queue families and non-null pointer.
    let fams = [0u32, 1u32];
    assert!(is_eligible_info(&SwapchainInfo {
        sharing: 1,
        family_count: 2,
        families: fams.as_ptr() as usize,
        ..base
    }));
    assert!(!is_eligible_info(&SwapchainInfo {
        sharing: 1,
        family_count: 1,
        families: fams.as_ptr() as usize,
        ..base
    }));
    assert!(!is_eligible_info(&SwapchainInfo {
        sharing: 1,
        family_count: 2,
        families: 0,
        ..base
    }));
    assert!(!is_eligible_info(&SwapchainInfo { sharing: 2, ..base }));
}

#[test]
fn virtual_swapchain_bind_flags_and_image_usage() {
    use super::virtual_swapchain::{d3d11_bind_flags, virtual_image_usage};
    // Default: SRV (0x8) | RTV (0x20) = 0x28.
    assert_eq!(d3d11_bind_flags(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT), 0x28);
    assert_eq!(d3d11_bind_flags(0x1 | 0x2 | 0x4), 0x28);
    // STORAGE_BIT adds D3D11_BIND_UNORDERED_ACCESS (0x80) -> 0xA8.
    assert_eq!(d3d11_bind_flags(VK_IMAGE_USAGE_STORAGE_BIT), 0xA8);
    assert_eq!(
        d3d11_bind_flags(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT),
        0xA8
    );

    // Requested usage is preserved and COLOR_ATTACHMENT_BIT is always ensured.
    assert_eq!(
        virtual_image_usage(0x2),
        0x2 | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
    );
    assert_eq!(
        virtual_image_usage(0x1 | 0x2 | 0x10 | 0x8),
        0x1 | 0x2 | 0x10 | 0x8
    );
}

#[test]
fn virtual_swapchain_present_barrier_masks() {
    use super::virtual_swapchain::present_barrier_masks;

    let base_stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | VK_PIPELINE_STAGE_TRANSFER_BIT;
    let base_access = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | VK_ACCESS_TRANSFER_WRITE_BIT;
    let storage_stage =
        base_stage | VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT;
    let storage_access = base_access | VK_ACCESS_SHADER_WRITE_BIT;

    assert_eq!(
        present_barrier_masks(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT),
        (base_stage, base_access)
    );
    assert_eq!(
        present_barrier_masks(0x1 | 0x2 | 0x4),
        (base_stage, base_access)
    );
    assert_eq!(
        present_barrier_masks(VK_IMAGE_USAGE_STORAGE_BIT),
        (storage_stage, storage_access)
    );
    assert_eq!(
        present_barrier_masks(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT),
        (storage_stage, storage_access)
    );
    // Never falls back to VK_PIPELINE_STAGE_ALL_COMMANDS_BIT / VK_ACCESS_MEMORY_WRITE_BIT (0x10000).
    assert_eq!(storage_stage & 0x10000, 0);
    assert_eq!(storage_access & 0x10000, 0);
}

#[test]
fn virtual_swapchain_slot_selection_and_pacing() {
    use super::virtual_swapchain::{SlotState, pick_virtual_slot};

    let mut slots = [SlotState::default(); 3];
    // Round-robin starting at 0, 1, 2.
    assert_eq!(
        pick_virtual_slot(&slots, 0, true, false, |_| false),
        Some(0)
    );
    assert_eq!(
        pick_virtual_slot(&slots, 1, true, false, |_| false),
        Some(1)
    );
    assert_eq!(
        pick_virtual_slot(&slots, 2, true, false, |_| false),
        Some(2)
    );

    // Never pick an acquired or gpu_pending slot.
    slots[0].acquired = true;
    slots[1].gpu_pending = true;
    assert_eq!(
        pick_virtual_slot(&slots, 0, true, false, |_| false),
        Some(2)
    );

    // When compositor holds slot 2, wait (None) unless allow_busy_fallback is set or compositor isn't live.
    assert_eq!(pick_virtual_slot(&slots, 0, true, false, |s| s == 2), None);
    assert_eq!(
        pick_virtual_slot(&slots, 0, true, true, |s| s == 2),
        Some(2)
    );
    assert_eq!(
        pick_virtual_slot(&slots, 0, false, false, |s| s == 2),
        Some(2)
    );

    // If all slots are acquired or gpu_pending, even busy fallback cannot pick one.
    slots[2].acquired = true;
    assert_eq!(pick_virtual_slot(&slots, 0, true, true, |_| false), None);

    // Empty slice returns None safely.
    assert_eq!(pick_virtual_slot(&[], 0, false, true, |_| false), None);
}

#[test]
fn virtual_swapchain_copy_images_contract() {
    use super::virtual_swapchain::copy_swapchain_images;

    let imgs = [0x1111u64, 0x2222, 0x3333];

    // Null p_count returns error.
    assert_eq!(
        unsafe { copy_swapchain_images(&imgs, std::ptr::null_mut(), std::ptr::null_mut()) },
        VK_ERROR_INITIALIZATION_FAILED
    );

    // Count query (p_images == null) writes total count and returns VK_SUCCESS.
    let mut count = 0u32;
    assert_eq!(
        unsafe { copy_swapchain_images(&imgs, &mut count, std::ptr::null_mut()) },
        VK_SUCCESS
    );
    assert_eq!(count, 3);

    // Truncated buffer returns VK_INCOMPLETE and writes only capacity items.
    let mut out_small = [0u64; 2];
    count = 2;
    assert_eq!(
        unsafe { copy_swapchain_images(&imgs, &mut count, out_small.as_mut_ptr()) },
        VK_INCOMPLETE
    );
    assert_eq!(count, 2);
    assert_eq!(out_small, [0x1111, 0x2222]);

    // Full or oversized buffer returns VK_SUCCESS and sets count to total.
    let mut out_full = [0u64; 4];
    count = 4;
    assert_eq!(
        unsafe { copy_swapchain_images(&imgs, &mut count, out_full.as_mut_ptr()) },
        VK_SUCCESS
    );
    assert_eq!(count, 3);
    assert_eq!(&out_full[..3], &imgs);
    assert_eq!(out_full[3], 0);
}

#[test]
fn virtual_swapchain_merge_present_result_precedence() {
    // First error wins over subsequent errors and successes.
    assert_eq!(merge_present_result(VK_SUCCESS, VK_SUCCESS), VK_SUCCESS);
    assert_eq!(
        merge_present_result(VK_SUCCESS, VK_ERROR_OUT_OF_DATE_KHR),
        VK_ERROR_OUT_OF_DATE_KHR
    );
    assert_eq!(
        merge_present_result(VK_ERROR_OUT_OF_DATE_KHR, VK_SUCCESS),
        VK_ERROR_OUT_OF_DATE_KHR
    );
    assert_eq!(
        merge_present_result(VK_ERROR_INITIALIZATION_FAILED, VK_ERROR_OUT_OF_DATE_KHR),
        VK_ERROR_INITIALIZATION_FAILED
    );
    // Non-zero positive status (e.g. VK_SUBOPTIMAL_KHR = 1000001003) yields to errors, preserved over VK_SUCCESS.
    const VK_SUBOPTIMAL_KHR: i32 = 1000001003;
    assert_eq!(
        merge_present_result(VK_SUCCESS, VK_SUBOPTIMAL_KHR),
        VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        merge_present_result(VK_SUBOPTIMAL_KHR, VK_SUCCESS),
        VK_SUBOPTIMAL_KHR
    );
    assert_eq!(
        merge_present_result(VK_SUBOPTIMAL_KHR, VK_ERROR_OUT_OF_DATE_KHR),
        VK_ERROR_OUT_OF_DATE_KHR
    );
}

#[test]
fn virtual_swapchain_ffi_struct_layouts() {
    use std::mem::{offset_of, size_of};
    // VkAcquireNextImageInfoKHR layout.
    assert_eq!(offset_of!(AcquireNextImageInfo, s_type), 0);
    assert_eq!(offset_of!(AcquireNextImageInfo, next), size_of::<usize>());
    assert_eq!(
        offset_of!(AcquireNextImageInfo, swapchain),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(AcquireNextImageInfo, timeout),
        size_of::<usize>() * 2 + 8
    );
    assert_eq!(
        offset_of!(AcquireNextImageInfo, semaphore),
        size_of::<usize>() * 2 + 16
    );
    assert_eq!(
        offset_of!(AcquireNextImageInfo, fence),
        size_of::<usize>() * 2 + 24
    );
    assert_eq!(
        offset_of!(AcquireNextImageInfo, device_mask),
        size_of::<usize>() * 2 + 32
    );

    // VkImageFormatListCreateInfo layout.
    assert_eq!(offset_of!(ImageFormatListInfo, s_type), 0);
    assert_eq!(offset_of!(ImageFormatListInfo, next), size_of::<usize>());
    assert_eq!(
        offset_of!(ImageFormatListInfo, view_format_count),
        size_of::<usize>() * 2
    );

    // VkSemaphoreWaitInfo layout.
    assert_eq!(offset_of!(vkcapture::SemaphoreWaitInfo, s_type), 0);
    assert_eq!(
        offset_of!(vkcapture::SemaphoreWaitInfo, next),
        size_of::<usize>()
    );
    assert_eq!(
        offset_of!(vkcapture::SemaphoreWaitInfo, flags),
        size_of::<usize>() * 2
    );
    assert_eq!(
        offset_of!(vkcapture::SemaphoreWaitInfo, semaphore_count),
        size_of::<usize>() * 2 + 4
    );
    assert_eq!(
        offset_of!(vkcapture::SemaphoreWaitInfo, semaphores),
        size_of::<usize>() * 2 + 8
    );
    assert_eq!(
        offset_of!(vkcapture::SemaphoreWaitInfo, values),
        size_of::<usize>() * 3 + 8
    );
}

#[test]
fn creating_swapchain_falls_back_cleanly_when_virtual_unavailable() {
    // Unknown device / unsupported format must fall through to the real WSI vkCreateSwapchainKHR.
    let called_with = std::cell::Cell::new(None);
    let real = |_: usize, i: *const SwapchainInfo, _: usize, o: *mut u64| {
        called_with.set(Some(unsafe { (*i).format }));
        unsafe { *o = 0x5a5b };
        VK_SUCCESS
    };
    let info = SwapchainInfo {
        format: 122,
        ..swapchain_info(0x53, 0)
    };
    let mut out = 0u64;
    assert_eq!(
        creating_swapchain(&real, 0xd4, &info, 0, &mut out),
        VK_SUCCESS
    );
    assert_eq!(called_with.get(), Some(122));
    assert_eq!(out, 0x5a5b);
    assert!(
        !forget_swapchain(0xd4, 0x5a5b),
        "real fallback swapchain is not virtual"
    );
}

#[test]
fn virtual_swapchain_submit_lock_reentrancy_guard() {
    let q = 0x1234_5678usize;
    assert!(!virtual_swapchain::in_internal_submit());
    let inside =
        virtual_swapchain::with_queue_submit_lock(q, virtual_swapchain::in_internal_submit);
    assert!(inside);
    assert!(!virtual_swapchain::in_internal_submit());
    virtual_swapchain::forget_queue_submit_locks(&[q]);
}

#[test]
fn per_queue_submit_locks_do_not_serialize_distinct_queues() {
    let q1 = 0xdead_0001usize;
    let q2 = 0xdead_0002usize;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let b1 = std::sync::Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        virtual_swapchain::with_queue_submit_lock(q1, || {
            b1.wait();
        });
    });
    virtual_swapchain::with_queue_submit_lock(q2, || {
        barrier.wait();
    });
    t1.join().expect("queue 1 thread completed");
    virtual_swapchain::forget_queue_submit_locks(&[q1, q2]);
}

static QUEUE_LOCK_TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn fast_queue_submit_lock_serializes_same_queue_across_threads() {
    let _serial = QUEUE_LOCK_TEST_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let q = 0xfeed_0001usize;
    virtual_swapchain::ensure_queue_submit_lock(q);
    assert!(virtual_swapchain::is_in_fast_queue_table(q));

    let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let start = std::sync::Arc::new(std::sync::Barrier::new(4));

    let mut handles = Vec::new();
    for _ in 0..4 {
        let active = std::sync::Arc::clone(&active);
        let max_active = std::sync::Arc::clone(&max_active);
        let start = std::sync::Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            start.wait();
            for _ in 0..25 {
                virtual_swapchain::with_queue_submit_lock(q, || {
                    let prev = active.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    max_active.fetch_max(prev + 1, std::sync::atomic::Ordering::SeqCst);
                    std::thread::yield_now();
                    active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                });
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread completed");
    }
    assert_eq!(max_active.load(std::sync::atomic::Ordering::SeqCst), 1);
    virtual_swapchain::forget_queue_submit_locks(&[q]);
    assert!(!virtual_swapchain::is_in_fast_queue_table(q));
}

#[test]
fn fast_queue_submit_locks_allow_concurrent_distinct_queues() {
    let _serial = QUEUE_LOCK_TEST_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let queues = [0xfeed_1001usize, 0xfeed_1002usize, 0xfeed_1003usize];
    for &q in &queues {
        virtual_swapchain::ensure_queue_submit_lock(q);
        assert!(virtual_swapchain::is_in_fast_queue_table(q));
    }

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(queues.len()));
    let mut handles = Vec::new();
    for &q in &queues {
        let barrier = std::sync::Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            virtual_swapchain::with_queue_submit_lock(q, || {
                barrier.wait();
            });
        }));
    }
    for handle in handles {
        handle.join().expect("distinct queue thread completed");
    }
    virtual_swapchain::forget_queue_submit_locks(&queues);
    for &q in &queues {
        assert!(!virtual_swapchain::is_in_fast_queue_table(q));
    }
}

#[test]
fn queue_submit_locks_overflow_and_reuse_freed_fast_slots() {
    let _serial = QUEUE_LOCK_TEST_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let total = virtual_swapchain::FAST_QUEUE_SLOTS + 4;
    let queues: Vec<usize> = (0..total).map(|i| 0xfeed_2000usize + i).collect();

    for &q in &queues {
        virtual_swapchain::ensure_queue_submit_lock(q);
    }

    let fast_count = queues
        .iter()
        .filter(|&&q| virtual_swapchain::is_in_fast_queue_table(q))
        .count();
    let overflow_count = total - fast_count;
    assert!(fast_count > 0, "expected queues to claim fast table slots");
    assert!(
        fast_count <= virtual_swapchain::FAST_QUEUE_SLOTS,
        "cannot exceed fixed fast slot count"
    );
    assert!(
        overflow_count >= 4,
        "queues beyond FAST_QUEUE_SLOTS must spill into overflow map"
    );

    let overflow_q = *queues
        .iter()
        .find(|&&q| !virtual_swapchain::is_in_fast_queue_table(q))
        .expect("at least one overflow queue");
    let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let start = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let active = std::sync::Arc::clone(&active);
        let max_active = std::sync::Arc::clone(&max_active);
        let start = std::sync::Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            start.wait();
            for _ in 0..20 {
                virtual_swapchain::with_queue_submit_lock(overflow_q, || {
                    let prev = active.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    max_active.fetch_max(prev + 1, std::sync::atomic::Ordering::SeqCst);
                    std::thread::yield_now();
                    active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                });
            }
        }));
    }
    for handle in handles {
        handle.join().expect("overflow worker thread completed");
    }
    assert_eq!(max_active.load(std::sync::atomic::Ordering::SeqCst), 1);

    virtual_swapchain::forget_queue_submit_locks(&queues);
    for &q in &queues {
        assert!(!virtual_swapchain::is_in_fast_queue_table(q));
    }

    let reused = 0xfeed_3001usize;
    virtual_swapchain::ensure_queue_submit_lock(reused);
    assert!(
        virtual_swapchain::is_in_fast_queue_table(reused),
        "freed fast slot must be reusable after forget_queue_submit_locks"
    );
    virtual_swapchain::forget_queue_submit_locks(&[reused]);
}

#[test]
fn queue_submit_lock_handles_zero_queue_without_corrupting_fast_slots() {
    let _serial = QUEUE_LOCK_TEST_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let live = 0xfeed_4001usize;
    virtual_swapchain::ensure_queue_submit_lock(live);
    assert!(virtual_swapchain::is_in_fast_queue_table(live));

    virtual_swapchain::ensure_queue_submit_lock(0);
    assert!(!virtual_swapchain::is_in_fast_queue_table(0));
    let ran = virtual_swapchain::with_queue_submit_lock(0, virtual_swapchain::in_internal_submit);
    assert!(ran);
    assert!(!virtual_swapchain::is_in_fast_queue_table(0));

    virtual_swapchain::forget_queue_submit_locks(&[0]);
    assert!(virtual_swapchain::is_in_fast_queue_table(live));

    let second = 0xfeed_4002usize;
    virtual_swapchain::ensure_queue_submit_lock(second);
    assert!(virtual_swapchain::is_in_fast_queue_table(second));

    virtual_swapchain::forget_queue_submit_locks(&[live, second]);
}

#[test]
fn default_queue_family_parses_first_unflagged_queue() {
    assert_eq!(
        default_queue_family_from_create_info(std::ptr::null()),
        None
    );

    let prio = 1.0f32;
    let queues = [
        test_vk::QueueInfo {
            s_type: 2,
            next: 0,
            flags: 1,
            family: 0,
            count: 1,
            priorities: &prio,
        },
        test_vk::QueueInfo {
            s_type: 2,
            next: 0,
            flags: 0,
            family: 2,
            count: 0,
            priorities: &prio,
        },
        test_vk::QueueInfo {
            s_type: 2,
            next: 0,
            flags: 0,
            family: 3,
            count: 1,
            priorities: &prio,
        },
    ];
    let dev_info = vkcapture::DeviceCreateInfo {
        s_type: 3,
        next: 0,
        flags: 0,
        queue_count: queues.len() as u32,
        queues: queues.as_ptr() as usize,
        layer_count: 0,
        layers: 0,
        ext_count: 0,
        exts: std::ptr::null(),
        features: 0,
    };
    assert_eq!(
        default_queue_family_from_create_info(&dev_info as *const _ as *const u8),
        Some(3),
    );
}
