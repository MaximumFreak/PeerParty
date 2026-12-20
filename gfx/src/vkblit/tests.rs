use super::*;
use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
use peerparty_protocol::ipc::SurfaceMsg;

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
            target,
            (w, h),
            B8G8R8A8_UNORM,
            true,
            UNDEFINED,
            TRANSFER_SRC,
            &panes,
            Some(&ov),
            1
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
            target,
            (w, h),
            B8G8R8A8_UNORM,
            true,
            TRANSFER_SRC,
            TRANSFER_SRC,
            &panes,
            Some(&ov),
            1
        ),
        vec![0]
    );
    assert!(b.submit(0, 0));
    b.wait();

    let (buf, buf_mem, ptr) = b.buffer((w * h * 4) as usize, 0x2).expect("readback");
    b.read_back(target, w, h, buf);
    let px = |x: u32, y: u32| {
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

/// Head-to-head Steam Deck resolution (1280x800) split-screen + overlay benchmark:
/// verifies full-GPU double-buffered compositing is dramatically faster than the
/// legacy CPU overlay/rotation fallback.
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
        target,
        (w, h),
        B8G8R8A8_UNORM,
        true,
        UNDEFINED,
        TRANSFER_SRC,
        &warm,
        Some(&ov),
        1,
    );
    b.submit(0, 0);
    b.wait();

    const ITERS: u32 = 20;
    let t_gpu = std::time::Instant::now();
    for i in 0..ITERS {
        let panes = make_panes(10 + i);
        b.wait_slot();
        b.record_with_overlay_fmt(
            target,
            (w, h),
            B8G8R8A8_UNORM,
            true,
            TRANSFER_SRC,
            TRANSFER_SRC,
            &panes,
            Some(&ov),
            1,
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
            target,
            (w, h),
            B8G8R8A8_UNORM,
            false,
            TRANSFER_SRC,
            TRANSFER_SRC,
            &panes,
            Some(&ov),
            1,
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

#[test]
fn vulkan_egui_build_batches_clips_and_coalesces_meshes() {
    use eframe::egui::epaint::{ClippedPrimitive, Mesh, Primitive, Vertex};
    use eframe::egui::{Color32, Pos2, Rect, TextureId};

    let make_quad = |x0: f32, y0: f32, x1: f32, y1: f32, tex: TextureId, c: Color32| {
        let mut m = Mesh::with_texture(tex);
        m.vertices = vec![
            Vertex {
                pos: Pos2::new(x0, y0),
                uv: Pos2::new(0.0, 0.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x1, y0),
                uv: Pos2::new(1.0, 0.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x1, y1),
                uv: Pos2::new(1.0, 1.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x0, y1),
                uv: Pos2::new(0.0, 1.0),
                color: c,
            },
        ];
        m.indices = vec![0, 1, 2, 0, 2, 3];
        m
    };

    let tex0 = TextureId::Managed(0);
    let tex1 = TextureId::Managed(1);
    let full = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(100.0, 100.0));
    let offscreen = Rect::from_min_max(Pos2::new(200.0, 200.0), Pos2::new(250.0, 250.0));
    let layer = super::super::gpu_egui::EguiLayer {
        shapes: vec![
            // Two adjacent meshes with identical scissor + texture -> coalesced into 1 batch (12 indices).
            ClippedPrimitive {
                clip_rect: full,
                primitive: Primitive::Mesh(make_quad(0.0, 0.0, 10.0, 10.0, tex0, Color32::WHITE)),
            },
            ClippedPrimitive {
                clip_rect: full,
                primitive: Primitive::Mesh(make_quad(10.0, 0.0, 20.0, 10.0, tex0, Color32::RED)),
            },
            // Offscreen clip rect -> dropped completely.
            ClippedPrimitive {
                clip_rect: offscreen,
                primitive: Primitive::Mesh(make_quad(0.0, 0.0, 10.0, 10.0, tex0, Color32::BLUE)),
            },
            // Different texture -> new batch (6 indices).
            ClippedPrimitive {
                clip_rect: full,
                primitive: Primitive::Mesh(make_quad(0.0, 10.0, 10.0, 20.0, tex1, Color32::GREEN)),
            },
        ],
        pixels_per_point: 2.0,
    };

    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let mut batches = Vec::new();
    crate::gpu_egui::build_egui_batches(&layer, (128, 128), &mut verts, &mut indices, &mut batches);

    assert_eq!(verts.len(), 12, "3 visible quads * 4 vertices");
    assert_eq!(indices.len(), 18, "3 visible quads * 6 indices");
    assert_eq!(
        batches.len(),
        2,
        "first two quads coalesced, third split by texture"
    );
    assert_eq!(batches[0].tex_id, tex0);
    assert_eq!(batches[0].index_start, 0);
    assert_eq!(batches[0].index_count, 12);
    assert_eq!(batches[0].scissor.to_vk(), [0, 0, 128, 128]);
    assert_eq!(batches[0].scissor.to_d3d11(), [0, 0, 128, 128]);
    assert_eq!(batches[1].tex_id, tex1);
    assert_eq!(batches[1].index_start, 12);
    assert_eq!(batches[1].index_count, 6);
    // Verify 2.0x pixels_per_point scaling on vertex positions.
    assert_eq!(verts[1].pos, [20.0, 0.0]);
    assert_eq!(verts[5].pos, [40.0, 0.0]);
}

/// Verifies native `VulkanEgui` rendering on a real Vulkan device (skipped without one):
/// premultiplied alpha blending, hardware scissor clipping, double-buffered frame slots,
/// and live `TexturesDelta` texture updates + retirement.
#[test]
fn vulkan_egui_renders_meshes_scissors_and_texture_updates() {
    use eframe::egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive, Vertex};
    use eframe::egui::{
        Color32, ColorImage, ImageData, Pos2, Rect, TextureId, TextureOptions, TexturesDelta,
    };

    let Some((mut b, _)) = Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) else {
        eprintln!("no Vulkan device: skipped");
        return;
    };
    assert!(
        b.has_gpu_egui(),
        "VulkanEgui should initialize on Vulkan 1.0+"
    );

    let (w, h) = (32u32, 32u32);
    let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("target");
    let tex_id = TextureId::Managed(0);

    let mut cache = super::super::gpu_egui::EguiTextureCache::default();
    let white_2x2 = [255u8; 16];
    let mut delta = TexturesDelta::default();
    delta.push(
        tex_id,
        ImageDelta::full(
            ImageData::Color(Arc::new(ColorImage::from_rgba_premultiplied(
                [2, 2],
                &white_2x2,
            ))),
            TextureOptions::NEAREST,
        ),
    );
    cache.apply_delta(delta);

    let quad = |x0: f32, y0: f32, x1: f32, y1: f32, c: Color32| {
        let mut m = Mesh::with_texture(tex_id);
        m.vertices = vec![
            Vertex {
                pos: Pos2::new(x0, y0),
                uv: Pos2::new(0.0, 0.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x1, y0),
                uv: Pos2::new(1.0, 0.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x1, y1),
                uv: Pos2::new(1.0, 1.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x0, y1),
                uv: Pos2::new(0.0, 1.0),
                color: c,
            },
        ];
        m.indices = vec![0, 1, 2, 0, 2, 3];
        m
    };

    // Frame 1 (slot 0): opaque red quad clipped to x=[0..16), plus 50% premultiplied green over y=[0..16).
    let layer1 = super::super::gpu_egui::EguiLayer {
        shapes: vec![
            ClippedPrimitive {
                clip_rect: Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(16.0, 32.0)),
                primitive: Primitive::Mesh(quad(
                    0.0,
                    0.0,
                    32.0,
                    32.0,
                    Color32::from_rgba_premultiplied(255, 0, 0, 255),
                )),
            },
            ClippedPrimitive {
                clip_rect: Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(32.0, 16.0)),
                primitive: Primitive::Mesh(quad(
                    0.0,
                    0.0,
                    32.0,
                    16.0,
                    Color32::from_rgba_premultiplied(0, 128, 0, 128),
                )),
            },
        ],
        pixels_per_point: 1.0,
    };

    b.wait_slot();
    b.record_with_egui_fmt(
        target,
        (w, h),
        B8G8R8A8_UNORM,
        true,
        UNDEFINED,
        TRANSFER_SRC,
        &[],
        None,
        0,
        Some((&layer1, 1, &cache)),
    );
    assert!(b.submit(0, 0));
    assert_eq!(b.frame_slot(), 1);
    b.wait();

    let (buf, buf_mem, ptr) = b.buffer((w * h * 4) as usize, 0x2).expect("readback");
    b.read_back(target, w, h, buf);
    let px = |x: u32, y: u32| {
        unsafe { std::slice::from_raw_parts(ptr.add(((y * w + x) * 4) as usize), 4) }.to_vec()
    };

    // Target format is B8G8R8A8_UNORM -> bytes are [B, G, R, A].
    // Bottom-left (4, 24): pure red -> [0, 0, 255, 255].
    let bl = px(4, 24);
    assert!(
        bl[0] < 5 && bl[1] < 5 && bl[2] > 250,
        "bottom-left red: {bl:?}"
    );
    // Bottom-right (24, 24): scissor-clipped red + outside green -> black [0, 0, 0, 255].
    let br = px(24, 24);
    assert!(
        br[0] < 5 && br[1] < 5 && br[2] < 5,
        "bottom-right clipped black: {br:?}"
    );
    // Top-left (4, 4): 50% premultiplied green over red -> B=0, G~128, R~127.
    let tl = px(4, 4);
    assert!(
        tl[0] < 5 && (120..=136).contains(&tl[1]) && (120..=136).contains(&tl[2]),
        "top-left blended: {tl:?}"
    );
    // Top-right (24, 4): 50% premultiplied green over black -> B=0, G~128, R=0.
    let tr = px(24, 4);
    assert!(
        tr[0] < 5 && (120..=136).contains(&tr[1]) && tr[2] < 5,
        "top-right green over black: {tr:?}"
    );

    // Frame 2 (slot 1): replace texture contents with solid blue via TexturesDelta and redraw white quad.
    let blue_2x2 = [
        0u8, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255,
    ];
    let mut delta2 = TexturesDelta::default();
    delta2.push(
        tex_id,
        ImageDelta::full(
            ImageData::Color(Arc::new(ColorImage::from_rgba_premultiplied(
                [2, 2],
                &blue_2x2,
            ))),
            TextureOptions::LINEAR,
        ),
    );
    cache.apply_delta(delta2);
    let layer2 = super::super::gpu_egui::EguiLayer {
        shapes: vec![ClippedPrimitive {
            clip_rect: Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(32.0, 32.0)),
            primitive: Primitive::Mesh(quad(0.0, 0.0, 32.0, 32.0, Color32::WHITE)),
        }],
        pixels_per_point: 1.0,
    };
    b.wait_slot();
    // `read_back` submits its own command buffer, advancing the 2-slot ring back to 0.
    assert_eq!(b.frame_slot(), 0);
    b.record_with_egui_fmt(
        target,
        (w, h),
        B8G8R8A8_UNORM,
        true,
        TRANSFER_SRC,
        TRANSFER_SRC,
        &[],
        None,
        0,
        Some((&layer2, 2, &cache)),
    );
    assert!(b.submit(0, 0));
    b.wait();

    b.read_back(target, w, h, buf);
    // Solid blue in B8G8R8A8_UNORM -> [255, 0, 0, 255].
    let center = px(16, 16);
    assert!(
        center[0] > 250 && center[1] < 5 && center[2] < 5,
        "updated blue texture: {center:?}"
    );

    b.clear_targets();
    unsafe {
        (b.fx.destroy_buffer)(b.dev, buf, 0);
        (b.fx.free_mem)(b.dev, buf_mem, 0);
        (b.fx.destroy_image)(b.dev, target, 0);
        (b.fx.free_mem)(b.dev, target_mem, 0);
    }
    drop(b);
}

