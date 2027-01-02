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

#[cfg(test)]
pub(super) fn blit_bgra_cpu(dst: &mut [u8], args: CpuBlitArgs<'_>) {
    let mut lut_scratch = Vec::new();
    blit_bgra_cpu_with_scratch(dst, args, &mut lut_scratch);
}

pub(super) fn blit_bgra_cpu_with_scratch(
    dst: &mut [u8],
    args: CpuBlitArgs<'_>,
    lut_scratch: &mut Vec<usize>,
) {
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
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let rot = rotation & 3;
    let sw_f = sw as f32;
    let sh_f = sh as f32;
    let sw_bytes = sw * 4;
    let dw_bytes = dw * 4;
    let x0_bytes = x0 * 4;
    let x1_bytes = x1 * 4;
    if rot == 0
        && u0 == 0.0
        && v0 == 0.0
        && u_span == 1.0
        && v_span == 1.0
        && sw == dest.width as usize
        && sh == dest.height as usize
    {
        let sx0 = (x0 as i64 - dest.x as i64).max(0) as usize;
        let sx1 = (x1 as i64 - dest.x as i64).max(0) as usize;
        let sx0_bytes = sx0 * 4;
        let sx1_bytes = sx1 * 4;
        for y in y0..y1 {
            let sy = (y as i64 - dest.y as i64).max(0) as usize;
            let Some(src_row) = src.get(sy * sw_bytes + sx0_bytes..sy * sw_bytes + sx1_bytes)
            else {
                continue;
            };
            let dst_row_start = y * dw_bytes;
            let Some(dst_row) = dst.get_mut(dst_row_start + x0_bytes..dst_row_start + x1_bytes)
            else {
                continue;
            };
            dst_row.copy_from_slice(src_row);
        }
        return;
    }
    lut_scratch.clear();
    if rot == 0 || rot == 2 {
        let flip = rot == 2;
        lut_scratch.extend((x0..x1).map(|x| {
            let nx = ((x as f32 - dx0 + 0.5) / rw).clamp(0.0, 1.0);
            let ru = if flip { 1.0 - nx } else { nx };
            (((u0 + ru * u_span) * sw_f) as usize).min(sw - 1) * 4
        }));
        for y in y0..y1 {
            let ny = ((y as f32 - dy0 + 0.5) / rh).clamp(0.0, 1.0);
            let rv = if flip { 1.0 - ny } else { ny };
            let sy = (((v0 + rv * v_span) * sh_f) as usize).min(sh - 1);
            let Some(src_row) = src.get(sy * sw_bytes..(sy + 1) * sw_bytes) else {
                continue;
            };
            let dst_row_start = y * dw_bytes;
            let Some(dst_row) = dst.get_mut(dst_row_start + x0_bytes..dst_row_start + x1_bytes)
            else {
                continue;
            };
            for (dst_px, &sx) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(lut_scratch.iter())
            {
                if let Some(src_px) = src_row.get(sx..sx + 4) {
                    dst_px.copy_from_slice(src_px);
                }
            }
        }
        return;
    }
    let rot90 = rot == 1;
    lut_scratch.extend((x0..x1).map(|x| {
        let nx = ((x as f32 - dx0 + 0.5) / rw).clamp(0.0, 1.0);
        let rv = if rot90 { 1.0 - nx } else { nx };
        (((v0 + rv * v_span) * sh_f) as usize).min(sh - 1) * sw_bytes
    }));
    for y in y0..y1 {
        let ny = ((y as f32 - dy0 + 0.5) / rh).clamp(0.0, 1.0);
        let ru = if rot90 { ny } else { 1.0 - ny };
        let sx_bytes = (((u0 + ru * u_span) * sw_f) as usize).min(sw - 1) * 4;
        let dst_row_start = y * dw_bytes;
        let Some(dst_row) = dst.get_mut(dst_row_start + x0_bytes..dst_row_start + x1_bytes) else {
            continue;
        };
        for (dst_px, &row_off) in dst_row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(lut_scratch.iter())
        {
            let s = row_off + sx_bytes;
            if let Some(src_px) = src.get(s..s + 4) {
                dst_px.copy_from_slice(src_px);
            }
        }
    }
}

