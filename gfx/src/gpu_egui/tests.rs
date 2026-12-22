use super::*;
use eframe::egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive, Vertex};
use eframe::egui::{Color32, ColorImage, ImageData, Pos2, Rect, TextureId, TextureOptions};

fn make_quad(x0: f32, y0: f32, x1: f32, y1: f32, tex: TextureId, c: Color32) -> Mesh {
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
}

#[test]
fn build_egui_batches_clips_coalesces_and_projects_scissors_for_both_backends() {
    let tex0 = TextureId::Managed(0);
    let tex1 = TextureId::Managed(1);
    let clip_a = Rect::from_min_max(Pos2::new(5.2, 10.7), Pos2::new(50.1, 60.2));
    let clip_b = Rect::from_min_max(Pos2::new(-20.0, -10.0), Pos2::new(40.0, 30.0));
    let offscreen = Rect::from_min_max(Pos2::new(200.0, 200.0), Pos2::new(250.0, 250.0));

    let layer = EguiLayer {
        shapes: vec![
            // Two adjacent quads with same scissor and texture -> coalesced into 1 batch.
            ClippedPrimitive {
                clip_rect: clip_a,
                primitive: Primitive::Mesh(make_quad(0.0, 0.0, 10.0, 10.0, tex0, Color32::WHITE)),
            },
            ClippedPrimitive {
                clip_rect: clip_a,
                primitive: Primitive::Mesh(make_quad(10.0, 0.0, 20.0, 10.0, tex0, Color32::RED)),
            },
            // Empty mesh -> skipped without breaking coalescing.
            ClippedPrimitive {
                clip_rect: clip_a,
                primitive: Primitive::Mesh(Mesh::with_texture(tex0)),
            },
            // Offscreen clip -> dropped.
            ClippedPrimitive {
                clip_rect: offscreen,
                primitive: Primitive::Mesh(make_quad(0.0, 0.0, 5.0, 5.0, tex0, Color32::BLUE)),
            },
            // Negative-origin clip clamped to [0, 0] -> distinct scissor splits batch.
            ClippedPrimitive {
                clip_rect: clip_b,
                primitive: Primitive::Mesh(make_quad(0.0, 0.0, 8.0, 8.0, tex0, Color32::GREEN)),
            },
            // Different texture -> distinct batch.
            ClippedPrimitive {
                clip_rect: clip_b,
                primitive: Primitive::Mesh(make_quad(8.0, 0.0, 16.0, 8.0, tex1, Color32::BLACK)),
            },
        ],
        pixels_per_point: 2.0,
    };

    let mut verts = Vec::new();
    let mut idxs = Vec::new();
    let mut batches = Vec::new();
    build_egui_batches(&layer, (128, 128), &mut verts, &mut idxs, &mut batches);

    assert_eq!(verts.len(), 16);
    assert_eq!(idxs.len(), 24);
    assert_eq!(batches.len(), 3);

    // Batch 0: clip_a scaled by 2.0 -> floor(10.4)=10, floor(21.4)=21, ceil(100.2)=101, ceil(120.4)=121.
    assert_eq!(batches[0].tex_id, tex0);
    assert_eq!(batches[0].index_start, 0);
    assert_eq!(batches[0].index_count, 12);
    assert_eq!(batches[0].scissor.to_vk(), [10, 21, 91, 100]);
    assert_eq!(batches[0].scissor.to_d3d11(), [10, 21, 101, 121]);

    // Batch 1: clip_b clamped to [0, 0, 80, 60].
    assert_eq!(batches[1].tex_id, tex0);
    assert_eq!(batches[1].index_start, 12);
    assert_eq!(batches[1].index_count, 6);
    assert_eq!(batches[1].scissor.to_vk(), [0, 0, 80, 60]);
    assert_eq!(batches[1].scissor.to_d3d11(), [0, 0, 80, 60]);

    // Batch 2: tex1 with same clip_b.
    assert_eq!(batches[2].tex_id, tex1);
    assert_eq!(batches[2].index_start, 18);
    assert_eq!(batches[2].index_count, 6);
    assert_eq!(batches[2].scissor.to_vk(), [0, 0, 80, 60]);
    assert_eq!(batches[2].scissor.to_d3d11(), [0, 0, 80, 60]);

    // Base vertex offsets baked into indices for coalesced batches.
    assert_eq!(&idxs[0..6], &[0, 1, 2, 0, 2, 3]);
    assert_eq!(&idxs[6..12], &[4, 5, 6, 4, 6, 7]);
    assert_eq!(&idxs[12..18], &[8, 9, 10, 8, 10, 11]);
    assert_eq!(&idxs[18..24], &[12, 13, 14, 12, 14, 15]);

    // Zero target clears previous scratch outputs.
    build_egui_batches(&layer, (0, 128), &mut verts, &mut idxs, &mut batches);
    assert!(verts.is_empty() && idxs.is_empty() && batches.is_empty());
}