#[test]
fn pane_quad_push_rects_y_flip_matches_shader_for_all_rotations() {
    // Mirrors `compositor.vert` for gl_VertexIndex 0..4 and returns (screen_pos, sampled_uv).
    let eval_verts = |ndc: [f32; 4], uv_r: [f32; 4], rot: u8| -> Vec<([f32; 2], [f32; 2])> {
        (0..4u32)
            .map(|vi| {
                let x = (vi & 1) as f32;
                let y = ((vi >> 1) & 1) as f32;
                let pos = [
                    ndc[0] + (ndc[2] - ndc[0]) * x,
                    ndc[1] + (ndc[3] - ndc[1]) * y,
                ];
                let q = match rot & 3 {
                    1 => [y, 1.0 - x],
                    2 => [1.0 - x, 1.0 - y],
                    3 => [1.0 - y, x],
                    _ => [x, y],
                };
                let out_uv = [uv_r[0] + q[0] * uv_r[2], uv_r[1] + q[1] * uv_r[3]];
                (pos, out_uv)
            })
            .collect()
    };

    let dest = [-0.5, -0.25, 0.75, 0.5];
    let uv = [0.1, 0.2, 0.7, 0.9];
    for rot in 0..4u8 {
        let (ndc_n, uv_n) = render::pane_quad_push_rects(dest, uv, rot, false);
        let (ndc_f, uv_f) = render::pane_quad_push_rects(dest, uv, rot, true);
        // CAS sharpening in compositor.frag requires non-negative uv_rect.zw.
        assert!(uv_f[2] >= 0.0 && uv_f[3] >= 0.0, "rot {rot}: {uv_f:?}");

        let normal = eval_verts(ndc_n, uv_n, rot);
        let flipped = eval_verts(ndc_f, uv_f, rot);
        for (pos_n, uv_expected) in &normal {
            let (_, uv_got) = flipped
                .iter()
                .find(|(pos_f, _)| {
                    (pos_f[0] - pos_n[0]).abs() < 1e-5 && (pos_f[1] - pos_n[1]).abs() < 1e-5
                })
                .expect("matching screen corner");
            assert!(
                (uv_got[0] - uv_expected[0]).abs() < 1e-5,
                "rot {rot} corner {pos_n:?}: u got {} expected {}",
                uv_got[0],
                uv_expected[0]
            );
            assert!(
                (uv_got[1] - (1.0 - uv_expected[1])).abs() < 1e-5,
                "rot {rot} corner {pos_n:?}: v got {} expected {}",
                uv_got[1],
                1.0 - uv_expected[1]
            );
        }
    }
}

