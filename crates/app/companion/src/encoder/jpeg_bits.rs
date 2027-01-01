//! JPEG entropy bit writer with a 64-bit accumulator and SWAR `0xFF` byte-stuffing fast path.

pub(super) struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    bits: u8,
}

impl<'a> BitWriter<'a> {
    pub(super) fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            acc: 0,
            bits: 0,
        }
    }

    #[inline]
    pub(super) fn put_bits(&mut self, val: u32, count: u8) {
        if count == 0 {
            return;
        }
        let mask = (1u64 << count) - 1;
        self.acc = (self.acc << count) | (u64::from(val) & mask);
        self.bits += count;
        while self.bits >= 32 {
            self.bits -= 32;
            let w = (self.acc >> self.bits) as u32;
            if has_ff_byte(w) {
                for byte in w.to_be_bytes() {
                    self.out.push(byte);
                    if byte == 0xFF {
                        self.out.push(0x00);
                    }
                }
            } else {
                self.out.extend_from_slice(&w.to_be_bytes());
            }
        }
    }

    pub(super) fn finish(mut self) {
        let rem = self.bits & 7;
        if rem > 0 {
            let pad = 8 - rem;
            self.put_bits((1u32 << pad) - 1, pad);
        }
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = ((self.acc >> self.bits) & 0xFF) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0x00);
            }
        }
    }
}

/// Returns true if any byte lane in `w` equals `0xFF` (SWAR zero-byte test on `!w`).
#[inline]
fn has_ff_byte(w: u32) -> bool {
    ((!w).wrapping_sub(0x0101_0101) & w & 0x8080_8080) != 0
}

pub(super) fn tile_output_reserve(dirty_len: usize, last_bytes: usize, cur_cap: usize) -> usize {
    let est = if last_bytes > 0 {
        last_bytes
    } else {
        dirty_len.saturating_mul(1024)
    };
    est.saturating_add(16)
        .min(128 * 1024)
        .saturating_sub(cur_cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RefBitWriter<'a> {
        out: &'a mut Vec<u8>,
        acc: u32,
        bits: u8,
    }

    impl<'a> RefBitWriter<'a> {
        fn new(out: &'a mut Vec<u8>) -> Self {
            Self {
                out,
                acc: 0,
                bits: 0,
            }
        }

        fn put_bits(&mut self, val: u32, count: u8) {
            if count == 0 {
                return;
            }
            self.acc = (self.acc << count) | (val & ((1u32 << count) - 1));
            self.bits += count;
            while self.bits >= 8 {
                self.bits -= 8;
                let byte = ((self.acc >> self.bits) & 0xFF) as u8;
                self.out.push(byte);
                if byte == 0xFF {
                    self.out.push(0x00);
                }
            }
        }

        fn finish(mut self) {
            if self.bits > 0 {
                let pad = 8 - self.bits;
                self.put_bits((1u32 << pad) - 1, pad);
            }
        }
    }

    fn run_pair(ops: &[(u32, u8)]) -> (Vec<u8>, Vec<u8>) {
        let mut fast = Vec::new();
        let mut slow = Vec::new();
        {
            let mut bw = BitWriter::new(&mut fast);
            let mut rw = RefBitWriter::new(&mut slow);
            for &(v, c) in ops {
                bw.put_bits(v, c);
                rw.put_bits(v, c);
            }
            bw.finish();
            rw.finish();
        }
        (fast, slow)
    }

    #[test]
    fn swar_detects_ff_in_each_lane_and_ignores_boundaries() {
        assert!(!has_ff_byte(0x0000_0000));
        assert!(!has_ff_byte(0xFEFE_FEFE));
        assert!(!has_ff_byte(0x7F7F_7F7F));
        assert!(!has_ff_byte(0x8080_8080));
        assert!(has_ff_byte(0xFF00_0000));
        assert!(has_ff_byte(0x00FF_0000));
        assert!(has_ff_byte(0x0000_FF00));
        assert!(has_ff_byte(0x0000_00FF));
        assert!(has_ff_byte(0xFFFF_FFFF));
    }

    #[test]
    fn matches_reference_for_no_ff_and_each_ff_lane() {
        let words = [
            0x1234_5678u32,
            0x007F_80FE,
            0xFF01_0203,
            0x01FF_0203,
            0x0102_FF03,
            0x0102_03FF,
            0xFFFF_0000,
            0x00FF_FF00,
            0x0000_FFFF,
            0xFFFF_FFFF,
        ];
        for w in words {
            let ops = [
                ((w >> 16) & 0xFFFF, 16),
                (w & 0xFFFF, 16),
                (0x1234, 16),
                (0x5678, 16),
            ];
            let (fast, slow) = run_pair(&ops);
            assert_eq!(fast, slow, "mismatch for word {w:#010x}");
        }
    }

    #[test]
    fn matches_reference_for_consecutive_ff_and_boundary_bytes() {
        let bytes = [
            0x00u32, 0x7F, 0x80, 0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0xFF,
        ];
        let ops: Vec<(u32, u8)> = bytes.iter().map(|&b| (b, 8)).collect();
        let (fast, slow) = run_pair(&ops);
        assert_eq!(fast, slow);
        assert_eq!(
            fast,
            vec![
                0x00, 0x7F, 0x80, 0xFE, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0xFF,
                0x00,
            ]
        );
    }

    #[test]
    fn matches_reference_across_varying_bit_widths_and_zero_count() {
        let mut state = 0x9E37_79B9u32;
        let mut ops = Vec::with_capacity(2048);
        ops.push((0xDEAD_BEEF, 0));
        for i in 0..2047u32 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let width = ((i % 16) + 1) as u8;
            let val = if i % 7 == 0 { 0xFFFF } else { state };
            ops.push((val, width));
        }
        let (fast, slow) = run_pair(&ops);
        assert_eq!(fast, slow);
    }

    #[test]
    fn finish_pads_with_ones_and_stuffs_trailing_ff() {
        // 7 ones + 1 pad one -> 0xFF -> stuffed 0xFF, 0x00.
        let (fast, slow) = run_pair(&[(0x7F, 7)]);
        assert_eq!(fast, slow);
        assert_eq!(fast, vec![0xFF, 0x00]);

        // 3 bytes + 5 ones -> 3 full bytes then 0xFF stuffed.
        let (fast, slow) = run_pair(&[(0x1234, 16), (0x56, 8), (0x1F, 5)]);
        assert_eq!(fast, slow);
        assert_eq!(fast, vec![0x12, 0x34, 0x56, 0xFF, 0x00]);

        // 31 bits of ones -> pads to 32 bits, triggers 4-byte fast-path flush with stuffing.
        let (fast, slow) = run_pair(&[(0xFFFF, 16), (0x7FFF, 15)]);
        assert_eq!(fast, slow);
        assert_eq!(fast, vec![0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00]);

        // Exact byte alignment emits no padding byte.
        let (fast, slow) = run_pair(&[(0xAB, 8), (0xCD, 8)]);
        assert_eq!(fast, slow);
        assert_eq!(fast, vec![0xAB, 0xCD]);

        // Empty writer emits nothing.
        let (fast, slow) = run_pair(&[]);
        assert_eq!(fast, slow);
        assert!(fast.is_empty());
    }
}
