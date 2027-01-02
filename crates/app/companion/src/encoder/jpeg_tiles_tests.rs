use super::*;

#[test]
fn encodes_valid_jpeg_tiles_and_skips_unchanged_tiles() {
    let (w, h) = (192, 128);
    let mut frame = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let o = (y * w + x) * 4;
            frame[o] = (x * 2) as u8;
            frame[o + 1] = (y * 2) as u8;
            frame[o + 2] = 180;
            frame[o + 3] = 255;
        }
    }
    let mut enc = DirtyTileEncoder::new(78);
    let (p1, full1, count1) = enc
        .encode_frame(&frame, w * 4, w, h, false, false)
        .expect("first frame");
    assert!(full1);
    // Full-frame refresh coalesces into a single full-frame JPEG tile (1 header instead of 6).
    assert_eq!(count1, 1);
    let tw1 = u16::from_le_bytes(p1[6..8].try_into().expect("tw")) as usize;
    let th1 = u16::from_le_bytes(p1[8..10].try_into().expect("th")) as usize;
    assert_eq!((tw1, th1), (w, h));
    // Verify coalesced tile is a valid JPEG (SOI..EOI)
    let tile_len = u32::from_le_bytes(p1[10..14].try_into().expect("len")) as usize;
    let jpeg = &p1[14..14 + tile_len];
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);

    // Unchanged second frame (not on rolling refresh frame 4) produces 0 dirty tiles!
    let (p2, full2, count2) = enc
        .encode_frame(&frame, w * 4, w, h, false, false)
        .expect("second frame");
    assert!(!full2);
    assert_eq!(count2, 0);
    assert!(p2.is_empty());

    // Mutate a single pixel in tile (0, 0) -> only 1 small 64x64 dirty tile encoded!
    frame[0] = 255;
    let (p3, full3, count3) = enc
        .encode_frame(&frame, w * 4, w, h, false, false)
        .expect("third frame");
    assert!(!full3);
    assert_eq!(count3, 1);
    let tw3 = u16::from_le_bytes(p3[6..8].try_into().expect("tw")) as usize;
    let th3 = u16::from_le_bytes(p3[8..10].try_into().expect("th")) as usize;
    assert_eq!((tw3, th3), (TILE_SIZE, TILE_SIZE));
    assert!(p3.len() < p1.len());

    // High-contrast checkerboard at Q=95 stays valid (AC magnitudes clamped to Annex K <=1023).
    let mut q95 = DirtyTileEncoder::new(95);
    for y in 0..h {
        for x in 0..w {
            let v = if ((x + y) & 1) == 0 { 0u8 } else { 255u8 };
            let o = (y * w + x) * 4;
            frame[o..o + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let (p95, full95, _) = q95
        .encode_frame(&frame, w * 4, w, h, false, true)
        .expect("q95");
    assert!(full95);
    let len95 = u32::from_le_bytes(p95[10..14].try_into().expect("len")) as usize;
    let jpg95 = &p95[14..14 + len95];
    assert_eq!(&jpg95[..2], &[0xFF, 0xD8]);
    assert_eq!(&jpg95[jpg95.len() - 2..], &[0xFF, 0xD9]);
}

#[test]
fn hash_tile_detects_single_byte_mutations_across_odd_and_even_widths() {
    let widths = [1usize, 2, 3, 5, 63, 64];
    let height = 4usize;

    for &tw in &widths {
        let stride = (tw + 3) * 4;
        let mut pixels = vec![0x3cu8; stride * height];
        for y in 0..height {
            for x in 0..tw {
                let o = y * stride + x * 4;
                pixels[o] = (x.wrapping_mul(17) ^ y.wrapping_mul(31)) as u8;
                pixels[o + 1] = (x.wrapping_mul(7) + y.wrapping_mul(13)) as u8;
                pixels[o + 2] = (x.wrapping_add(y.wrapping_mul(53))) as u8;
                pixels[o + 3] = 0xff;
            }
        }

        let base = hash_tile(&pixels, stride, 0, 0, tw, height);
        assert_ne!(base, 0, "hash_tile must never return 0 for width {tw}");

        // Determinism across repeated calls.
        for _ in 0..3 {
            assert_eq!(
                hash_tile(&pixels, stride, 0, 0, tw, height),
                base,
                "hash_tile must be deterministic for width {tw}"
            );
        }

        // Mutate every byte of the first, middle, and last pixel (including trailing 4-byte
        // column on odd widths) across R, G, B, and A channels.
        let sample_coords = [
            (0usize, 0usize),
            (tw / 2, height / 2),
            (tw - 1, height - 1),
            (tw - 1, 0),
        ];
        for &(x, y) in &sample_coords {
            for ch in 0..4usize {
                let off = y * stride + x * 4 + ch;
                let orig = pixels[off];
                pixels[off] = orig ^ 0x01;
                let mutated = hash_tile(&pixels, stride, 0, 0, tw, height);
                pixels[off] = orig;
                assert_ne!(
                    mutated, base,
                    "hash missed mutation at width={tw} ({x},{y}) ch={ch}"
                );
            }
        }

        // Bytes outside the tile (padding past tw) must not change the tile hash.
        let pad_off = tw * 4;
        pixels[pad_off] ^= 0xff;
        assert_eq!(
            hash_tile(&pixels, stride, 0, 0, tw, height),
            base,
            "padding byte outside width {tw} must not affect tile hash"
        );
    }
}

#[test]
fn hash_tile_detects_trailing_column_mutation_with_offset() {
    let (full_w, full_h) = (67usize, 65usize); // edge tile is 3x1
    let stride = full_w * 4;
    let mut frame = vec![0x55u8; stride * full_h];
    let (x0, y0, tw, th) = (TILE_SIZE, TILE_SIZE, full_w - TILE_SIZE, full_h - TILE_SIZE);
    assert_eq!((tw, th), (3, 1));

    let base = hash_tile(&frame, stride, x0, y0, tw, th);
    assert_ne!(base, 0);
    assert_eq!(hash_tile(&frame, stride, x0, y0, tw, th), base);

    // Mutate the very last pixel (trailing 4-byte odd column) across all 4 channels.
    let last_px = y0 * stride + (full_w - 1) * 4;
    for ch in 0..4usize {
        frame[last_px + ch] ^= 0x80;
        let mutated = hash_tile(&frame, stride, x0, y0, tw, th);
        frame[last_px + ch] ^= 0x80;
        assert_ne!(mutated, base, "missed trailing odd-column mutation ch={ch}");
    }
}

#[test]
fn sample_mcu_420_fast_path_matches_clamped_bgra_and_rgba() {
    let (w, h, stride) = (37usize, 35usize, 40usize * 4);
    let pixels: Vec<u8> = (0..stride * h)
        .map(|i| (i.wrapping_mul(37) ^ (i >> 3)) as u8)
        .collect();
    let cases = [
        (0, 0, w, h, 0, 0),
        (0, 0, w, h, 32, 0),
        (5, 3, 21, 19, 0, 0),
        (5, 3, 21, 19, 16, 16),
    ];
    for is_bgra in [false, true] {
        for (x0, y0, tw, th, mx, my) in cases {
            let t = TileRegion {
                pixels: &pixels,
                stride,
                x0,
                y0,
                tw,
                th,
                is_bgra,
            };
            let (mut yf, mut cbf, mut crf) = ([[0; 64]; 4], [0; 64], [0; 64]);
            let (mut yr, mut cbr, mut crr) = ([[0; 64]; 4], [0; 64], [0; 64]);
            sample_mcu_420(t, mx, my, &mut yf, &mut cbf, &mut crf);
            sample_mcu_420_clamped(t, mx, my, &mut yr, &mut cbr, &mut crr);
            assert_eq!((yf, cbf, crf), (yr, cbr, crr));
        }
    }
}

#[test]
fn quant_coeff_recip_matches_exact_division() {
    let mut mismatches = 0usize;
    for q in 1..=255i32 {
        let recip = quant_recip(q);
        for v in (-4096..=4096i32).chain([-32768, -32767, -16384, 16384, 32766, 32767]) {
            let ref_q = if v >= 0 {
                (v + q / 2) / q
            } else {
                (v - q / 2) / q
            };
            if quant_coeff(v, q, recip) != ref_q {
                mismatches += 1;
            }
        }
    }
    assert_eq!(mismatches, 0);
}

#[test]
fn encode_frame_rejects_overflowing_dimensions() {
    let mut enc = DirtyTileEncoder::new(76);
    let pixels = [0u8; 16];
    // width * 4 overflows usize
    assert!(
        enc.encode_frame(&pixels, 16, usize::MAX / 4 + 1, 1, false, false)
            .is_none()
    );
    // stride * height overflows usize
    assert!(
        enc.encode_frame(&pixels, usize::MAX / 2 + 1, 1, 2, false, false)
            .is_none()
    );
}

#[test]
fn encode_frame_rejects_dimensions_exceeding_u16_max() {
    let mut enc = DirtyTileEncoder::new(76);
    let over = u16::MAX as usize + 1;
    let pixels = vec![0u8; over * 4];
    // width > u16::MAX with sufficient stride and buffer length
    assert!(
        enc.encode_frame(&pixels, over * 4, over, 1, false, false)
            .is_none()
    );
    // height > u16::MAX with sufficient stride and buffer length
    assert!(
        enc.encode_frame(&pixels, 4, 1, over, false, false)
            .is_none()
    );
}

#[test]
fn should_send_full_frame_guards_u16_count_and_ratio() {
    let max_u16 = u16::MAX as usize;
    assert!(!should_send_full_frame(false, max_u16, 1_000_000));
    assert!(should_send_full_frame(false, max_u16 + 1, 1_000_000));
    assert!(should_send_full_frame(true, 1, 1_000_000));
    // Exact 3/4 ratio boundary
    assert!(!should_send_full_frame(false, 2, 4));
    assert!(should_send_full_frame(false, 3, 4));
    assert!(!should_send_full_frame(false, 74, 100));
    assert!(should_send_full_frame(false, 75, 100));
}

#[test]
fn encode_frame_into_matches_encode_frame_and_reuses_capacity() {
    let (w, h) = (192usize, 128usize);
    let stride = w * 4;
    let mut frame = vec![0u8; stride * h];
    for y in 0..h {
        for x in 0..w {
            let o = y * stride + x * 4;
            if let Some(px) = frame.get_mut(o..o + 4) {
                px.copy_from_slice(&[(x * 3) as u8, (y * 2) as u8, 128, 255]);
            }
        }
    }

    let mut enc_ref = DirtyTileEncoder::new(76);
    let mut enc_reuse = DirtyTileEncoder::new(76);
    let mut out = Vec::with_capacity(64 * 1024);
    let initial_cap = out.capacity();
    let initial_ptr = out.as_ptr();

    let Some((ref1, full1, count1)) = enc_ref.encode_frame(&frame, stride, w, h, false, false)
    else {
        panic!("expected first ref frame");
    };
    let Some((got_full1, got_count1)) = enc_reuse.encode_frame_into(
        TileFrame {
            pixels: &frame,
            stride,
            width: w,
            height: h,
            is_bgra: false,
            force_full: false,
        },
        &mut out,
    ) else {
        panic!("expected first reuse frame");
    };
    assert_eq!((got_full1, got_count1), (full1, count1));
    assert_eq!(out, ref1);
    assert_eq!(out.capacity(), initial_cap);
    assert_eq!(out.as_ptr(), initial_ptr);

    // Unchanged frame clears `out` while retaining capacity.
    let Some((got_full2, got_count2)) = enc_reuse.encode_frame_into(
        TileFrame {
            pixels: &frame,
            stride,
            width: w,
            height: h,
            is_bgra: false,
            force_full: false,
        },
        &mut out,
    ) else {
        panic!("expected unchanged reuse frame");
    };
    let Some((ref2, full2, count2)) = enc_ref.encode_frame(&frame, stride, w, h, false, false)
    else {
        panic!("expected unchanged ref frame");
    };
    assert_eq!((got_full2, got_count2), (full2, count2));
    assert_eq!(out, ref2);
    assert!(out.is_empty());
    assert_eq!(out.capacity(), initial_cap);

    // Single-tile delta reuses the same buffer allocation and matches byte-for-byte.
    if let Some(px0) = frame.get_mut(0) {
        *px0 = 255;
    }
    let Some((ref3, full3, count3)) = enc_ref.encode_frame(&frame, stride, w, h, false, false)
    else {
        panic!("expected delta ref frame");
    };
    let Some((got_full3, got_count3)) = enc_reuse.encode_frame_into(
        TileFrame {
            pixels: &frame,
            stride,
            width: w,
            height: h,
            is_bgra: false,
            force_full: false,
        },
        &mut out,
    ) else {
        panic!("expected delta reuse frame");
    };
    assert_eq!((got_full3, got_count3), (full3, count3));
    assert_eq!(out, ref3);
    assert_eq!(out.capacity(), initial_cap);
    assert_eq!(out.as_ptr(), initial_ptr);
}

#[test]
fn fixed_point_fdct_matches_reference_2d_dct() {
    use core::f64::consts::{FRAC_1_SQRT_2, PI};

    fn ref_dct_2d(input: &[i32; 64]) -> [f64; 64] {
        let mut out = [0.0f64; 64];
        for (v, out_row) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            let cv = if v == 0 { FRAC_1_SQRT_2 } else { 1.0 };
            for (u, dst) in out_row.iter_mut().enumerate() {
                let cu = if u == 0 { FRAC_1_SQRT_2 } else { 1.0 };
                let mut acc = 0.0f64;
                for (y, in_row) in input.as_chunks::<8>().0.iter().enumerate() {
                    let cos_y = (((2 * y + 1) * v) as f64 * PI / 16.0).cos();
                    for (x, &sample) in in_row.iter().enumerate() {
                        let cos_x = (((2 * x + 1) * u) as f64 * PI / 16.0).cos();
                        acc += f64::from(sample) * cos_x * cos_y;
                    }
                }
                *dst = 0.25 * cu * cv * acc;
            }
        }
        out
    }

    fn assert_block_close(label: &str, input: [i32; 64]) {
        let reference = ref_dct_2d(&input);
        let mut got = input;
        fdct_8x8(&mut got);
        for (idx, (&actual, &expected)) in got.iter().zip(reference.iter()).enumerate() {
            let rounded = expected.round() as i32;
            let abs_err = actual.abs_diff(rounded);
            assert!(
                abs_err <= 1,
                "{label}: coeff {idx} mismatch: got={actual}, ref={expected:.4} (rounded={rounded}, err={abs_err})"
            );
            assert!(
                (f64::from(actual) - expected).abs() <= 1.0,
                "{label}: coeff {idx} float error > 1.0: got={actual}, ref={expected:.4}"
            );
        }
    }

    assert_block_close("dc_zero", [0; 64]);
    assert_block_close("dc_pos", [127; 64]);
    assert_block_close("dc_neg", [-128; 64]);

    let mut checker = [0i32; 64];
    let mut ramp = [0i32; 64];
    let mut quad = [0i32; 64];
    for (r, ((c_row, r_row), q_row)) in checker
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(ramp.as_chunks_mut::<8>().0.iter_mut())
        .zip(quad.as_chunks_mut::<8>().0.iter_mut())
        .enumerate()
    {
        for (c, ((cv, rv), qv)) in c_row
            .iter_mut()
            .zip(r_row.iter_mut())
            .zip(q_row.iter_mut())
            .enumerate()
        {
            *cv = if (r + c) & 1 == 0 { 127 } else { -128 };
            *rv = (r as i32) * 16 + (c as i32) * 16 - 128;
            *qv = if (r < 4) ^ (c < 4) { 127 } else { -128 };
        }
    }
    assert_block_close("checkerboard", checker);
    assert_block_close("ramp", ramp);
    assert_block_close("quadrant", quad);

    let mut impulse_dc = [0i32; 64];
    if let Some(slot) = impulse_dc.get_mut(0) {
        *slot = 127;
    }
    assert_block_close("impulse_0", impulse_dc);

    let mut impulse_mid = [0i32; 64];
    if let Some(slot) = impulse_mid.get_mut(27) {
        *slot = -128;
    }
    assert_block_close("impulse_27", impulse_mid);

    // Deterministic LCG across 200 pseudo-random blocks in [-128, 127].
    let mut state: u64 = 0x1234_5678_9ABC_DEF0;
    for _ in 0..200usize {
        let mut blk = [0i32; 64];
        for slot in &mut blk {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *slot = ((state >> 56) as i32) - 128;
        }
        assert_block_close("lcg", blk);
    }
}

#[test]
fn tile_output_reserve_bounds_initial_and_reuses_prior_size() {
    // First frame with 1 dirty tile reserves 1024 + 16 bytes.
    assert_eq!(tile_output_reserve(1, 0, 0), 1040);
    // High dirty-tile count on first frame is capped at 128 KiB instead of dirty_len * 1400.
    assert_eq!(tile_output_reserve(300, 0, 0), 128 * 1024);
    // Prior encoded size guides subsequent fresh-buffer allocations.
    assert_eq!(tile_output_reserve(300, 24_000, 0), 24_016);
    // Existing sufficient capacity performs zero extra reservation.
    assert_eq!(tile_output_reserve(300, 24_000, 32_768), 0);
    // Partial existing capacity only reserves the deficit up to the cap.
    assert_eq!(tile_output_reserve(300, 0, 64 * 1024), 64 * 1024);
}

#[test]
fn encode_block_single_pass_matches_reference_two_pass() {
    fn encode_block_ref(
        dct: &[i32; 64],
        qt: &[i32; 64],
        qt_recip: &[u64; 64],
        prev_dc: &mut i32,
        dc_table: &[(u16, u8); 12],
        ac_table: &[(u16, u8); 256],
        bw: &mut BitWriter<'_>,
    ) {
        let mut zz = [0i32; 64];
        for (((dst, &zi), &q), &recip) in zz
            .iter_mut()
            .zip(ZIGZAG.iter())
            .zip(qt.iter())
            .zip(qt_recip.iter())
        {
            if let Some(&d) = dct.get(zi) {
                *dst = quant_coeff(d, q, recip);
            }
        }
        let dc = zz.first().copied().unwrap_or(0);
        let diff = dc - *prev_dc;
        *prev_dc = dc;
        let (cat, bits) = encode_vli(diff);
        if let Some(&(code, len)) = dc_table.get(cat.min(11) as usize) {
            bw.put_bits(u32::from(code), len);
        }
        if cat > 0 {
            bw.put_bits(u32::from(bits), cat);
        }
        let mut last_nz = 63usize;
        while last_nz > 0 && zz.get(last_nz) == Some(&0) {
            last_nz -= 1;
        }
        let mut run = 0u8;
        if let Some(ac_slice) = zz.get(1..=last_nz) {
            for &val in ac_slice {
                if val == 0 {
                    run += 1;
                    if run == 16 {
                        if let Some(&(c, l)) = ac_table.get(0xF0) {
                            bw.put_bits(u32::from(c), l);
                        }
                        run = 0;
                    }
                } else {
                    let clamped = val.clamp(-1023, 1023);
                    let (cat, bits) = encode_vli(clamped);
                    let sym = ((run as usize) << 4) | (cat as usize);
                    if let Some(&(c, l)) = ac_table.get(sym) {
                        bw.put_bits(u32::from(c), l);
                    }
                    bw.put_bits(u32::from(bits), cat);
                    run = 0;
                }
            }
        }
        if last_nz < 63
            && let Some(&(c, l)) = ac_table.get(0x00)
        {
            bw.put_bits(u32::from(c), l);
        }
    }

    let qt = [1i32; 64];
    let qt_recip = [quant_recip(1); 64];
    let set_zz = |blk: &mut [i32; 64], idx: usize, val: i32| {
        if let Some(&zi) = ZIGZAG.get(idx)
            && let Some(slot) = blk.get_mut(zi)
        {
            *slot = val;
        }
    };

    let mut all_zero = [0i32; 64];
    set_zz(&mut all_zero, 0, 12);

    let mut last_idx_63 = [0i32; 64];
    set_zz(&mut last_idx_63, 0, -5);
    set_zz(&mut last_idx_63, 63, 7);

    let mut multi_zrl = [0i32; 64];
    set_zz(&mut multi_zrl, 0, 3);
    set_zz(&mut multi_zrl, 33, -9); // 2 ZRLs (32 zeros) before non-zero + trailing ZRL folded into EOB

    let mut mixed_15_16 = [0i32; 64];
    set_zz(&mut mixed_15_16, 16, 4); // run=15
    set_zz(&mut mixed_15_16, 33, -1500); // ZRL + clamped val
    set_zz(&mut mixed_15_16, 63, 1); // no EOB

    let mut cases = vec![all_zero, last_idx_63, multi_zrl, mixed_15_16];
    let mut state: u64 = 0xCAFE_BABE_DEAD_BEEF;
    for _ in 0..32usize {
        let mut blk = [0i32; 64];
        for slot in &mut blk {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            if (state & 3) == 0 {
                *slot = ((state >> 56) as i32) - 128;
            }
        }
        cases.push(blk);
    }

    for (idx, blk) in cases.iter().enumerate() {
        let (mut got_buf, mut ref_buf) = (Vec::new(), Vec::new());
        let (mut got_dc, mut ref_dc) = (4i32, 4i32);
        {
            let mut bw = BitWriter::new(&mut got_buf);
            encode_block(
                blk,
                &qt,
                &qt_recip,
                &mut got_dc,
                &DC_LUMA_CODES,
                &AC_LUMA_CODES,
                &mut bw,
            );
            bw.finish();
        }
        {
            let mut bw = BitWriter::new(&mut ref_buf);
            encode_block_ref(
                blk,
                &qt,
                &qt_recip,
                &mut ref_dc,
                &DC_LUMA_CODES,
                &AC_LUMA_CODES,
                &mut bw,
            );
            bw.finish();
        }
        assert_eq!(got_dc, ref_dc, "case {idx}: prev_dc mismatch");
        assert_eq!(got_buf, ref_buf, "case {idx}: bitstream mismatch");
    }
}