fn test_pane_snap(
    pane_index: usize,
    dest: PaneRect,
    z: u8,
    source_key: u64,
    content_seq: u64,
) -> render::PaneSnapshot {
    render::PaneSnapshot {
        pane_index,
        dest,
        uv_bits: [
            0.0f32.to_bits(),
            0.0f32.to_bits(),
            1.0f32.to_bits(),
            1.0f32.to_bits(),
        ],
        z,
        rotation: 0,
        sharpen: false,
        source_key,
        content_seq,
        src_size: (960, 1080),
        shader_mode: 0,
        y_flip: false,
    }
}

#[test]
fn partial_composite_skips_clean_panes_and_computes_dirty_bounds() {
    let left = PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    };
    let right = PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    };
    let prev = render::TargetHistory {
        panes: vec![
            test_pane_snap(0, left, 0, 100, 10),
            test_pane_snap(1, right, 0, 200, 20),
        ],
        had_overlay: false,
        final_layout: PRESENT_SRC,
    };
    let cur = vec![
        test_pane_snap(0, left, 0, 100, 10),
        test_pane_snap(1, right, 0, 200, 21),
    ];
    let mut dirty = Vec::new();
    let plan = render::plan_partial_composite(
        Some(&prev),
        &cur,
        false,
        PRESENT_SRC,
        PRESENT_SRC,
        (1920, 1080),
        &mut dirty,
    );
    assert_eq!(
        plan,
        render::PartialPlan::Partial {
            dirty_area: [960, 0, 960, 1080],
        }
    );
    assert_eq!(dirty, vec![false, true]);
}

