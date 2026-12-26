//! Headless software-Vulkan (Mesa Lavapipe) runtime smoke tests for
//! `peerparty_gfx::vkblit`.

#![cfg(target_os = "linux")]
#![expect(
    clippy::expect_used,
    reason = "integration test panics on setup failure"
)]

//! Runs automatically in `linux-ci` with `mesa-vulkan-drivers` installed (no physical GPU
//! or display server required), exercising real Vulkan instance/device creation, SPIR-V
//! shader module & graphics pipeline creation, multi-pane HDR10/SDR compositing with
//! rotation and partial dirty-pane `LOAD_OP_LOAD` updates, legacy `vkCmdBlitImage` CPU
//! overlay fallback, native `VulkanEgui` rendering, and staging-buffer pixel readback.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive, Vertex};
use egui::{Color32, ColorImage, ImageData, Pos2, Rect, TextureId, TextureOptions, TexturesDelta};
use peerparty_gfx::gpu_egui::{EguiLayer, EguiTextureCache};
use peerparty_gfx::ring::PixelFrames;
use peerparty_gfx::vkblit::{
    B8G8R8A8_UNORM, BlitPane, BlitTarget, Blitter, OverlayBlit, OverlayPixels, TRANSFER_SRC,
    UNDEFINED,
};
use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
use peerparty_protocol::ipc::SurfaceMsg;
use peerparty_protocol::session::PaneRect;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "peerparty-lavapipe-{tag}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Opens a headless Vulkan `Blitter`. Fails loudly in CI (where `mesa-vulkan-drivers` /
/// Lavapipe is provisioned) so headless Vulkan regressions cannot silently skip.
fn open_headless_blitter() -> Option<Blitter> {
    match Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) {
        Some((blitter, _)) => Some(blitter),
        None if std::env::var_os("CI").is_some() => {
            panic!("headless Vulkan Blitter::new failed in CI (is mesa-vulkan-drivers installed?)")
        }
        None => {
            eprintln!("no Vulkan ICD available locally: skipping headless Lavapipe smoke test");
            None
        }
    }
}

struct SolidFrameSpec<'a> {
    name: &'a str,
    w: u32,
    h: u32,
    slot: usize,
    color: [u8; 4],
    format: u32,
    color_space: u32,
}