/// Bit-exact rounded division `(x + 127) / 255` for `x` in `0..=255 * 255`.
#[inline]
fn div255_round(x: u32) -> u8 {
    let t = x + 128;
    ((t + (t >> 8)) >> 8) as u8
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
    let ow_bytes = ow * 4;
    let dw_bytes = dw * 4;
    let w_bytes = w * 4;
    for y in 0..h {
        let srow_start = y * ow_bytes;
        let drow_start = y * dw_bytes;
        let Some(src_row) = ov.rgba.get(srow_start..srow_start + w_bytes) else {
            continue;
        };
        let Some(dst_row) = dst.get_mut(drow_start..drow_start + w_bytes) else {
            continue;
        };
        for (src_px, dst_px) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0)
        {
            let sa = src_px[3];
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                dst_px[0] = src_px[2];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[0];
                dst_px[3] = 255;
            } else {
                let inv = 255u32 - u32::from(sa);
                dst_px[0] = src_px[2].saturating_add(div255_round(u32::from(dst_px[0]) * inv));
                dst_px[1] = src_px[1].saturating_add(div255_round(u32::from(dst_px[1]) * inv));
                dst_px[2] = src_px[0].saturating_add(div255_round(u32::from(dst_px[2]) * inv));
                dst_px[3] = 255;
            }
        }
    }
}

