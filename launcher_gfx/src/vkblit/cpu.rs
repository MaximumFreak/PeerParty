//! CPU fallback blitting, rotation, overlay alpha blending, and BGRA/RGBA swizzle.

use super::{OverlayPixels, PaneRect};

pub(super) fn blit_bgra_cpu(
    src: &[u8],
    sw: usize,
    sh: usize,
    uv: [f32; 4],
    rotation: u8,
    dst: &mut [u8],
    dw: usize,
    dh: usize,
    dest: PaneRect,
) {
    let x0 = dest.x.clamp(0, dw as i32) as usize;
    let y0 = dest.y.clamp(0, dh as i32) as usize;
    let x1 = dest
        .x
        .saturating_add(dest.width as i32)
        .clamp(x0 as i32, dw as i32) as usize;
    let y1 = dest
        .y
        .saturating_add(dest.height as i32)
        .clamp(y0 as i32, dh as i32) as usize;
    if x1 <= x0 || y1 <= y0 || sw == 0 || sh == 0 {
        return;
    }
    let u0 = uv[0].clamp(0.0, 1.0);
    let v0 = uv[1].clamp(0.0, 1.0);
    let u_span = (uv[2] - uv[0]).clamp(0.0, 1.0);
    let v_span = (uv[3] - uv[1]).clamp(0.0, 1.0);
    let rw = (x1 - x0) as f32;
    let rh = (y1 - y0) as f32;
    let rot = rotation & 3;
    for y in y0..y1 {
        let ny = ((y - y0) as f32 + 0.5) / rh;
        let dst_row = y * dw * 4;
        for x in x0..x1 {
            let nx = ((x - x0) as f32 + 0.5) / rw;
            let (ru, rv) = peerparty_protocol::session::PaneSlot::rotate_uv(nx, ny, rot);
            let sx = (((u0 + ru * u_span) * sw as f32) as usize).min(sw - 1);
            let sy = (((v0 + rv * v_span) * sh as f32) as usize).min(sh - 1);
            let s = (sy * sw + sx) * 4;
            let d = dst_row + x * 4;
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
}

pub(super) fn blend_overlay_rgba_over_bgra(
    ov: &OverlayPixels,
    dst: &mut [u8],
    dw: usize,
    dh: usize,
) {
    let ow = ov.width as usize;
    let oh = ov.height as usize;
    let w = dw.min(ow);
    let h = dh.min(oh);
    for y in 0..h {
        let srow = y * ow * 4;
        let drow = y * dw * 4;
        for x in 0..w {
            let s = srow + x * 4;
            let sa = ov.rgba[s + 3];
            if sa == 0 {
                continue;
            }
            let d = drow + x * 4;
            if sa == 255 {
                dst[d] = ov.rgba[s + 2];
                dst[d + 1] = ov.rgba[s + 1];
                dst[d + 2] = ov.rgba[s];
                dst[d + 3] = 255;
            } else {
                let inv = 255u16 - u16::from(sa);
                dst[d] = u16::from(ov.rgba[s + 2])
                    .saturating_add((u16::from(dst[d]) * inv + 127) / 255)
                    .min(255) as u8;
                dst[d + 1] = u16::from(ov.rgba[s + 1])
                    .saturating_add((u16::from(dst[d + 1]) * inv + 127) / 255)
                    .min(255) as u8;
                dst[d + 2] = u16::from(ov.rgba[s])
                    .saturating_add((u16::from(dst[d + 2]) * inv + 127) / 255)
                    .min(255) as u8;
                dst[d + 3] = 255;
            }
        }
    }
}

pub(super) fn swizzle_bgra_to_rgba_in_place(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
}
