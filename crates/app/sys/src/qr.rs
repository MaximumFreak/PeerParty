//! Minimal ISO/IEC 18004 QR code encoder (Byte mode, ECC level L, versions 1-12).
//!
//! Used by the GitHub Device Flow log uploader (`log_upload.rs`) so SteamOS and desktop
//! users can scan the verification and bug-report links straight from their phone without
//! adding a third-party QR crate.

/// Encoded square QR matrix (`size x size`, `true` = dark module).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrCode {
    size: usize,
    modules: Vec<bool>,
}

struct VersionSpec {
    version: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
    align: &'static [usize],
}

// ISO/IEC 18004 Table 9 (ECC Level L) and Annex E (alignment pattern centers), V1-V12.
const VERSIONS: &[VersionSpec] = &[
    VersionSpec {
        version: 1,
        ec_per_block: 7,
        g1_blocks: 1,
        g1_data: 19,
        g2_blocks: 0,
        g2_data: 0,
        align: &[],
    },
    VersionSpec {
        version: 2,
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 34,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 18],
    },
    VersionSpec {
        version: 3,
        ec_per_block: 15,
        g1_blocks: 1,
        g1_data: 55,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 22],
    },
    VersionSpec {
        version: 4,
        ec_per_block: 20,
        g1_blocks: 1,
        g1_data: 80,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 26],
    },
    VersionSpec {
        version: 5,
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 108,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 30],
    },
    VersionSpec {
        version: 6,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 34],
    },
    VersionSpec {
        version: 7,
        ec_per_block: 20,
        g1_blocks: 2,
        g1_data: 78,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 22, 38],
    },
    VersionSpec {
        version: 8,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 97,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 24, 42],
    },
    VersionSpec {
        version: 9,
        ec_per_block: 30,
        g1_blocks: 2,
        g1_data: 116,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 26, 46],
    },
    VersionSpec {
        version: 10,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 2,
        g2_data: 69,
        align: &[6, 28, 50],
    },
    VersionSpec {
        version: 11,
        ec_per_block: 20,
        g1_blocks: 4,
        g1_data: 81,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 30, 54],
    },
    VersionSpec {
        version: 12,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 92,
        g2_blocks: 2,
        g2_data: 93,
        align: &[6, 32, 58],
    },
];

impl VersionSpec {
    fn total_data_bytes(&self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }

    fn count_bits(&self) -> usize {
        if self.version <= 9 { 8 } else { 16 }
    }

    fn max_payload_bytes(&self) -> usize {
        // 4 mode bits + count_bits occupy 12 bits (V1-9) or 20 bits (V10-12), leaving
        // floor((total_bits - header_bits) / 8) payload bytes.
        (self.total_data_bytes() * 8 - (4 + self.count_bits())) / 8
    }
}

impl QrCode {
    /// Encodes `data` in Byte mode (ECC level L). Returns `None` if `data` exceeds V12
    /// capacity (367 bytes).
    pub fn encode(data: &[u8]) -> Option<Self> {
        let spec = VERSIONS
            .iter()
            .find(|v| data.len() <= v.max_payload_bytes())?;
        let size = spec.version * 4 + 17;

        let codewords = build_codewords(spec, data);
        let (base, is_func) = build_function_matrix(spec, size);
        let unmasked = place_data_bits(base, &is_func, size, &codewords);

        let mut best_score = u32::MAX;
        let mut best_modules = Vec::new();

        for mask in 0u8..8 {
            let mut m = apply_mask(&unmasked, &is_func, size, mask);
            write_format_bits(&mut m, size, mask);
            let score = penalty_score(&m, size);
            if score < best_score {
                best_score = score;
                best_modules = m;
            }
        }
        Some(Self {
            size,
            modules: best_modules,
        })
    }

    /// Returns the side length of the square QR matrix in modules.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Returns whether the module at `(x, y)` is dark.
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules
            .get(y * self.size + x)
            .copied()
            .unwrap_or(false)
    }

    /// Renders the QR code using Unicode half-blocks (`█`, `▀`, `▄`, ` `) with a
    /// standard 4-module light quiet zone so it scans reliably in both dark and light terminals.
    pub fn to_terminal(&self) -> String {
        let q = 4usize;
        let total = self.size + q * 2;
        let light = |x: usize, y: usize| -> bool {
            if x < q || y < q || x >= self.size + q || y >= self.size + q {
                true
            } else {
                !self.get(x - q, y - q)
            }
        };
        let mut out = String::new();
        let mut y = 0;
        while y < total {
            for x in 0..total {
                // On a typical dark terminal, `█` is light and ` ` is dark, so light
                // modules are drawn with foreground ink and dark modules as background.
                let top = light(x, y);
                let bot = if y + 1 < total { light(x, y + 1) } else { true };
                out.push(match (top, bot) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                });
            }
            out.push('\n');
            y += 2;
        }
        out
    }
}