pub(super) fn swizzle_bgra_to_rgba_in_place(pixels: &mut [u8]) {
    let (pairs, rem) = pixels.as_chunks_mut::<8>();
    for chunk in pairs {
        let v = u64::from_le_bytes(*chunk);
        let swizzled = (v & 0xFF00_FF00_FF00_FF00)
            | ((v & 0x00FF_0000_00FF_0000) >> 16)
            | ((v & 0x0000_00FF_0000_00FF) << 16);
        *chunk = swizzled.to_le_bytes();
    }
    for px in rem.as_chunks_mut::<4>().0 {
        let v = u32::from_le_bytes(*px);
        let swizzled = (v & 0xFF00_FF00) | ((v & 0x00FF_0000) >> 16) | ((v & 0x0000_00FF) << 16);
        *px = swizzled.to_le_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blit_bgra_cpu_ref(dst: &mut [u8], args: CpuBlitArgs<'_>) {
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

    fn make_pattern(w: usize, h: usize) -> Vec<u8> {
        let mut buf = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                buf[i] = ((x * 37 + y * 13) & 0xFF) as u8;
                buf[i + 1] = ((x * 11 + y * 53) & 0xFF) as u8;
                buf[i + 2] = ((x * 7 + y * 97) & 0xFF) as u8;
                buf[i + 3] = ((x + y + 17) & 0xFF) as u8;
            }
        }
        buf
    }

    fn assert_blit_matches_ref(
        sw: usize,
        sh: usize,
        dw: usize,
        dh: usize,
        dest: PaneRect,
        uv: [f32; 4],
        rotation: u8,
    ) {
        let src = make_pattern(sw, sh);
        let mut actual = vec![0x5Au8; dw * dh * 4];
        let mut expected = actual.clone();
        blit_bgra_cpu(
            &mut actual,
            CpuBlitArgs {
                src: &src,
                sw,
                sh,
                uv,
                rotation,
                dw,
                dh,
                dest,
            },
        );
        blit_bgra_cpu_ref(
            &mut expected,
            CpuBlitArgs {
                src: &src,
                sw,
                sh,
                uv,
                rotation,
                dw,
                dh,
                dest,
            },
        );
        assert_eq!(
            actual, expected,
            "mismatch for src={sw}x{sh} dst={dw}x{dh} dest={dest:?} uv={uv:?} rot={rotation}"
        );
    }

    #[test]
    fn blit_bgra_cpu_matches_ref_rotations_and_crops() {
        let uvs = [
            [0.0, 0.0, 1.0, 1.0],
            [0.15, 0.25, 0.85, 0.9],
            [0.3, 0.0, 0.7, 0.6],
        ];
        for rot in 0..=3 {
            for &uv in &uvs {
                // Downscale
                let down = PaneRect {
                    x: 1,
                    y: 2,
                    width: 11,
                    height: 7,
                };
                assert_blit_matches_ref(23, 19, 16, 12, down, uv, rot);
                // Upscale
                let up = PaneRect {
                    x: 0,
                    y: 0,
                    width: 17,
                    height: 13,
                };
                assert_blit_matches_ref(5, 3, 17, 13, up, uv, rot);
                // Clipped edges (negative origin and overhanging right/bottom)
                let clipped = PaneRect {
                    x: -3,
                    y: -2,
                    width: 15,
                    height: 11,
                };
                assert_blit_matches_ref(9, 7, 10, 8, clipped, uv, rot);
            }
        }
    }

    #[test]
    fn blit_bgra_cpu_odd_dimensions_and_empty_bounds() {
        let odd_cases = [
            (
                1,
                1,
                1,
                1,
                PaneRect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                },
            ),
            (
                3,
                5,
                5,
                3,
                PaneRect {
                    x: 0,
                    y: 0,
                    width: 5,
                    height: 3,
                },
            ),
            (
                17,
                13,
                9,
                7,
                PaneRect {
                    x: 1,
                    y: 1,
                    width: 7,
                    height: 5,
                },
            ),
        ];
        for (sw, sh, dw, dh, dest) in odd_cases {
            for rot in 0..=3 {
                assert_blit_matches_ref(sw, sh, dw, dh, dest, [0.0, 0.0, 1.0, 1.0], rot);
            }
        }

        // Empty / zero-size / offscreen bounds must leave destination untouched.
        let empty_cases = [
            (
                0,
                4,
                4,
                4,
                PaneRect {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            ),
            (
                4,
                0,
                4,
                4,
                PaneRect {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            ),
            (
                4,
                4,
                0,
                4,
                PaneRect {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            ),
            (
                4,
                4,
                4,
                0,
                PaneRect {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            ),
            (
                4,
                4,
                4,
                4,
                PaneRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 4,
                },
            ),
            (
                4,
                4,
                4,
                4,
                PaneRect {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 0,
                },
            ),
            (
                4,
                4,
                4,
                4,
                PaneRect {
                    x: 10,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            ),
        ];
        for (sw, sh, dw, dh, dest) in empty_cases {
            assert_blit_matches_ref(sw, sh, dw, dh, dest, [0.0, 0.0, 1.0, 1.0], 0);
        }
    }

    #[test]
    fn swizzle_bgra_to_rgba_edge_lengths_and_round_trip() {
        // Empty buffer
        let mut empty: Vec<u8> = Vec::new();
        swizzle_bgra_to_rgba_in_place(&mut empty);
        assert!(empty.is_empty());

        // 1 pixel (4B), 2 pixels (8B), 3 pixels (12B), and trailing non-4B bytes
        for len in [1usize, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 15] {
            let orig: Vec<u8> = (0..len).map(|i| (i * 19 + 7) as u8).collect();
            let mut expected = orig.clone();
            for px in expected.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            let mut actual = orig.clone();
            swizzle_bgra_to_rgba_in_place(&mut actual);
            assert_eq!(actual, expected, "swizzle mismatch for len={len}");
            // Involutive round-trip
            swizzle_bgra_to_rgba_in_place(&mut actual);
            assert_eq!(actual, orig, "round-trip mismatch for len={len}");
        }

        // 105 patterned pixels (420B = 52 u64 pairs + 1 u32 tail)
        let orig = make_pattern(15, 7);
        let mut expected = orig.clone();
        for px in expected.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let mut actual = orig.clone();
        swizzle_bgra_to_rgba_in_place(&mut actual);
        assert_eq!(actual, expected);
        swizzle_bgra_to_rgba_in_place(&mut actual);
        assert_eq!(actual, orig);
    }

    fn blend_overlay_ref(ov: &OverlayPixels, dst: &mut [u8], dw: usize, dh: usize) {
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

    #[test]
    fn div255_round_exact_for_all_u8_products() {
        for x in 0u32..=(255 * 255) {
            let expected = ((x + 127) / 255) as u8;
            assert_eq!(div255_round(x), expected, "div255_round mismatch for x={x}");
        }
    }

    #[test]
    fn blend_overlay_matches_ref_across_alphas_and_clip_bounds() {
        // Cover all alpha values 0..=255 in a 16x16 overlay blended onto a 16x16 dst.
        let (ow, oh) = (16usize, 16usize);
        let mut rgba = vec![0u8; ow * oh * 4];
        for i in 0..256usize {
            let p = i * 4;
            rgba[p] = ((i * 29 + 13) & 0xFF) as u8;
            rgba[p + 1] = ((i * 53 + 7) & 0xFF) as u8;
            rgba[p + 2] = ((i * 97 + 41) & 0xFF) as u8;
            rgba[p + 3] = i as u8;
        }
        let ov = OverlayPixels {
            width: ow as u32,
            height: oh as u32,
            rgba,
        };
        for (dw, dh) in [(16, 16), (12, 10), (20, 18), (0, 8), (8, 0)] {
            let mut actual = make_pattern(dw, dh);
            let mut expected = actual.clone();
            blend_overlay_rgba_over_bgra(&ov, &mut actual, dw, dh);
            blend_overlay_ref(&ov, &mut expected, dw, dh);
            assert_eq!(actual, expected, "blend mismatch for dst={dw}x{dh}");
        }
    }
}