fn make_solid_frames(dir: &Path, spec: SolidFrameSpec<'_>) -> Arc<PixelFrames> {
    let SolidFrameSpec {
        name,
        w,
        h,
        slot,
        color,
        format,
        color_space,
    } = spec;
    let stride = w * 4;
    let total = pixels_size(stride, h).expect("pixels_size");
    let mut bytes = vec![0u8; total];
    let offset = slot_bytes(stride, h).expect("slot_bytes") * slot;
    let dst = &mut bytes[offset..offset + (stride * h) as usize];
    for px in dst.as_chunks_mut::<4>().0 {
        *px = color;
    }
    let path = dir.join(name);
    std::fs::write(&path, &bytes).expect("write pixel ring");
    let msg = SurfaceMsg {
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
    Arc::new(PixelFrames::open(&msg).expect("open PixelFrames"))
}

fn read_pixel(ptr: *const u8, w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    // SAFETY: Caller passes a mapped staging buffer pointer covering at least `(y * w + x + 1) * 4` bytes.
    let slice = unsafe { std::slice::from_raw_parts(ptr.add(off), 4) };
    [slice[0], slice[1], slice[2], slice[3]]
}

#[test]
fn lavapipe_initializes_gpu_compositor_and_egui() {
    let Some(b) = open_headless_blitter() else {
        return;
    };
    assert!(
        b.has_gpu_compositor(),
        "Lavapipe must initialize full-GPU Vulkan shader compositor"
    );
    assert!(
        b.has_gpu_egui(),
        "Lavapipe must initialize native VulkanEgui pipeline"
    );
    // Querying host DMA-BUF capabilities must never panic on software ICDs, and the
    // pre-spawn headless probe must match the capabilities reported by Blitter::new.
    let caps = b.host_dmabuf_caps();
    let probed = peerparty_gfx::vkblit::probe_host_dmabuf_caps();
    assert_eq!(probed, caps);
}

#[test]
fn lavapipe_split_screen_composite_hdr_and_partial_dirty_update() {
    let Some(mut b) = open_headless_blitter() else {
        return;
    };
    assert!(b.has_gpu_compositor());
    let dir = TempDir::new("split-partial");
    let (w, h) = (64u32, 32u32);
    let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("target image");
    let (buf, buf_mem, ptr) = b
        .buffer((w * h * 4) as usize, 0x2)
        .expect("readback buffer");

    // Pane 0: BGRA8 ring with red in slot 0 (alpha 0 forced opaque by shader) and green in slot 1.
    let stride = 8u32 * 4;
    let total = pixels_size(stride, 8).expect("pixels_size");
    let slot_sz = slot_bytes(stride, 8).expect("slot_bytes");
    let mut ring_bytes = vec![0u8; total];
    for px in ring_bytes[..slot_sz].as_chunks_mut::<4>().0 {
        *px = [0, 0, 255, 0];
    }
    for px in ring_bytes[slot_sz..slot_sz * 2].as_chunks_mut::<4>().0 {
        *px = [0, 255, 0, 255];
    }
    let pane0_path = dir.path().join("pane0-ring");
    std::fs::write(&pane0_path, &ring_bytes).expect("write pane0 ring");
    let pane0 = Arc::new(
        PixelFrames::open(&SurfaceMsg {
            pid: 1,
            generation: 1,
            textures: Vec::new(),
            content: 0,
            release: 0,
            width: 8,
            height: 8,
            format: 87,
            api: "vulkan".into(),
            color_space: 0,
            pixels: Some(pane0_path.to_string_lossy().into_owned()),
            stride,
        })
        .expect("open pane0 PixelFrames"),
    );
    // Pane 1: HDR10 PQ 100-nit grey in R10G10B10A2 (format=24, color_space=12).
    let grey = (520u32 | (520 << 10) | (520 << 20) | (3 << 30)).to_le_bytes();
    let hdr = make_solid_frames(
        dir.path(),
        SolidFrameSpec {
            name: "hdr",
            w: 4,
            h: 4,
            slot: 2,
            color: grey,
            format: 24,
            color_space: 12,
        },
    );

    // Frame 1 (cold UNDEFINED target): composite both panes.
    let panes_f1 = [
        BlitPane {
            dest: PaneRect {
                x: 0,
                y: 0,
                width: 28,
                height: 32,
            },
            uv: [0.0, 0.0, 1.0, 1.0],
            z: 0,
            rotation: 0,
            sharpen: true,
            frames: Some(pane0.clone()),
            take: Some((0, 1)),
            dmabuf: None,
        },
        BlitPane {
            dest: PaneRect {
                x: 36,
                y: 4,
                width: 24,
                height: 24,
            },
            uv: [0.0, 0.0, 1.0, 1.0],
            z: 1,
            rotation: 1,
            sharpen: false,
            frames: Some(hdr.clone()),
            take: Some((2, 1)),
            dmabuf: None,
        },
    ];
    assert!(b.wait_slot());
    assert_eq!(
        b.record(target, (w, h), UNDEFINED, TRANSFER_SRC, &panes_f1),
        vec![0, 1]
    );
    assert!(b.submit(0, 0));
    b.wait();
    b.read_back(target, w, h, buf);

    assert_eq!(read_pixel(ptr, w, 14, 16), [0, 0, 255, 255], "pane 0 red");
    assert_eq!(read_pixel(ptr, w, 32, 16), [0, 0, 0, 255], "black gap");
    let hdr_px = read_pixel(ptr, w, 48, 16);
    assert!(
        (183..=189).contains(&hdr_px[1]) && hdr_px[0] == hdr_px[1] && hdr_px[2] == hdr_px[1],
        "HDR10 100-nit grey tone-mapped on Lavapipe: {hdr_px:?}"
    );

    // Frame 2 (warm TRANSFER_SRC target): update only pane 0 (slot 0 -> slot 1 on the same
    // PixelFrames ring), leaving pane 1 unchanged to exercise partial LOAD_OP_LOAD compositing.
    let panes_f2 = [
        BlitPane {
            dest: panes_f1[0].dest,
            uv: panes_f1[0].uv,
            z: 0,
            rotation: 0,
            sharpen: true,
            frames: Some(pane0.clone()),
            take: Some((1, 2)),
            dmabuf: None,
        },
        BlitPane {
            dest: panes_f1[1].dest,
            uv: panes_f1[1].uv,
            z: 1,
            rotation: 1,
            sharpen: false,
            frames: Some(hdr.clone()),
            take: Some((2, 1)),
            dmabuf: None,
        },
    ];
    assert!(b.wait_slot());
    assert_eq!(
        b.record(target, (w, h), TRANSFER_SRC, TRANSFER_SRC, &panes_f2),
        vec![0, 1]
    );
    assert!(b.submit(0, 0));
    b.wait();
    b.read_back(target, w, h, buf);

    assert_eq!(
        read_pixel(ptr, w, 14, 16),
        [0, 255, 0, 255],
        "pane 0 updated to green"
    );
    assert_eq!(
        read_pixel(ptr, w, 32, 16),
        [0, 0, 0, 255],
        "black gap preserved"
    );
    let hdr_px2 = read_pixel(ptr, w, 48, 16);
    assert!(
        (183..=189).contains(&hdr_px2[1]) && hdr_px2[0] == hdr_px2[1],
        "pane 1 preserved across partial update: {hdr_px2:?}"
    );

    // Frame 3: all panes unchanged exercises skip-render-pass path without clobbering pixels.
    assert!(b.wait_slot());
    assert_eq!(
        b.record(target, (w, h), TRANSFER_SRC, TRANSFER_SRC, &panes_f2),
        vec![0, 1]
    );
    assert!(b.submit(0, 0));
    b.wait();
    b.read_back(target, w, h, buf);
    assert_eq!(read_pixel(ptr, w, 14, 16), [0, 255, 0, 255]);

    b.clear_targets();
    b.destroy_buffer_and_mem(buf, buf_mem);
    b.destroy_image_and_mem(target, target_mem);
    b.forget(0);
    b.forget(1);
}

#[test]
fn lavapipe_cpu_fallback_blits_and_blends_overlay() {
    let Some(mut b) = open_headless_blitter() else {
        return;
    };
    let dir = TempDir::new("cpu-fallback");
    let (w, h) = (32u32, 32u32);
    let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("target image");
    let (buf, buf_mem, ptr) = b
        .buffer((w * h * 4) as usize, 0x2)
        .expect("readback buffer");

    // Solid blue in BGRA8.
    let blue = make_solid_frames(
        dir.path(),
        SolidFrameSpec {
            name: "blue",
            w: 8,
            h: 8,
            slot: 0,
            color: [255, 0, 0, 255],
            format: 87,
            color_space: 0,
        },
    );
    let mut ov_rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..16usize {
        for x in 0..w as usize {
            let off = (y * w as usize + x) * 4;
            // 50% premultiplied red overlay on top half.
            ov_rgba[off..off + 4].copy_from_slice(&[128, 0, 0, 128]);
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
        rotation: 0,
        sharpen: false,
        frames: Some(blue),
        take: Some((0, 1)),
        dmabuf: None,
    }];

    assert!(b.wait_slot());
    assert_eq!(
        b.record_with_overlay_fmt(
            BlitTarget {
                target,
                size: (w, h),
                format: B8G8R8A8_UNORM,
                can_render_target: false,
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
    assert!(b.submit(0, 0));
    b.wait();
    b.read_back(target, w, h, buf);

    // Bottom half: unblended blue in BGRA8 -> [255, 0, 0, 255].
    assert_eq!(
        read_pixel(ptr, w, 16, 24),
        [255, 0, 0, 255],
        "bottom half solid blue"
    );
    // Top half: 50% premultiplied red over blue -> B~127, G=0, R~128.
    let top = read_pixel(ptr, w, 16, 8);
    assert!(
        (120..=136).contains(&top[0]) && top[1] < 5 && (120..=136).contains(&top[2]),
        "top half blended red over blue: {top:?}"
    );

    b.clear_targets();
    b.destroy_buffer_and_mem(buf, buf_mem);
    b.destroy_image_and_mem(target, target_mem);
    b.forget(0);
}

#[test]
fn lavapipe_vulkan_egui_renders_scissored_mesh_and_texture_update() {
    let Some(mut b) = open_headless_blitter() else {
        return;
    };
    assert!(b.has_gpu_egui());
    let (w, h) = (32u32, 32u32);
    let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("target image");
    let (buf, buf_mem, ptr) = b
        .buffer((w * h * 4) as usize, 0x2)
        .expect("readback buffer");

    let tex_id = TextureId::Managed(0);
    let mut cache = EguiTextureCache::default();
    let mut delta = TexturesDelta::default();
    delta.push(
        tex_id,
        ImageDelta::full(
            ImageData::Color(Arc::new(ColorImage::from_rgba_premultiplied(
                [2, 2],
                &[255u8; 16],
            ))),
            TextureOptions::NEAREST,
        ),
    );
    cache.apply_delta(delta);

    let quad = |x0: f32, y0: f32, x1: f32, y1: f32, color: Color32| {
        let mut m = Mesh::with_texture(tex_id);
        m.vertices = vec![
            Vertex {
                pos: Pos2::new(x0, y0),
                uv: Pos2::new(0.0, 0.0),
                color,
            },
            Vertex {
                pos: Pos2::new(x1, y0),
                uv: Pos2::new(1.0, 0.0),
                color,
            },
            Vertex {
                pos: Pos2::new(x1, y1),
                uv: Pos2::new(1.0, 1.0),
                color,
            },
            Vertex {
                pos: Pos2::new(x0, y1),
                uv: Pos2::new(0.0, 1.0),
                color,
            },
        ];
        m.indices = vec![0, 1, 2, 0, 2, 3];
        m
    };

    let layer = EguiLayer {
        shapes: vec![ClippedPrimitive {
            clip_rect: Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(16.0, 32.0)),
            primitive: Primitive::Mesh(quad(
                0.0,
                0.0,
                32.0,
                32.0,
                Color32::from_rgba_premultiplied(0, 255, 0, 255),
            )),
        }],
        pixels_per_point: 1.0,
    };

    assert!(b.wait_slot());
    b.record_with_egui_fmt(
        BlitTarget {
            target,
            size: (w, h),
            format: B8G8R8A8_UNORM,
            can_render_target: true,
            layout: UNDEFINED,
            final_layout: TRANSFER_SRC,
        },
        &[],
        OverlayBlit {
            pixels: None,
            rev: 0,
        },
        Some((&layer, 1, &cache)),
    );
    assert!(b.submit(0, 0));
    assert_eq!(b.frame_slot(), 1);
    b.wait();
    b.read_back(target, w, h, buf);

    let left = read_pixel(ptr, w, 8, 16);
    assert!(
        left[0] < 5 && left[1] > 250 && left[2] < 5,
        "inside scissor green: {left:?}"
    );
    let right = read_pixel(ptr, w, 24, 16);
    assert!(
        right[0] < 5 && right[1] < 5 && right[2] < 5,
        "outside scissor black: {right:?}"
    );

    // Update texture to blue on slot 1 and verify live texture replacement.
    let mut delta2 = TexturesDelta::default();
    delta2.push(
        tex_id,
        ImageDelta::full(
            ImageData::Color(Arc::new(ColorImage::from_rgba_premultiplied(
                [2, 2],
                &[
                    0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255,
                ],
            ))),
            TextureOptions::LINEAR,
        ),
    );
    cache.apply_delta(delta2);
    let layer2 = EguiLayer {
        shapes: vec![ClippedPrimitive {
            clip_rect: Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(32.0, 32.0)),
            primitive: Primitive::Mesh(quad(0.0, 0.0, 32.0, 32.0, Color32::WHITE)),
        }],
        pixels_per_point: 1.0,
    };

    assert!(b.wait_slot());
    // `read_back` submits its own command buffer, advancing the 2-slot ring back to 0.
    assert_eq!(b.frame_slot(), 0);
    b.record_with_egui_fmt(
        BlitTarget {
            target,
            size: (w, h),
            format: B8G8R8A8_UNORM,
            can_render_target: true,
            layout: TRANSFER_SRC,
            final_layout: TRANSFER_SRC,
        },
        &[],
        OverlayBlit {
            pixels: None,
            rev: 0,
        },
        Some((&layer2, 2, &cache)),
    );
    assert!(b.submit(0, 0));
    b.wait();
    b.read_back(target, w, h, buf);

    let center = read_pixel(ptr, w, 16, 16);
    assert!(
        center[0] > 250 && center[1] < 5 && center[2] < 5,
        "updated blue texture: {center:?}"
    );

    b.clear_targets();
    b.destroy_buffer_and_mem(buf, buf_mem);
    b.destroy_image_and_mem(target, target_mem);
}

#[test]
fn lavapipe_resize_target_and_multi_frame_ring_sequence() {
    let Some(mut b) = open_headless_blitter() else {
        return;
    };
    assert!(b.has_gpu_compositor());
    let dir = TempDir::new("resize-multiframe");

    // Populate all 3 PixelFrames ring slots with distinct BGRA8 colors (R, G, B).
    let (sw1, sh1) = (8u32, 8u32);
    let stride1 = sw1 * 4;
    let total1 = pixels_size(stride1, sh1).expect("pixels_size");
    let slot_sz1 = slot_bytes(stride1, sh1).expect("slot_bytes");
    let slot_colors: [[u8; 4]; 3] = [[0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255]];
    let mut ring_bytes = vec![0u8; total1];
    for (slot_i, color) in slot_colors.iter().enumerate() {
        let start = slot_sz1 * slot_i;
        for px in ring_bytes[start..start + slot_sz1].as_chunks_mut::<4>().0 {
            *px = *color;
        }
    }
    let path1 = dir.path().join("pane-ring-v1");
    std::fs::write(&path1, &ring_bytes).expect("write v1 ring");
    let frames_v1 = Arc::new(
        PixelFrames::open(&SurfaceMsg {
            pid: 1,
            generation: 1,
            textures: Vec::new(),
            content: 0,
            release: 0,
            width: sw1,
            height: sh1,
            format: 87,
            api: "vulkan".into(),
            color_space: 0,
            pixels: Some(path1.to_string_lossy().into_owned()),
            stride: stride1,
        })
        .expect("open v1 PixelFrames"),
    );

    // Phase 1: 32x32 target, cycle 4 frames across all 3 ring slots (wrapping command slots).
    let (w1, h1) = (32u32, 32u32);
    let (target1, target1_mem) = b.image(w1, h1, 0x1 | 0x2).expect("target1 image");
    let (buf1, buf1_mem, ptr1) = b
        .buffer((w1 * h1 * 4) as usize, 0x2)
        .expect("readback1 buffer");

    for frame_seq in 1u32..=4 {
        let slot = ((frame_seq - 1) % 3) as usize;
        let panes = [BlitPane {
            dest: PaneRect {
                x: 0,
                y: 0,
                width: w1,
                height: h1,
            },
            uv: [0.0, 0.0, 1.0, 1.0],
            z: 0,
            rotation: 0,
            sharpen: false,
            frames: Some(frames_v1.clone()),
            take: Some((slot, frame_seq)),
            dmabuf: None,
        }];
        let init_layout = if frame_seq == 1 {
            UNDEFINED
        } else {
            TRANSFER_SRC
        };
        assert!(b.wait_slot());
        assert_eq!(
            b.record(target1, (w1, h1), init_layout, TRANSFER_SRC, &panes),
            vec![0]
        );
        assert!(b.submit(0, 0));
        b.wait();
        b.read_back(target1, w1, h1, buf1);
        assert_eq!(
            read_pixel(ptr1, w1, 16, 16),
            slot_colors[slot],
            "frame {frame_seq} slot {slot} color"
        );
    }

    // Phase 2: Resize both the render target (32x32 -> 64x48) and the pane's source ring
    // (8x8 -> 16x12, generation 2, cyan) after clearing cached targets and forgetting pane 0.
    b.clear_targets();
    b.destroy_buffer_and_mem(buf1, buf1_mem);
    b.destroy_image_and_mem(target1, target1_mem);
    b.forget(0);

    let (w2, h2) = (64u32, 48u32);
    let (target2, target2_mem) = b.image(w2, h2, 0x1 | 0x2).expect("target2 image");
    let (buf2, buf2_mem, ptr2) = b
        .buffer((w2 * h2 * 4) as usize, 0x2)
        .expect("readback2 buffer");
    let cyan = [255, 255, 0, 255];
    let frames_v2 = make_solid_frames(
        dir.path(),
        SolidFrameSpec {
            name: "pane-ring-v2",
            w: 16,
            h: 12,
            slot: 0,
            color: cyan,
            format: 87,
            color_space: 0,
        },
    );
    let panes_v2 = [BlitPane {
        dest: PaneRect {
            x: 8,
            y: 8,
            width: 48,
            height: 32,
        },
        uv: [0.0, 0.0, 1.0, 1.0],
        z: 0,
        rotation: 0,
        sharpen: true,
        frames: Some(frames_v2),
        take: Some((0, 1)),
        dmabuf: None,
    }];

    assert!(b.wait_slot());
    assert_eq!(
        b.record(target2, (w2, h2), UNDEFINED, TRANSFER_SRC, &panes_v2),
        vec![0]
    );
    assert!(b.submit(0, 0));
    b.wait();
    b.read_back(target2, w2, h2, buf2);

    assert_eq!(
        read_pixel(ptr2, w2, 32, 24),
        cyan,
        "resized pane center cyan"
    );
    assert_eq!(
        read_pixel(ptr2, w2, 2, 2),
        [0, 0, 0, 255],
        "resized target border black"
    );

    b.clear_targets();
    b.destroy_buffer_and_mem(buf2, buf2_mem);
    b.destroy_image_and_mem(target2, target2_mem);
    b.forget(0);
}