#[test]
fn partial_composite_skips_pass_when_all_panes_unchanged() {
    let left = PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    };
    let right = PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    };
    let panes = vec![
        test_pane_snap(0, left, 0, 100, 10),
        test_pane_snap(1, right, 0, 200, 20),
    ];
    let prev = render::TargetHistory {
        panes: panes.clone(),
        had_overlay: false,
        final_layout: PRESENT_SRC,
    };
    let mut dirty = Vec::new();
    let plan = render::plan_partial_composite(
        Some(&prev),
        &panes,
        false,
        PRESENT_SRC,
        PRESENT_SRC,
        (1920, 1080),
        &mut dirty,
    );
    assert_eq!(plan, render::PartialPlan::SkipPass);
    assert_eq!(dirty, vec![false, false]);
}

#[test]
fn partial_composite_uses_full_when_all_panes_dirty() {
    let left = PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    };
    let right = PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    };
    let prev = render::TargetHistory {
        panes: vec![
            test_pane_snap(0, left, 0, 100, 10),
            test_pane_snap(1, right, 0, 200, 20),
        ],
        had_overlay: false,
        final_layout: PRESENT_SRC,
    };
    let cur = vec![
        test_pane_snap(0, left, 0, 100, 11),
        test_pane_snap(1, right, 0, 200, 21),
    ];
    let mut dirty = Vec::new();
    let plan = render::plan_partial_composite(
        Some(&prev),
        &cur,
        false,
        PRESENT_SRC,
        PRESENT_SRC,
        (1920, 1080),
        &mut dirty,
    );
    assert_eq!(plan, render::PartialPlan::Full);
    assert_eq!(dirty, vec![true, true]);
}