#[test]
fn build_egui_batches_clamps_minimum_ppp_and_checks_cache_hits() {
    let tex0 = TextureId::Managed(0);
    let layer = EguiLayer {
        shapes: vec![ClippedPrimitive {
            clip_rect: Rect::from_min_max(Pos2::ZERO, Pos2::new(100.0, 100.0)),
            primitive: Primitive::Mesh(make_quad(0.0, 0.0, 40.0, 20.0, tex0, Color32::WHITE)),
        }],
        pixels_per_point: 0.0,
    };
    let mut verts = Vec::new();
    let mut idxs = Vec::new();
    let mut batches = Vec::new();
    build_egui_batches(&layer, (64, 64), &mut verts, &mut idxs, &mut batches);
    assert_eq!(batches.len(), 1);
    // Clamped to 0.25 ppp -> (40 * 0.25, 20 * 0.25) = (10, 5).
    assert_eq!(verts[2].pos, [10.0, 5.0]);

    // Cache hit invariants shared by D3D11 and Vulkan.
    let key_a = (1u64, 1920u32, 1080u32);
    let key_b = (2u64, 1920u32, 1080u32);
    assert!(!egui_mesh_cache_hit(0, &key_a, &key_a, true));
    assert!(!egui_mesh_cache_hit(1, &key_a, &key_a, false));
    assert!(!egui_mesh_cache_hit(1, &key_a, &key_b, true));
    assert!(egui_mesh_cache_hit(1, &key_a, &key_a, true));
}

#[test]
fn texture_cache_delta_subrect_snapshot_and_validation() {
    let mut cache_a = EguiTextureCache::default();
    let cache_b = EguiTextureCache::default();
    assert_ne!(cache_a.id(), cache_b.id());

    let id = TextureId::Managed(7);
    let mut delta = TexturesDelta::default();
    let base_img = ColorImage::new(
        [4, 4],
        vec![Color32::from_rgba_premultiplied(10, 20, 30, 255); 16],
    );
    delta.push(
        id,
        ImageDelta::full(
            ImageData::Color(std::sync::Arc::new(base_img)),
            TextureOptions::LINEAR,
        ),
    );
    cache_a.apply_delta(delta);
    let tex = cache_a.get(&id).expect("inserted texture");
    assert_eq!(tex.byte_len(), Some(4 * 4 * 4));
    assert!(tex.uses_linear_filter());
    let rev1 = tex.rev;

    // Partial 2x2 patch at (1, 1) with NEAREST filter.
    let mut patch_delta = TexturesDelta::default();
    let patch_img = ColorImage::new(
        [2, 2],
        vec![Color32::from_rgba_premultiplied(200, 100, 50, 255); 4],
    );
    patch_delta.push(
        id,
        ImageDelta::partial(
            [1, 1],
            ImageData::Color(std::sync::Arc::new(patch_img)),
            TextureOptions::NEAREST,
        ),
    );
    cache_a.apply_delta(patch_delta);
    let tex = cache_a.get(&id).expect("patched texture");
    assert!(tex.rev > rev1);
    assert!(!tex.uses_linear_filter());
    // Pixel (0, 0) untouched, pixel (1, 1) updated.
    assert_eq!(&tex.rgba[0..4], &[10, 20, 30, 255]);
    let off = (4 + 1) * 4;
    assert_eq!(&tex.rgba[off..off + 4], &[200, 100, 50, 255]);

    // Snapshot seeds a fresh cache cleanly.
    let snap = cache_a.snapshot_delta();
    let mut cloned = EguiTextureCache::default();
    cloned.apply_delta(snap);
    assert_eq!(cloned.get(&id).expect("seeded").rgba, tex.rgba);

    // Truncated/empty cached texture fails byte_len validation.
    let bad = CachedTexture {
        width: 4,
        height: 4,
        rgba: vec![0u8; 8],
        options: TextureOptions::LINEAR,
        rev: 1,
    };
    assert_eq!(bad.byte_len(), None);
}
