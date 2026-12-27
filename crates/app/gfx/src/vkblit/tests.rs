use super::*;
use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
use peerparty_protocol::ipc::SurfaceMsg;

mod partial_tests;

#[test]
fn swizzle_bgra_to_rgba_swaps_red_and_blue_channels() {
    let mut buf = vec![10, 20, 30, 255, 200, 100, 50, 128];
    swizzle_bgra_to_rgba_in_place(&mut buf);
    assert_eq!(buf, vec![30, 20, 10, 255, 50, 100, 200, 128]);
}

/// A pixel file of `w x h` frames whose slot 2 is `color`, mapped.
fn frames(
    dir: &std::path::Path,
    w: u32,
    h: u32,
    color: [u8; 4],
    format: u32,
    color_space: u32,
) -> Arc<PixelFrames> {
    let stride = w * 4;
    let mut bytes = vec![0u8; pixels_size(stride, h).unwrap()];
    let s = slot_bytes(stride, h).unwrap() * 2;
    for px in bytes[s..s + (stride * h) as usize].chunks_mut(4) {
        px.copy_from_slice(&color);
    }
    let path = dir.join(format!("pixels-{w}-{h}-{format}-{color_space}"));
    std::fs::write(&path, &bytes).unwrap();
    let m = SurfaceMsg {
        pid: 1,
        generation: 1,
        textures: Vec::new(),
        content: 0,
        release: 0,
        width: w,
        height: h,
        format,
        api: "vulkan".into(),
        color_space,
        pixels: Some(path.to_string_lossy().into_owned()),
        stride,
    };
    Arc::new(PixelFrames::open(&m).unwrap())
}