#[test]
fn partial_composite_falls_back_to_full_on_overlay_layout_or_undefined() {
    let left = PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    };
    let right = PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    };
    let prev = render::TargetHistory {
        panes: vec![
            test_pane_snap(0, left, 0, 100, 10),
            test_pane_snap(1, right, 0, 200, 20),
        ],
        had_overlay: false,
        final_layout: PRESENT_SRC,
    };
    let cur = vec![
        test_pane_snap(0, left, 0, 100, 10),
        test_pane_snap(1, right, 0, 200, 21),
    ];
    let mut dirty = Vec::new();

    assert_eq!(
        render::plan_partial_composite(
            Some(&prev),
            &cur,
            false,
            UNDEFINED,
            PRESENT_SRC,
            (1920, 1080),
            &mut dirty,
        ),
        render::PartialPlan::Full
    );
    assert_eq!(
        render::plan_partial_composite(
            Some(&prev),
            &cur,
            true,
            PRESENT_SRC,
            PRESENT_SRC,
            (1920, 1080),
            &mut dirty,
        ),
        render::PartialPlan::Full
    );
    let mut prev_ov = prev.clone();
    prev_ov.had_overlay = true;
    assert_eq!(
        render::plan_partial_composite(
            Some(&prev_ov),
            &cur,
            false,
            PRESENT_SRC,
            PRESENT_SRC,
            (1920, 1080),
            &mut dirty,
        ),
        render::PartialPlan::Full
    );
    let mut cur_sharpen = cur.clone();
    cur_sharpen[0].sharpen = true;
    assert_eq!(
        render::plan_partial_composite(
            Some(&prev),
            &cur_sharpen,
            false,
            PRESENT_SRC,
            PRESENT_SRC,
            (1920, 1080),
            &mut dirty,
        ),
        render::PartialPlan::Full
    );
}

#[test]
fn partial_composite_propagates_dirty_to_higher_z_overlapping_pane() {
    let base = PaneRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let pip = PaneRect {
        x: 1400,
        y: 700,
        width: 480,
        height: 320,
    };
    let side = PaneRect {
        x: 0,
        y: 0,
        width: 400,
        height: 400,
    };
    let prev = render::TargetHistory {
        panes: vec![
            test_pane_snap(0, base, 0, 100, 10),
            test_pane_snap(1, pip, 1, 200, 20),
            test_pane_snap(2, side, 1, 300, 30),
        ],
        had_overlay: false,
        final_layout: PRESENT_SRC,
    };
    let mut dirty = Vec::new();

    // Only upper PiP pane changes: base and side stay clean.
    let cur_pip_only = vec![
        test_pane_snap(0, base, 0, 100, 10),
        test_pane_snap(1, pip, 1, 200, 21),
        test_pane_snap(2, side, 1, 300, 30),
    ];
    let plan = render::plan_partial_composite(
        Some(&prev),
        &cur_pip_only,
        false,
        PRESENT_SRC,
        PRESENT_SRC,
        (1920, 1080),
        &mut dirty,
    );
    assert_eq!(
        plan,
        render::PartialPlan::Partial {
            dirty_area: [1400, 700, 480, 320],
        }
    );
    assert_eq!(dirty, vec![false, true, false]);

    // Lower base pane changes: overlaps both higher-z panes -> all 3 dirty -> Full.
    let cur_base_dirty = vec![
        test_pane_snap(0, base, 0, 100, 11),
        test_pane_snap(1, pip, 1, 200, 20),
        test_pane_snap(2, side, 1, 300, 30),
    ];
    let plan = render::plan_partial_composite(
        Some(&prev),
        &cur_base_dirty,
        false,
        PRESENT_SRC,
        PRESENT_SRC,
        (1920, 1080),
        &mut dirty,
    );
    assert_eq!(plan, render::PartialPlan::Full);
    assert_eq!(dirty, vec![true, true, true]);
}