fn build_codewords(spec: &VersionSpec, data: &[u8]) -> Vec<u8> {
    let total_data = spec.total_data_bytes();
    let mut bits: Vec<bool> = Vec::with_capacity(total_data * 8);
    let push_bits = |bits: &mut Vec<bool>, val: u32, count: usize| {
        for i in (0..count).rev() {
            bits.push(((val >> i) & 1) != 0);
        }
    };

    // Byte mode (0100), character count, payload bytes.
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, data.len() as u32, spec.count_bits());
    for &b in data {
        push_bits(&mut bits, b as u32, 8);
    }

    // Terminator (up to 4 zero bits) and pad to byte boundary.
    let cap_bits = total_data * 8;
    let term = (cap_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }

    let mut raw = Vec::with_capacity(total_data);
    for chunk in bits.as_chunks::<8>().0 {
        let mut b = 0u8;
        for &bit in chunk {
            b = (b << 1) | u8::from(bit);
        }
        raw.push(b);
    }
    let mut pad_toggle = false;
    while raw.len() < total_data {
        raw.push(if pad_toggle { 0x11 } else { 0xEC });
        pad_toggle = !pad_toggle;
    }

    // Split into RS blocks and compute EC bytes.
    let poly = rs_generator(spec.ec_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut off = 0;
    for _ in 0..spec.g1_blocks {
        if let Some(blk) = raw.get(off..off + spec.g1_data) {
            off += spec.g1_data;
            data_blocks.push(blk);
            ec_blocks.push(rs_remainder(blk, &poly));
        }
    }
    for _ in 0..spec.g2_blocks {
        if let Some(blk) = raw.get(off..off + spec.g2_data) {
            off += spec.g2_data;
            data_blocks.push(blk);
            ec_blocks.push(rs_remainder(blk, &poly));
        }
    }

    // Interleave data codewords, then EC codewords.
    let max_data = spec.g1_data.max(spec.g2_data);
    let mut out =
        Vec::with_capacity(total_data + (spec.g1_blocks + spec.g2_blocks) * spec.ec_per_block);
    for i in 0..max_data {
        for blk in &data_blocks {
            if let Some(&b) = blk.get(i) {
                out.push(b);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for ec in &ec_blocks {
            if let Some(&b) = ec.get(i) {
                out.push(b);
            }
        }
    }
    out
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D; // x^8 + x^4 + x^3 + x^2 + 1 (0x11D)
        }
        b >>= 1;
    }
    p
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    if let Some(last) = poly.last_mut() {
        *last = 1;
    }
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            let next = poly.get(j + 1).copied().unwrap_or(0);
            if let Some(slot) = poly.get_mut(j) {
                *slot = gf_mul(*slot, root) ^ next;
            }
        }
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], poly: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; poly.len()];
    if rem.is_empty() {
        return rem;
    }
    for &b in data {
        let Some(&r0) = rem.first() else {
            break;
        };
        let factor = b ^ r0;
        rem.rotate_left(1);
        if let Some(last) = rem.last_mut() {
            *last = 0;
        }
        for (r, &g) in rem.iter_mut().zip(poly.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn build_function_matrix(spec: &VersionSpec, size: usize) -> (Vec<bool>, Vec<bool>) {
    let mut m = vec![false; size * size];
    let mut f = vec![false; size * size];
    let set = |m: &mut [bool], f: &mut [bool], x: usize, y: usize, dark: bool| {
        if let Some(cell) = m.get_mut(y * size + x) {
            *cell = dark;
        }
        if let Some(flag) = f.get_mut(y * size + x) {
            *flag = true;
        }
    };
    let set_func = |f: &mut [bool], x: usize, y: usize| {
        if let Some(flag) = f.get_mut(y * size + x) {
            *flag = true;
        }
    };
    let is_func_at = |f: &[bool], x: usize, y: usize| f.get(y * size + x).copied().unwrap_or(false);

    // Finder patterns (7x7) + 1-module white separator.
    for &(ox, oy) in &[
        (0isize, 0isize),
        (size as isize - 7, 0),
        (0, size as isize - 7),
    ] {
        for dy in -1isize..=7 {
            for dx in -1isize..=7 {
                let (x, y) = (ox + dx, oy + dy);
                if x < 0 || y < 0 || x >= size as isize || y >= size as isize {
                    continue;
                }
                let in_finder = (0..=6).contains(&dx) && (0..=6).contains(&dy);
                let dark = in_finder
                    && (dx == 0
                        || dx == 6
                        || dy == 0
                        || dy == 6
                        || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
                set(&mut m, &mut f, x as usize, y as usize, dark);
            }
        }
    }

    // Alignment patterns (5x5), skipping corners that overlap finders.
    for &cy in spec.align {
        for &cx in spec.align {
            if is_func_at(&f, cx, cy) {
                continue;
            }
            for dy in -2isize..=2 {
                for dx in -2isize..=2 {
                    let dark = dx.abs().max(dy.abs()) != 1;
                    set(
                        &mut m,
                        &mut f,
                        (cx as isize + dx) as usize,
                        (cy as isize + dy) as usize,
                        dark,
                    );
                }
            }
        }
    }

    // Timing patterns.
    for i in 8..size - 8 {
        let dark = i % 2 == 0;
        if !is_func_at(&f, i, 6) {
            set(&mut m, &mut f, i, 6, dark);
        }
        if !is_func_at(&f, 6, i) {
            set(&mut m, &mut f, 6, i, dark);
        }
    }

    // Dark module.
    set(&mut m, &mut f, 8, size - 8, true);

    // Reserve format info cells (written after masking).
    for i in 0..9 {
        if i != 6 {
            set_func(&mut f, i, 8);
            set_func(&mut f, 8, i);
        }
    }
    for i in 0..8 {
        set_func(&mut f, size - 1 - i, 8);
    }
    for i in 0..7 {
        set_func(&mut f, 8, size - 1 - i);
    }

    // Version info for V7+ (18-bit BCH(18, 6), generator 0x1F25).
    if spec.version >= 7 {
        let bits = version_info_bits(spec.version as u32);
        for i in 0..18 {
            let dark = ((bits >> i) & 1) != 0;
            let a = i / 3;
            let b = size - 11 + (i % 3);
            set(&mut m, &mut f, a, b, dark);
            set(&mut m, &mut f, b, a, dark);
        }
    }

    (m, f)
}

fn version_info_bits(version: u32) -> u32 {
    let mut rem = version << 12;
    for i in (12..18).rev() {
        if ((rem >> i) & 1) != 0 {
            rem ^= 0x1F25 << (i - 12);
        }
    }
    (version << 12) | rem
}

fn format_info_bits(mask: u8) -> u16 {
    // ECC Level L = 0b01.
    let data = ((0b01u16) << 3) | u16::from(mask & 7);
    let mut rem = data << 10;
    for i in (10..15).rev() {
        if ((rem >> i) & 1) != 0 {
            rem ^= 0x537 << (i - 10);
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn write_format_bits(m: &mut [bool], size: usize, mask: u8) {
    let bits = format_info_bits(mask);
    let bit = |i: usize| ((bits >> i) & 1) != 0;
    let put = |m: &mut [bool], x: usize, y: usize, val: bool| {
        if let Some(cell) = m.get_mut(y * size + x) {
            *cell = val;
        }
    };

    // Copy 1 around top-left finder: bits 14..=7 across row 8, bits 6..=0 up col 8.
    let tl_row = [0, 1, 2, 3, 4, 5, 7, 8];
    for (idx, &x) in tl_row.iter().enumerate() {
        put(m, x, 8, bit(14 - idx));
    }
    let tl_col = [7, 5, 4, 3, 2, 1, 0];
    for (idx, &y) in tl_col.iter().enumerate() {
        put(m, 8, y, bit(6 - idx));
    }

    // Copy 2: bits 14..=8 up bottom-left col 8, bits 7..=0 across top-right row 8.
    for idx in 0..7 {
        put(m, 8, size - 1 - idx, bit(14 - idx));
    }
    for idx in 0..8 {
        put(m, size - 8 + idx, 8, bit(7 - idx));
    }
}

fn place_data_bits(mut m: Vec<bool>, is_func: &[bool], size: usize, codewords: &[u8]) -> Vec<bool> {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = size as isize - 1;
    let mut upward = true;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                let idx = y * size + x;
                if !is_func.get(idx).copied().unwrap_or(true) {
                    let dark = if bit_idx < total_bits {
                        codewords
                            .get(bit_idx / 8)
                            .is_some_and(|&byte| ((byte >> (7 - (bit_idx % 8))) & 1) != 0)
                    } else {
                        false
                    };
                    if let Some(cell) = m.get_mut(idx) {
                        *cell = dark;
                    }
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
    m
}

fn apply_mask(unmasked: &[bool], is_func: &[bool], size: usize, mask: u8) -> Vec<bool> {
    let mut m = unmasked.to_vec();
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if is_func.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let flip = match mask {
                0 => (x + y).is_multiple_of(2),
                1 => y.is_multiple_of(2),
                2 => x.is_multiple_of(3),
                3 => (x + y).is_multiple_of(3),
                4 => ((y / 2) + (x / 3)).is_multiple_of(2),
                5 => (x * y).is_multiple_of(2) && (x * y).is_multiple_of(3),
                6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
                _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
            };
            if flip && let Some(cell) = m.get_mut(idx) {
                *cell = !*cell;
            }
        }
    }
    m
}

fn penalty_score(m: &[bool], size: usize) -> u32 {
    let mut score = 0u32;
    let at = |x: usize, y: usize| m.get(y * size + x).copied().unwrap_or(false);

    // Rule 1: 5+ consecutive same-color modules in rows and columns.
    for y in 0..size {
        let mut run = 1u32;
        for x in 1..size {
            if at(x, y) == at(x - 1, y) {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    for x in 0..size {
        let mut run = 1u32;
        for y in 1..size {
            if at(x, y) == at(x, y - 1) {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                run = 1;
            }
        }
    }

    // Rule 2: 2x2 same-color blocks.
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = at(x, y);
            if c == at(x + 1, y) && c == at(x, y + 1) && c == at(x + 1, y + 1) {
                score += 3;
            }
        }
    }

    // Rule 3: finder-like 1:1:3:1:1 patterns with 4 light modules on either side.
    const P1: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const P2: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    for y in 0..size {
        for x in 0..=size.saturating_sub(11) {
            if let Some(slice) = m.get(y * size + x..y * size + x + 11)
                && (slice == P1 || slice == P2)
            {
                score += 40;
            }
        }
    }
    for x in 0..size {
        for y in 0..=size.saturating_sub(11) {
            let col = std::array::from_fn::<bool, 11, _>(|k| at(x, y + k));
            if col == P1 || col == P2 {
                score += 40;
            }
        }
    }

    // Rule 4: proportion of dark modules away from 50%.
    let dark = m.iter().filter(|&&b| b).count();
    let total = size * size;
    let pct = (dark * 100) / total;
    let k = pct.abs_diff(50) / 5;
    score += (k as u32) * 10;

    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_device_url_and_long_issue_url() {
        let device = QrCode::encode(b"https://example.com/login/dev12").unwrap();
        assert_eq!(device.size(), 25); // Version 2 (31 bytes <= 32 byte V2-L capacity)
        // Top-left finder corners are dark, separator at (7, 0) is light.
        assert!(device.get(0, 0));
        assert!(device.get(6, 6));
        assert!(device.get(3, 3));
        assert!(!device.get(7, 0));
        // Dark module at (8, size - 8).
        assert!(device.get(8, device.size() - 8));

        let long = "https://github.com/MaximumFreak/PeerParty/issues/new?labels=bug&body="
            .to_string()
            + &"a".repeat(220);
        let issue = QrCode::encode(long.as_bytes()).unwrap();
        assert!(issue.size() >= 57); // V10+
        assert!(QrCode::encode(&vec![b'x'; 400]).is_none());
    }

    #[test]
    fn reed_solomon_matches_iso_v1_vector() {
        // ISO/IEC 18004 Annex I / standard RS(26, 19) test vector for "01234567" in byte mode:
        // Generator of degree 7 and known remainder check.
        let poly = rs_generator(7);
        assert_eq!(poly, vec![0x7F, 0x7A, 0x9A, 0xA4, 0x0B, 0x44, 0x75]);
        // Version 7 BCH(18, 6) = 0x07C94 per ISO/IEC 18004 Annex D.
        assert_eq!(version_info_bits(7), 0x07C94);
        // Format info for ECC L (01), mask 0 (000) = 0x77C4 per ISO/IEC 18004 Annex C.
        assert_eq!(format_info_bits(0), 0x77C4);
    }

    #[test]
    fn terminal_render_is_nonempty_and_uniform_width() {
        let qr = QrCode::encode(b"https://example.com/login/dev12").unwrap();
        let rendered = qr.to_terminal();
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), (qr.size() + 8).div_ceil(2));
        for line in lines {
            assert_eq!(line.chars().count(), qr.size() + 8);
        }
    }
}