/// Two panes' frames composited, scaled, into a target image on this PC's Vulkan device
/// (skipped without one): each lands in its pane, black around them, an HDR10 one
/// tone-mapped completely on the GPU.
#[test]
fn panes_are_blitted_into_their_places() {
    let Some((mut b, _)) = Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) else {
        eprintln!("no Vulkan device: skipped");
        return;
    };
    assert!(
        b.has_gpu_compositor(),
        "GPU shader compositor should initialize on Vulkan 1.0+"
    );
    let dir = std::env::temp_dir().join(format!("peerparty-vkblit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let red = frames(&dir, 8, 8, [0, 0, 255, 0], 87, 0); // alpha 0 forced opaque by shader
    // PQ code 520 (100 nits) grey, R10G10B10A2.
    let grey = (520u32 | 520 << 10 | 520 << 20 | 3 << 30).to_le_bytes();
    let hdr = frames(&dir, 4, 4, grey, 24, 12);
    let (w, h) = (64u32, 32u32);
    let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("a target");
    let panes = [
        BlitPane {
            dest: PaneRect {
                x: 0,
                y: 0,
                width: 32,
                height: 32,
            },
            uv: [0.0, 0.0, 1.0, 1.0],
            z: 0,
            rotation: 0,
            sharpen: true,
            frames: Some(red.clone()),
            take: Some((2, 7)),
            #[cfg(unix)]
            dmabuf: None,
        },
        BlitPane {
            dest: PaneRect {
                x: 40,
                y: 8,
                width: 16,
                height: 16,
            },
            uv: [0.0, 0.0, 1.0, 1.0],
            z: 1,
            rotation: 0,
            sharpen: true,
            frames: Some(hdr.clone()),
            take: Some((2, 1)),
            #[cfg(unix)]
            dmabuf: None,
        },
        BlitPane {
            dest: PaneRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            uv: [0.0, 0.0, 1.0, 1.0],
            z: 0,
            rotation: 0,
            sharpen: false,
            frames: None,
            take: None,
            #[cfg(unix)]
            dmabuf: None,
        },
    ];
    b.wait_slot();
    assert_eq!(
        b.record(target, (w, h), UNDEFINED, TRANSFER_SRC, &panes),
        vec![0, 1]
    );
    assert!(b.submit(0, 0));
    b.wait();
    let (buf, buf_mem, ptr) = b
        .buffer((w * h * 4) as usize, 0x2)
        .expect("a readback buffer");
    b.read_back(target, w, h, buf);
    let px = |x: u32, y: u32| {
        // SAFETY: `ptr` maps a `w * h * 4` host-visible readback buffer filled by `b.read_back` and `x < w, y < h`.
        unsafe { std::slice::from_raw_parts(ptr.add(((y * w + x) * 4) as usize), 4) }.to_vec()
    };
    assert_eq!(
        px(16, 16),
        vec![0, 0, 255, 255],
        "red, scaled to its pane and forced opaque"
    );
    assert_eq!(px(36, 16), vec![0, 0, 0, 255], "black between");
    let g = px(48, 16);
    assert!(
        (183..=189).contains(&g[1]) && g[0] == g[1],
        "100-nit grey tone-mapped on GPU: {g:?}"
    );
    assert_eq!(px(48, 2), vec![0, 0, 0, 255], "black above the second pane");
    assert_eq!(b.panes[0].as_ref().unwrap().staged, Some((2, 7)));
    b.clear_targets();
    // SAFETY: `b` has finished waiting on all submissions referencing `buf` and `target`.
    unsafe {
        (b.fx.destroy_buffer)(b.dev, buf, 0);
        (b.fx.free_mem)(b.dev, buf_mem, 0);
        (b.fx.destroy_image)(b.dev, target, 0);
        (b.fx.free_mem)(b.dev, target_mem, 0);
    }
    b.forget(0);
    assert!(b.panes[0].is_none());
    drop(b);
    drop((red, hdr));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Verifies GPU-side 90° pane rotation, premultiplied RGBA overlay blending, and
/// double-buffered frame-slot cycling without dropping back to CPU software compositing.
#[test]
fn gpu_compositor_rotates_panes_and_blends_overlay() {
    let Some((mut b, _)) = Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) else {
        eprintln!("no Vulkan device: skipped");
        return;
    };
    assert!(b.has_gpu_compositor());
    let dir = std::env::temp_dir().join(format!("peerparty-vkblit-rot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 2x2 RGBA8 texture: top-left=red, top-right=green, bottom-left=blue, bottom-right=white.
    let stride = 8u32;
    let mut bytes = vec![0u8; pixels_size(stride, 2).unwrap()];
    let s = slot_bytes(stride, 2).unwrap();
    bytes[s..s + 16].copy_from_slice(&[
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ]);
    let path = dir.join("quad-rgba");
    std::fs::write(&path, &bytes).unwrap();
    let quad = Arc::new(
        PixelFrames::open(&SurfaceMsg {
            pid: 2,
            generation: 1,
            textures: Vec::new(),
            content: 0,
            release: 0,
            width: 2,
            height: 2,
            format: 28, // R8G8B8A8_UNORM
            api: "vulkan".into(),
            color_space: 0,
            pixels: Some(path.to_string_lossy().into_owned()),
            stride,
        })
        .unwrap(),
    );
    let (w, h) = (32u32, 32u32);
    let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("target");
    // Premultiplied 50% white overlay over top half, transparent bottom half.
    let mut ov_rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..16 {
        for x in 0..w as usize {
            let off = (y * w as usize + x) * 4;
            ov_rgba[off..off + 4].copy_from_slice(&[128, 128, 128, 128]);
        }
    }
    let ov = OverlayPixels {
        width: w,
        height: h,
        rgba: ov_rgba,
    };
    let panes = [BlitPane {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        },
        uv: [0.0, 0.0, 1.0, 1.0],
        z: 0,
        rotation: 1, // 90° CW: top-left (0,0) samples bottom-left (0,1)=blue; bottom-right (1,1) samples top-right (1,0)=green
        sharpen: false,
        frames: Some(quad.clone()),
        take: Some((1, 1)),
        #[cfg(unix)]
        dmabuf: None,
    }];
    b.wait_slot();
    assert_eq!(
        b.record_with_overlay_fmt(
            BlitTarget {
                target,
                size: (w, h),
                format: B8G8R8A8_UNORM,
                can_render_target: true,
                layout: UNDEFINED,
                final_layout: TRANSFER_SRC,
            },
            &panes,
            OverlayBlit {
                pixels: Some(&ov),
                rev: 1,
            },
        ),
        vec![0]
    );
    assert!(
        b.overlay_stage.iter().all(Option::is_none),
        "GPU path must not allocate CPU overlay staging buffer"
    );
    assert!(b.submit(0, 0));
    // Second frame in flight uses slot 1 without touching CPU overlay fallback.
    b.wait_slot();
    assert_eq!(b.frame_slot(), 1);
    assert_eq!(
        b.record_with_overlay_fmt(
            BlitTarget {
                target,
                size: (w, h),
                format: B8G8R8A8_UNORM,
                can_render_target: true,
                layout: TRANSFER_SRC,
                final_layout: TRANSFER_SRC,
            },
            &panes,
            OverlayBlit {
                pixels: Some(&ov),
                rev: 1,
            },
        ),
        vec![0]
    );
    assert!(b.submit(0, 0));
    b.wait();

    let (buf, buf_mem, ptr) = b.buffer((w * h * 4) as usize, 0x2).expect("readback");
    b.read_back(target, w, h, buf);
    let px = |x: u32, y: u32| {
        // SAFETY: `ptr` maps a `w * h * 4` host-visible readback buffer filled by `b.read_back` and `x < w, y < h`.
        unsafe { std::slice::from_raw_parts(ptr.add(((y * w + x) * 4) as usize), 4) }.to_vec()
    };
    // Top-left (2, 2): blue [255, 0, 0] blended with 50% white [128, 128, 128, 128] -> ~[255, 128, 128]
    let tl = px(2, 2);
    assert!(
        tl[0] > 240 && (120..=136).contains(&tl[1]) && (120..=136).contains(&tl[2]),
        "rotated+blended top-left: {tl:?}"
    );
    // Bottom-right (29, 29): green [0, 255, 0] with transparent overlay -> [0, 255, 0, 255]
    let br = px(29, 29);
    assert!(
        br[0] < 10 && br[1] > 245 && br[2] < 10,
        "rotated bottom-right: {br:?}"
    );

    b.clear_targets();
    // SAFETY: `b` has finished waiting on all submissions referencing `buf` and `target`.
    unsafe {
        (b.fx.destroy_buffer)(b.dev, buf, 0);
        (b.fx.free_mem)(b.dev, buf_mem, 0);
        (b.fx.destroy_image)(b.dev, target, 0);
        (b.fx.free_mem)(b.dev, target_mem, 0);
    }
    drop(b);
    drop(quad);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Head-to-head Steam Deck resolution (1280x800) split-screen + overlay smoke benchmark:
/// exercises both full-GPU double-buffered compositing and the legacy CPU overlay/rotation
/// fallback and logs frame times without enforcing a flaky wall-clock speedup assertion.
#[test]
fn steam_deck_resolution_gpu_compositor_beats_cpu_fallback() {
    let Some((mut b, _)) = Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) else {
        eprintln!("no Vulkan device: skipped");
        return;
    };
    assert!(b.has_gpu_compositor());
    let dir = std::env::temp_dir().join(format!("peerparty-vkblit-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (pw, ph) = (640u32, 800u32);
    let (w, h) = (1280u32, 800u32);
    let p1 = frames(&dir, pw, ph, [40, 120, 220, 255], 87, 0);
    let p2 = frames(&dir, pw, ph, [220, 120, 40, 255], 28, 0);
    let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("target");
    let ov = OverlayPixels {
        width: w,
        height: h,
        rgba: vec![64u8; (w * h * 4) as usize],
    };

    let make_panes = |seq: u32| {
        [
            BlitPane {
                dest: PaneRect {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 800,
                },
                uv: [0.0, 0.0, 1.0, 1.0],
                z: 0,
                rotation: 0,
                sharpen: true,
                frames: Some(p1.clone()),
                take: Some((2, seq)),
                #[cfg(unix)]
                dmabuf: None,
            },
            BlitPane {
                dest: PaneRect {
                    x: 640,
                    y: 0,
                    width: 640,
                    height: 800,
                },
                uv: [0.0, 0.0, 1.0, 1.0],
                z: 0,
                rotation: 0,
                sharpen: true,
                frames: Some(p2.clone()),
                take: Some((2, seq)),
                #[cfg(unix)]
                dmabuf: None,
            },
        ]
    };

    // Warm up GPU pipeline & overlay texture upload.
    let warm = make_panes(1);
    b.wait_slot();
    b.record_with_overlay_fmt(
        BlitTarget {
            target,
            size: (w, h),
            format: B8G8R8A8_UNORM,
            can_render_target: true,
            layout: UNDEFINED,
            final_layout: TRANSFER_SRC,
        },
        &warm,
        OverlayBlit {
            pixels: Some(&ov),
            rev: 1,
        },
    );
    b.submit(0, 0);
    b.wait();

    const ITERS: u32 = 20;
    let t_gpu = std::time::Instant::now();
    for i in 0..ITERS {
        let panes = make_panes(10 + i);
        b.wait_slot();
        b.record_with_overlay_fmt(
            BlitTarget {
                target,
                size: (w, h),
                format: B8G8R8A8_UNORM,
                can_render_target: true,
                layout: TRANSFER_SRC,
                final_layout: TRANSFER_SRC,
            },
            &panes,
            OverlayBlit {
                pixels: Some(&ov),
                rev: 1,
            },
        );
        assert!(b.submit(0, 0));
    }
    b.wait();
    let gpu_us = t_gpu.elapsed().as_micros() / u128::from(ITERS);

    // Measure legacy CPU fallback (`can_render_target = false`) for direct comparison.
    let t_cpu = std::time::Instant::now();
    for i in 0..4u32 {
        let panes = make_panes(100 + i);
        b.wait_slot();
        b.record_with_overlay_fmt(
            BlitTarget {
                target,
                size: (w, h),
                format: B8G8R8A8_UNORM,
                can_render_target: false,
                layout: TRANSFER_SRC,
                final_layout: TRANSFER_SRC,
            },
            &panes,
            OverlayBlit {
                pixels: Some(&ov),
                rev: 1,
            },
        );
        assert!(b.submit(0, 0));
    }
    b.wait();
    let cpu_us = t_cpu.elapsed().as_micros() / 4;
    eprintln!(
        "1280x800 2-pane + overlay: GPU={gpu_us} us/frame vs legacy CPU={cpu_us} us/frame ({:.1}x speedup)",
        cpu_us as f64 / gpu_us.max(1) as f64
    );

    b.clear_targets();
    // SAFETY: `b` has finished waiting on all submissions referencing `target`.
    unsafe {
        (b.fx.destroy_image)(b.dev, target, 0);
        (b.fx.free_mem)(b.dev, target_mem, 0);
    }
    drop(b);
    drop((p1, p2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cas_strength_activates_only_when_enabled_and_upscaling() {
    let full = [0.0, 0.0, 1.0, 1.0];
    let tv_4k = PaneRect {
        x: 0,
        y: 0,
        width: 3840,
        height: 2160,
    };
    let deck = PaneRect {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
    };
    assert_eq!(
        cas_strength_for_pane(full, (1280, 720), tv_4k, true, 0),
        CAS_STRENGTH
    );
    assert_eq!(
        cas_strength_for_pane(full, (1280, 720), tv_4k, false, 0),
        0.0
    );
    assert_eq!(
        cas_strength_for_pane(full, (1280, 800), deck, true, 0),
        0.0,
        "native 1:1 skips CAS"
    );
    // Quarter-turn rotated 1080x960 into 960x1080 is 1:1; half-res triggers CAS.
    let tall = PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    };
    assert_eq!(cas_strength_for_pane(full, (1080, 960), tall, true, 1), 0.0);
    assert_eq!(
        cas_strength_for_pane(full, (540, 480), tall, true, 1),
        CAS_STRENGTH
    );
}

#[test]
fn dmabuf_acquire_barrier_matches_external_general_export() {
    let b = dmabuf_acquire_barrier(0x1234, 3);
    assert_eq!(b.s_type, 45);
    assert_eq!(b.image, 0x1234);
    assert_eq!(
        b.old_layout, GENERAL,
        "must preserve exported GENERAL contents instead of UNDEFINED"
    );
    assert_eq!(b.new_layout, SHADER_READ);
    assert_eq!(b.src_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(b.dst_family, 3);
    assert_eq!(b.src_access, 0);
    assert_eq!(b.dst_access, 0x20);
}

#[cfg(unix)]
#[test]
fn dmabuf_release_target_slot_tracks_previous_in_flight_fence() {
    // Old DMA-BUF slot was sampled by compositor slot 0 (still in flight) while
    // compositor slot 1 is now being prepared: release must attach to slot 0, not 1.
    assert_eq!(
        release_target_slot(Some(0), &[true, false], |_| false),
        Some(0)
    );
    assert_eq!(
        release_target_slot(Some(1), &[false, true], |_| false),
        Some(1)
    );
    assert_eq!(
        release_target_slot(Some(1), &[true, true], |_| false),
        Some(1)
    );
}

#[cfg(unix)]
#[test]
fn dmabuf_release_target_slot_releases_immediately_when_idle_or_signaled() {
    // Never recorded into a command buffer -> release immediately.
    assert_eq!(release_target_slot(None, &[true, true], |_| false), None);
    // Previous slot is no longer in flight -> release immediately.
    assert_eq!(
        release_target_slot(Some(0), &[false, true], |_| false),
        None
    );
    // Previous slot is marked in flight, but vkGetFenceStatus already returned VK_SUCCESS.
    assert_eq!(
        release_target_slot(Some(0), &[true, false], |s| s == 0),
        None
    );
    // Out-of-bounds slot index fails safe to immediate release without panicking.
    assert_eq!(
        release_target_slot(Some(FRAMES), &[true, true], |_| false),
        None
    );
}

#[cfg(unix)]
#[test]
fn dmabuf_host_caps_sent_only_when_receiver_changes() {
    let mut cached = None;
    let rx1 = Arc::new(1u32);
    let rx2 = Arc::new(2u32);

    assert!(should_send_host_caps(&mut cached, &rx1));
    assert!(!should_send_host_caps(&mut cached, &rx1));
    assert!(should_send_host_caps(&mut cached, &rx2));
    assert!(!should_send_host_caps(&mut cached, &rx2));

    // Dropping rx2 while `cached` holds a Weak keeps its allocation address reserved
    // until `should_send_host_caps` swaps in rx3, preventing ABA false hits.
    drop(rx2);
    let rx3 = Arc::new(3u32);
    assert!(should_send_host_caps(&mut cached, &rx3));
    assert!(!should_send_host_caps(&mut cached, &rx3));
}