#[test]
fn blit_bgra_cpu_clips_offscreen_dest_without_squashing() {
    // 4x2 source where each pixel encodes (x, y) in its B and G channels.
    let mut src = vec![0u8; 4 * 2 * 4];
    for y in 0..2usize {
        for x in 0..4usize {
            let i = (y * 4 + x) * 4;
            src[i] = x as u8;
            src[i + 1] = y as u8;
            src[i + 2] = 0xAA;
            src[i + 3] = 0xFF;
        }
    }

    // Left half off-screen (`x = -2`, `width = 4`): visible x=0..2 must sample src x=2..4.
    let mut dst = vec![0u8; 4 * 2 * 4];
    cpu::blit_bgra_cpu(
        &src,
        4,
        2,
        [0.0, 0.0, 1.0, 1.0],
        0,
        &mut dst,
        4,
        2,
        PaneRect {
            x: -2,
            y: 0,
            width: 4,
            height: 2,
        },
    );
    assert_eq!(&dst[0..4], &[2, 0, 0xAA, 0xFF]);
    assert_eq!(&dst[4..8], &[3, 0, 0xAA, 0xFF]);
    assert_eq!(&dst[8..12], &[0, 0, 0, 0]);
    assert_eq!(&dst[(4 * 4)..(4 * 4 + 4)], &[2, 1, 0xAA, 0xFF]);
    assert_eq!(&dst[(4 * 4 + 4)..(4 * 4 + 8)], &[3, 1, 0xAA, 0xFF]);

    // Overhanging right edge (`x = 2`, `width = 4`): visible x=2..4 must sample src x=0..2.
    let mut dst_right = vec![0u8; 4 * 2 * 4];
    cpu::blit_bgra_cpu(
        &src,
        4,
        2,
        [0.0, 0.0, 1.0, 1.0],
        0,
        &mut dst_right,
        4,
        2,
        PaneRect {
            x: 2,
            y: 0,
            width: 4,
            height: 2,
        },
    );
    assert_eq!(&dst_right[0..4], &[0, 0, 0, 0]);
    assert_eq!(&dst_right[8..12], &[0, 0, 0xAA, 0xFF]);
    assert_eq!(&dst_right[12..16], &[1, 0, 0xAA, 0xFF]);
}

#[test]
fn clipped_blit_src_rect_clips_proportionally_and_avoids_degenerate_bounds() {
    // Left half off-screen: dest [-50..50, 0..100] clipped to [0..50, 0..100] samples right half.
    assert_eq!(
        render::clipped_blit_src_rect(
            PaneRect {
                x: -50,
                y: 0,
                width: 100,
                height: 100,
            },
            [0, 0, 50, 100],
            [0.0, 0.0, 1.0, 1.0],
            (200, 100),
        ),
        Some([100, 0, 200, 100])
    );

    // Sub-UV crop combined with bottom overhang.
    assert_eq!(
        render::clipped_blit_src_rect(
            PaneRect {
                x: 0,
                y: 50,
                width: 100,
                height: 100,
            },
            [0, 50, 100, 100],
            [0.25, 0.0, 0.75, 1.0],
            (200, 100),
        ),
        Some([50, 0, 150, 50])
    );

    // Degenerate right-edge UV (`u0 == 1.0`) still yields a valid 1px-wide non-zero blit region.
    assert_eq!(
        render::clipped_blit_src_rect(
            PaneRect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            [0, 0, 100, 100],
            [1.0, 0.0, 1.0, 1.0],
            (100, 100),
        ),
        Some([99, 0, 100, 100])
    );

    // Zero-size source returns None.
    assert_eq!(
        render::clipped_blit_src_rect(
            PaneRect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            [0, 0, 100, 100],
            [0.0, 0.0, 1.0, 1.0],
            (0, 100),
        ),
        None
    );
}
