use super::super::*;

#[test]
fn vulkan_egui_build_batches_clips_and_coalesces_meshes() {
    use ::egui::epaint::{ClippedPrimitive, Mesh, Primitive, Vertex};
    use ::egui::{Color32, Pos2, Rect, TextureId};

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
    let layer = super::super::super::gpu_egui::EguiLayer {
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
    use ::egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive, Vertex};
    use ::egui::{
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

    let mut cache = super::super::super::gpu_egui::EguiTextureCache::default();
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
    let layer1 = super::super::super::gpu_egui::EguiLayer {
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
        Some((&layer1, 1, &cache)),
    );
    assert!(b.submit(0, 0));
    assert_eq!(b.frame_slot(), 1);
    b.wait();

    let (buf, buf_mem, ptr) = b.buffer((w * h * 4) as usize, 0x2).expect("readback");
    b.read_back(target, w, h, buf);
    let px = |x: u32, y: u32| {
        // SAFETY: `ptr` maps a `w * h * 4` host-visible readback buffer filled by `b.read_back` and `x < w, y < h`.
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
    let layer2 = super::super::super::gpu_egui::EguiLayer {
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
    // Solid blue in B8G8R8A8_UNORM -> [255, 0, 0, 255].
    let center = px(16, 16);
    assert!(
        center[0] > 250 && center[1] < 5 && center[2] < 5,
        "updated blue texture: {center:?}"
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
        &mut dst,
        cpu::CpuBlitArgs {
            src: &src,
            sw: 4,
            sh: 2,
            uv: [0.0, 0.0, 1.0, 1.0],
            rotation: 0,
            dw: 4,
            dh: 2,
            dest: PaneRect {
                x: -2,
                y: 0,
                width: 4,
                height: 2,
            },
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
        &mut dst_right,
        cpu::CpuBlitArgs {
            src: &src,
            sw: 4,
            sh: 2,
            uv: [0.0, 0.0, 1.0, 1.0],
            rotation: 0,
            dw: 4,
            dh: 2,
            dest: PaneRect {
                x: 2,
                y: 0,
                width: 4,
                height: 2,
            },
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

#[test]
fn target_history_inline_lookup_update_cap_and_clear() {
    let rect = PaneRect {
        x: 0,
        y: 0,
        width: 1280,
        height: 720,
    };
    let mut history: Vec<(TargetHistoryKey, render::TargetHistory)> = Vec::new();
    let k1 = (1u64, 1280, 720, B8G8R8A8_UNORM);
    let snap1 = test_pane_snap(0, rect, 0, 10, 1);
    let snap2 = test_pane_snap(0, rect, 0, 10, 2);

    assert_eq!(find_target_history(&history, k1), None);
    store_target_history(
        &mut history,
        None,
        k1,
        std::slice::from_ref(&snap1),
        false,
        PRESENT_SRC,
    );
    let idx = find_target_history(&history, k1);
    assert_eq!(idx, Some(0));
    assert_eq!(
        history
            .first()
            .and_then(|(_, h)| h.panes.first())
            .map(|p| p.content_seq),
        Some(1)
    );

    // Update in place reusing the discovered index without adding a duplicate entry.
    store_target_history(
        &mut history,
        idx,
        k1,
        std::slice::from_ref(&snap2),
        true,
        TRANSFER_SRC,
    );
    assert_eq!(history.len(), 1);
    assert_eq!(history.first().map(|(_, h)| h.had_overlay), Some(true));
    assert_eq!(
        history.first().map(|(_, h)| h.final_layout),
        Some(TRANSFER_SRC)
    );
    assert_eq!(
        history
            .first()
            .and_then(|(_, h)| h.panes.first())
            .map(|p| p.content_seq),
        Some(2)
    );

    // Cap evicts the oldest entry when inserting beyond MAX_TARGET_HISTORY.
    for i in 2..=(MAX_TARGET_HISTORY as u64 + 2) {
        let key = (i, 1280, 720, B8G8R8A8_UNORM);
        store_target_history(
            &mut history,
            None,
            key,
            std::slice::from_ref(&snap1),
            false,
            PRESENT_SRC,
        );
    }
    assert_eq!(history.len(), MAX_TARGET_HISTORY);
    assert_eq!(find_target_history(&history, k1), None);
    assert!(
        find_target_history(
            &history,
            (MAX_TARGET_HISTORY as u64 + 2, 1280, 720, B8G8R8A8_UNORM)
        )
        .is_some()
    );

    history.clear();
    assert!(history.is_empty());
}
