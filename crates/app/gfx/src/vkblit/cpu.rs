//! CPU fallback blitting, rotation, overlay alpha blending, and BGRA/RGBA swizzle.

use super::{OverlayPixels, PaneRect};

pub(super) struct CpuBlitArgs<'a> {
    pub src: &'a [u8],
    pub sw: usize,
    pub sh: usize,
    pub uv: [f32; 4],
    pub rotation: u8,
    pub dw: usize,
    pub dh: usize,
    pub dest: PaneRect,
}

pub(super) fn blit_bgra_cpu(dst: &mut [u8], args: CpuBlitArgs<'_>) {
    let CpuBlitArgs {
        src,
        sw,
        sh,
        uv,
        rotation,
        dw,
        dh,
        dest,
    } = args;
    let Some([x0, y0, x1, y1]) =
        crate::geometry::clamp_rect_to_bounds(dest, (dw as u32, dh as u32))
    else {
        return;
    };
    if sw == 0 || sh == 0 || dest.width == 0 || dest.height == 0 {
        return;
    }
    let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    let u0 = uv[0].clamp(0.0, 1.0);
    let v0 = uv[1].clamp(0.0, 1.0);
    let u_span = (uv[2] - uv[0]).clamp(0.0, 1.0);
    let v_span = (uv[3] - uv[1]).clamp(0.0, 1.0);
    let rw = dest.width as f32;
    let rh = dest.height as f32;
    let dx0 = dest.x as f32;
    let dy0 = dest.y as f32;
    let rot = rotation & 3;
    for y in y0..y1 {
        let ny = ((y as f32 - dy0 + 0.5) / rh).clamp(0.0, 1.0);
        let dst_row = y * dw * 4;
        for x in x0..x1 {
            let nx = ((x as f32 - dx0 + 0.5) / rw).clamp(0.0, 1.0);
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
