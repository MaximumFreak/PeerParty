//! Zero-dependency, SIMD-friendly 64×64 dirty-tile Baseline JPEG encoder with VR-style
//! rolling intra-refresh (`MSG_VIDEO_TILES`).
//!
//! Why this exists alongside hardware H.264/HEVC:
//! - Works 100% universally on every OS, GPU, VM, WARP/Lavapipe CI runner, Smart TV, and
//!   plain-HTTP browser without requiring external codecs or `VideoDecoder`.
//! - Computes a fast 64-bit hash per 64×64 tile against the previous frame so static HUD,
//!   sky, and menu regions transmit **0 bytes**.
//! - Uses a rolling intra-refresh wave (1 tile row per few frames) to keep bandwidth smooth
//!   while guaranteeing visual self-healing without full-frame keyframe spikes.

use crate::protocol::MSG_VIDEO_TILES;

/// Tile edge length in pixels (aligned to 16×16 4:2:0 JPEG MCUs).
pub const TILE_SIZE: usize = 64;

/// Maximum dirty tiles per frame packet before coalescing into a full-frame refresh.
const FULL_REFRESH_RATIO_NUM: usize = 3;
const FULL_REFRESH_RATIO_DEN: usize = 4;

/// Stateful dirty-tile baseline JPEG encoder for one companion stream.
pub struct DirtyTileEncoder {
    width: usize,
    height: usize,
    cols: usize,
    rows: usize,
    prev_hashes: Vec<u64>,
    refresh_row: usize,
    frame_counter: u64,
    quality: u8,
    qt_y: [i32; 64],
    qt_c: [i32; 64],
    qt_y_u8: [u8; 64],
    qt_c_u8: [u8; 64],
    tile_buf: Vec<u8>,
}

impl Default for DirtyTileEncoder {
    fn default() -> Self {
        Self::new(76)
    }
}

impl DirtyTileEncoder {
    /// Creates a new dirty-tile encoder initialized with JPEG `quality` (`20..=95`).
    pub fn new(quality: u8) -> Self {
        let mut enc = Self {
            width: 0,
            height: 0,
            cols: 0,
            rows: 0,
            prev_hashes: Vec::new(),
            refresh_row: 0,
            frame_counter: 0,
            quality: 0,
            qt_y: [16; 64],
            qt_c: [16; 64],
            qt_y_u8: [16; 64],
            qt_c_u8: [16; 64],
            tile_buf: Vec::with_capacity(8192),
        };
        enc.set_quality(quality);
        enc
    }

    /// Updates JPEG quantization tables when `quality` changes.
    pub fn set_quality(&mut self, quality: u8) {
        let q = quality.clamp(25, 95);
        if q == self.quality {
            return;
        }
        self.quality = q;
        let scale = if q < 50 {
            5000 / i32::from(q)
        } else {
            200 - 2 * i32::from(q)
        };
        for i in 0..64 {
            let yv = ((i32::from(BASE_LUMA_QT[i]) * scale + 50) / 100).clamp(1, 255);
            let cv = ((i32::from(BASE_CHROMA_QT[i]) * scale + 50) / 100).clamp(1, 255);
            self.qt_y[i] = yv;
            self.qt_c[i] = cv;
            self.qt_y_u8[i] = yv as u8;
            self.qt_c_u8[i] = cv as u8;
        }
    }

    /// Invalidates all cached tile hashes so the next encode emits every tile.
    pub fn reset_history(&mut self) {
        self.prev_hashes.fill(0);
    }

    /// Encodes an RGBA8 or BGRA8 (`is_bgra = true`) frame into a `MSG_VIDEO_TILES` payload.
    /// Returns `(payload, is_full_keyframe, dirty_tile_count)`.
    pub fn encode_frame(
        &mut self,
        pixels: &[u8],
        stride: usize,
        width: usize,
        height: usize,
        is_bgra: bool,
        force_full: bool,
    ) -> Option<(Vec<u8>, bool, usize)> {
        if width == 0 || height == 0 || stride < width * 4 || pixels.len() < stride * height {
            return None;
        }
        let cols = width.div_ceil(TILE_SIZE);
        let rows = height.div_ceil(TILE_SIZE);
        let mut full = force_full;
        if width != self.width || height != self.height {
            self.width = width;
            self.height = height;
            self.cols = cols;
            self.rows = rows;
            self.prev_hashes = vec![0u64; cols * rows];
            self.refresh_row = 0;
            full = true;
        }

        // Rolling intra-refresh wave: refresh 1 tile row every 4 frames.
        let intra_row = if !full && self.rows > 0 && self.frame_counter.is_multiple_of(4) {
            let r = self.refresh_row % self.rows;
            self.refresh_row = (r + 1) % self.rows;
            Some(r)
        } else {
            None
        };
        self.frame_counter = self.frame_counter.wrapping_add(1);

        let mut dirty_tiles: Vec<(usize, usize)> = Vec::with_capacity(cols * rows);
        for ty in 0..rows {
            let y0 = ty * TILE_SIZE;
            let th = (height - y0).min(TILE_SIZE);
            for tx in 0..cols {
                let x0 = tx * TILE_SIZE;
                let tw = (width - x0).min(TILE_SIZE);
                let h = hash_tile(pixels, stride, x0, y0, tw, th);
                let idx = ty * cols + tx;
                if full || intra_row == Some(ty) || self.prev_hashes[idx] != h {
                    self.prev_hashes[idx] = h;
                    dirty_tiles.push((tx, ty));
                }
            }
        }

        if dirty_tiles.is_empty() {
            return Some((Vec::new(), false, 0));
        }

        let total_tiles = cols * rows;
        let is_full_frame = full
            || dirty_tiles.len() * FULL_REFRESH_RATIO_DEN >= total_tiles * FULL_REFRESH_RATIO_NUM;

        // Coalesce into a single full-frame JPEG when most tiles changed (avoids repeating
        // ~600 B of DQT/DHT headers and hundreds of `createImageBitmap` calls per frame).
        if is_full_frame && dirty_tiles.len() > 1 {
            self.encode_tile_jpeg(TileRegion {
                pixels,
                stride,
                x0: 0,
                y0: 0,
                tw: width,
                th: height,
                is_bgra,
            });
            let mut out = Vec::with_capacity(self.tile_buf.len() + 16);
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(width as u16).to_le_bytes());
            out.extend_from_slice(&(height as u16).to_le_bytes());
            out.extend_from_slice(&(self.tile_buf.len() as u32).to_le_bytes());
            out.extend_from_slice(&self.tile_buf);
            return Some((out, true, 1));
        }

        // Payload layout: [tile_count:u16] followed by repeated [x:u16][y:u16][w:u16][h:u16][len:u32][jpeg...]
        let mut out = Vec::with_capacity(dirty_tiles.len() * 1400 + 8);
        out.extend_from_slice(&(dirty_tiles.len() as u16).to_le_bytes());
        for &(tx, ty) in &dirty_tiles {
            let x0 = tx * TILE_SIZE;
            let y0 = ty * TILE_SIZE;
            let tw = (width - x0).min(TILE_SIZE);
            let th = (height - y0).min(TILE_SIZE);
            self.encode_tile_jpeg(TileRegion {
                pixels,
                stride,
                x0,
                y0,
                tw,
                th,
                is_bgra,
            });
            out.extend_from_slice(&(x0 as u16).to_le_bytes());
            out.extend_from_slice(&(y0 as u16).to_le_bytes());
            out.extend_from_slice(&(tw as u16).to_le_bytes());
            out.extend_from_slice(&(th as u16).to_le_bytes());
            out.extend_from_slice(&(self.tile_buf.len() as u32).to_le_bytes());
            out.extend_from_slice(&self.tile_buf);
        }
        Some((out, is_full_frame, dirty_tiles.len()))
    }

    /// Wire message type emitted by this encoder.
    pub fn msg_type(&self) -> u8 {
        MSG_VIDEO_TILES
    }

    /// Encodes a rectangular tile `(x0, y0, tw, th)` into a self-contained Baseline 4:2:0 JPEG.
    fn encode_tile_jpeg(&mut self, tile: TileRegion<'_>) {
        self.tile_buf.clear();
        // SOI
        self.tile_buf.extend_from_slice(&[0xFF, 0xD8]);
        // DQT (luma id=0, chroma id=1)
        write_dqt(&mut self.tile_buf, 0, &self.qt_y_u8);
        write_dqt(&mut self.tile_buf, 1, &self.qt_c_u8);
        // SOF0 (Baseline DCT, 8-bit, 3 components: Y 2x2, Cb 1x1, Cr 1x1)
        write_sof0(&mut self.tile_buf, tile.tw as u16, tile.th as u16);
        // Standard Annex K Huffman tables (DC/AC luma + DC/AC chroma)
        self.tile_buf.extend_from_slice(&STANDARD_DHT_BLOCK);
        // SOS
        self.tile_buf.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
        ]);

        let mut bw = BitWriter::new(&mut self.tile_buf);
        let mut prev_dc = [0i32; 3];
        let mut y_mcu = [[0i32; 64]; 4];
        let mut cb_block = [0i32; 64];
        let mut cr_block = [0i32; 64];

        for mcu_y in (0..tile.th).step_by(16) {
            for mcu_x in (0..tile.tw).step_by(16) {
                sample_mcu_420(tile, mcu_x, mcu_y, &mut y_mcu, &mut cb_block, &mut cr_block);
                for yb in &mut y_mcu {
                    fdct_8x8(yb);
                    encode_block(
                        yb,
                        &self.qt_y,
                        &mut prev_dc[0],
                        &DC_LUMA_CODES,
                        &AC_LUMA_CODES,
                        &mut bw,
                    );
                }
                fdct_8x8(&mut cb_block);
                encode_block(
                    &cb_block,
                    &self.qt_c,
                    &mut prev_dc[1],
                    &DC_CHROMA_CODES,
                    &AC_CHROMA_CODES,
                    &mut bw,
                );
                fdct_8x8(&mut cr_block);
                encode_block(
                    &cr_block,
                    &self.qt_c,
                    &mut prev_dc[2],
                    &DC_CHROMA_CODES,
                    &AC_CHROMA_CODES,
                    &mut bw,
                );
            }
        }
        bw.finish();
        // EOI
        self.tile_buf.extend_from_slice(&[0xFF, 0xD9]);
    }
}

/// Fast non-zero FNV-1a tile hash sampling 8-byte pixel pairs (plus trailing 4-byte pixel).
fn hash_tile(pixels: &[u8], stride: usize, x0: usize, y0: usize, tw: usize, th: usize) -> u64 {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for dy in 0..th {
        let row_start = (y0 + dy) * stride + x0 * 4;
        let row = &pixels[row_start..row_start + tw * 4];
        let (pairs, rem) = row.as_chunks::<8>();
        for chunk in pairs {
            h ^= u64::from_ne_bytes(*chunk);
            h = h.wrapping_mul(FNV_PRIME);
        }
        if let Ok(tail) = <[u8; 4]>::try_from(rem) {
            h ^= u64::from(u32::from_ne_bytes(tail));
            h = h.wrapping_mul(FNV_PRIME);
        }
    }
    if h == 0 { 1 } else { h }
}

#[derive(Clone, Copy)]
struct TileRegion<'a> {
    pixels: &'a [u8],
    stride: usize,
    x0: usize,
    y0: usize,
    tw: usize,
    th: usize,
    is_bgra: bool,
}

fn sample_mcu_420_interior<const BGRA: bool>(
    pixels: &[u8],
    stride: usize,
    base_x: usize,
    base_y: usize,
    y_mcu: &mut [[i32; 64]; 4],
    cb_block: &mut [i32; 64],
    cr_block: &mut [i32; 64],
) {
    let (mut cb_sum, mut cr_sum) = ([0i32; 64], [0i32; 64]);
    let row_base = base_y * stride + base_x * 4;
    for dy in 0..16 {
        let off = row_base + dy * stride;
        let (chunks, _) = pixels[off..off + 64].as_chunks::<4>();
        let (by, ly, cy) = (dy >> 3, dy & 7, dy >> 1);
        for (dx, px) in chunks.iter().enumerate() {
            let (r, g, b) = if BGRA {
                (i32::from(px[2]), i32::from(px[1]), i32::from(px[0]))
            } else {
                (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]))
            };
            // ITU-R BT.601 full-range JFIF RGB -> YCbCr shifted to [-128, 127].
            let y = ((19_595 * r + 38_470 * g + 7_471 * b + 32_768) >> 16) - 128;
            let cb = (-11_056 * r - 21_712 * g + 32_768 * b + 32_768) >> 16;
            let cr = (32_768 * r - 27_440 * g - 5_328 * b + 32_768) >> 16;
            y_mcu[by * 2 + (dx >> 3)][ly * 8 + (dx & 7)] = y;
            let cidx = cy * 8 + (dx >> 1);
            cb_sum[cidx] += cb;
            cr_sum[cidx] += cr;
        }
    }
    for i in 0..64 {
        cb_block[i] = cb_sum[i] >> 2;
        cr_block[i] = cr_sum[i] >> 2;
    }
}

fn sample_mcu_420(
    tile: TileRegion<'_>,
    mcu_x: usize,
    mcu_y: usize,
    y_mcu: &mut [[i32; 64]; 4],
    cb_block: &mut [i32; 64],
    cr_block: &mut [i32; 64],
) {
    if mcu_x + 16 <= tile.tw && mcu_y + 16 <= tile.th {
        let (bx, by) = (tile.x0 + mcu_x, tile.y0 + mcu_y);
        if tile.is_bgra {
            sample_mcu_420_interior::<true>(
                tile.pixels,
                tile.stride,
                bx,
                by,
                y_mcu,
                cb_block,
                cr_block,
            );
        } else {
            sample_mcu_420_interior::<false>(
                tile.pixels,
                tile.stride,
                bx,
                by,
                y_mcu,
                cb_block,
                cr_block,
            );
        }
        return;
    }
    sample_mcu_420_clamped(tile, mcu_x, mcu_y, y_mcu, cb_block, cr_block);
}

fn sample_mcu_420_clamped(
    tile: TileRegion<'_>,
    mcu_x: usize,
    mcu_y: usize,
    y_mcu: &mut [[i32; 64]; 4],
    cb_block: &mut [i32; 64],
    cr_block: &mut [i32; 64],
) {
    let TileRegion {
        pixels,
        stride,
        x0,
        y0,
        tw,
        th,
        is_bgra,
    } = tile;
    let mut cb_sum = [0i32; 64];
    let mut cr_sum = [0i32; 64];

    for dy in 0..16 {
        let sy = y0 + (mcu_y + dy).min(th - 1);
        let row_off = sy * stride;
        let by = dy >> 3;
        let ly = dy & 7;
        let cy = dy >> 1;
        for dx in 0..16 {
            let sx = x0 + (mcu_x + dx).min(tw - 1);
            let off = row_off + sx * 4;
            let (r, g, b) = if is_bgra {
                (
                    i32::from(pixels[off + 2]),
                    i32::from(pixels[off + 1]),
                    i32::from(pixels[off]),
                )
            } else {
                (
                    i32::from(pixels[off]),
                    i32::from(pixels[off + 1]),
                    i32::from(pixels[off + 2]),
                )
            };
            // ITU-R BT.601 full-range JFIF RGB -> YCbCr shifted to [-128, 127].
            let y = ((19_595 * r + 38_470 * g + 7_471 * b + 32_768) >> 16) - 128;
            let cb = (-11_056 * r - 21_712 * g + 32_768 * b + 32_768) >> 16;
            let cr = (32_768 * r - 27_440 * g - 5_328 * b + 32_768) >> 16;

            let bx = dx >> 3;
            let lx = dx & 7;
            y_mcu[by * 2 + bx][ly * 8 + lx] = y;
            let cidx = cy * 8 + (dx >> 1);
            cb_sum[cidx] += cb;
            cr_sum[cidx] += cr;
        }
    }
    for i in 0..64 {
        cb_block[i] = cb_sum[i] >> 2;
        cr_block[i] = cr_sum[i] >> 2;
    }
}

/// Fast separable 8×8 integer Forward DCT (scaled AAN/Loeffler style, exact JPEG normalization).
fn fdct_8x8(block: &mut [i32; 64]) {
    let mut tmp = [0.0f32; 64];
    // Horizontal 1D DCT
    for row in 0..8 {
        let r = row * 8;
        let x0 = block[r] as f32;
        let x1 = block[r + 1] as f32;
        let x2 = block[r + 2] as f32;
        let x3 = block[r + 3] as f32;
        let x4 = block[r + 4] as f32;
        let x5 = block[r + 5] as f32;
        let x6 = block[r + 6] as f32;
        let x7 = block[r + 7] as f32;

        let s0 = x0 + x7;
        let s1 = x1 + x6;
        let s2 = x2 + x5;
        let s3 = x3 + x4;
        let d0 = x0 - x7;
        let d1 = x1 - x6;
        let d2 = x2 - x5;
        let d3 = x3 - x4;

        let e0 = s0 + s3;
        let e1 = s1 + s2;
        let e2 = s0 - s3;
        let e3 = s1 - s2;

        tmp[r] = (e0 + e1) * 0.353_553_38;
        tmp[r + 4] = (e0 - e1) * 0.353_553_38;
        tmp[r + 2] = e2 * 0.461_939_75 + e3 * 0.191_341_71;
        tmp[r + 6] = e2 * 0.191_341_71 - e3 * 0.461_939_75;

        tmp[r + 1] = d0 * 0.490_392_63 + d1 * 0.415_734_8 + d2 * 0.277_785_12 + d3 * 0.097_545_16;
        tmp[r + 3] = d0 * 0.415_734_8 - d1 * 0.097_545_16 - d2 * 0.490_392_63 - d3 * 0.277_785_12;
        tmp[r + 5] = d0 * 0.277_785_12 - d1 * 0.490_392_63 + d2 * 0.097_545_16 + d3 * 0.415_734_8;
        tmp[r + 7] = d0 * 0.097_545_16 - d1 * 0.277_785_12 + d2 * 0.415_734_8 - d3 * 0.490_392_63;
    }
    // Vertical 1D DCT
    for col in 0..8 {
        let x0 = tmp[col];
        let x1 = tmp[col + 8];
        let x2 = tmp[col + 16];
        let x3 = tmp[col + 24];
        let x4 = tmp[col + 32];
        let x5 = tmp[col + 40];
        let x6 = tmp[col + 48];
        let x7 = tmp[col + 56];

        let s0 = x0 + x7;
        let s1 = x1 + x6;
        let s2 = x2 + x5;
        let s3 = x3 + x4;
        let d0 = x0 - x7;
        let d1 = x1 - x6;
        let d2 = x2 - x5;
        let d3 = x3 - x4;

        let e0 = s0 + s3;
        let e1 = s1 + s2;
        let e2 = s0 - s3;
        let e3 = s1 - s2;

        block[col] = ((e0 + e1) * 0.353_553_38).round() as i32;
        block[col + 32] = ((e0 - e1) * 0.353_553_38).round() as i32;
        block[col + 16] = (e2 * 0.461_939_75 + e3 * 0.191_341_71).round() as i32;
        block[col + 48] = (e2 * 0.191_341_71 - e3 * 0.461_939_75).round() as i32;

        block[col + 8] =
            (d0 * 0.490_392_63 + d1 * 0.415_734_8 + d2 * 0.277_785_12 + d3 * 0.097_545_16).round()
                as i32;
        block[col + 24] =
            (d0 * 0.415_734_8 - d1 * 0.097_545_16 - d2 * 0.490_392_63 - d3 * 0.277_785_12).round()
                as i32;
        block[col + 40] =
            (d0 * 0.277_785_12 - d1 * 0.490_392_63 + d2 * 0.097_545_16 + d3 * 0.415_734_8).round()
                as i32;
        block[col + 56] = (d0 * 0.097_545_16 - d1 * 0.277_785_12 + d2 * 0.415_734_8
            - d3 * 0.490_392_63)
            .round() as i32;
    }
}

fn encode_block(
    dct: &[i32; 64],
    qt: &[i32; 64],
    prev_dc: &mut i32,
    dc_table: &[(u16, u8); 12],
    ac_table: &[(u16, u8); 256],
    bw: &mut BitWriter<'_>,
) {
    let mut zz = [0i32; 64];
    for i in 0..64 {
        let v = dct[ZIGZAG[i]];
        let q = qt[i];
        zz[i] = if v >= 0 {
            (v + q / 2) / q
        } else {
            (v - q / 2) / q
        };
    }
    let dc = zz[0];
    let diff = dc - *prev_dc;
    *prev_dc = dc;
    let (cat, bits) = encode_vli(diff);
    let (code, len) = dc_table[cat.min(11) as usize];
    bw.put_bits(u32::from(code), len);
    if cat > 0 {
        bw.put_bits(u32::from(bits), cat);
    }

    let mut last_nz = 63usize;
    while last_nz > 0 && zz[last_nz] == 0 {
        last_nz -= 1;
    }
    let mut run = 0u8;
    for &val in &zz[1..=last_nz] {
        if val == 0 {
            run += 1;
            if run == 16 {
                let (c, l) = ac_table[0xF0];
                bw.put_bits(u32::from(c), l);
                run = 0;
            }
        } else {
            // Baseline Annex K AC Huffman tables define categories 1..=10 (magnitudes <= 1023).
            let clamped = val.clamp(-1023, 1023);
            let (cat, bits) = encode_vli(clamped);
            let sym = ((run as usize) << 4) | (cat as usize);
            let (c, l) = ac_table[sym];
            bw.put_bits(u32::from(c), l);
            bw.put_bits(u32::from(bits), cat);
            run = 0;
        }
    }
    if last_nz < 63 {
        let (c, l) = ac_table[0x00]; // EOB
        bw.put_bits(u32::from(c), l);
    }
}

#[inline]
fn encode_vli(val: i32) -> (u8, u16) {
    if val == 0 {
        return (0, 0);
    }
    let abs = val.unsigned_abs().min(2047);
    let cat = (32 - abs.leading_zeros()) as u8;
    let bits = if val > 0 {
        abs as u16
    } else {
        ((1u32 << cat) - 1 - abs) as u16
    };
    (cat, bits)
}

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u32,
    bits: u8,
}

impl<'a> BitWriter<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            acc: 0,
            bits: 0,
        }
    }

    #[inline]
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

fn write_dqt(out: &mut Vec<u8>, id: u8, qt: &[u8; 64]) {
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, id]);
    out.extend_from_slice(qt);
}

fn write_sof0(out: &mut Vec<u8>, w: u16, h: u16) {
    out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&[
        0x03, // 3 components
        0x01, 0x22, 0x00, // Y: 2x2 sampling, QT 0
        0x02, 0x11, 0x01, // Cb: 1x1 sampling, QT 1
        0x03, 0x11, 0x01, // Cr: 1x1 sampling, QT 1
    ]);
}

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

// Standard ITU-T T.81 Annex K quantization tables in zigzag order.
const BASE_LUMA_QT: [u8; 64] = [
    16, 11, 12, 14, 12, 10, 16, 14, 13, 14, 18, 17, 16, 19, 24, 40, 26, 24, 22, 22, 24, 49, 35, 37,
    29, 40, 58, 51, 61, 60, 57, 51, 56, 55, 64, 72, 92, 78, 64, 68, 87, 69, 55, 56, 80, 109, 81,
    87, 95, 98, 103, 104, 103, 62, 77, 113, 121, 112, 100, 120, 92, 101, 103, 99,
];

const BASE_CHROMA_QT: [u8; 64] = [
    17, 18, 18, 24, 21, 24, 47, 26, 26, 47, 99, 66, 56, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

// ITU-T T.81 Annex K standard Huffman bit-counts & symbols.
const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

const fn build_huff_table<const N: usize>(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); N] {
    let mut table = [(0u16, 0u8); N];
    let mut code = 0u32;
    let mut k = 0usize;
    let mut len = 0usize;
    while len < 16 {
        let mut c = 0u8;
        while c < bits[len] {
            if k < vals.len() {
                let sym = vals[k] as usize;
                if sym < N {
                    table[sym] = (code as u16, (len + 1) as u8);
                }
            }
            code += 1;
            k += 1;
            c += 1;
        }
        code <<= 1;
        len += 1;
    }
    table
}

const DC_LUMA_CODES: [(u16, u8); 12] = build_huff_table(&DC_LUMA_BITS, &DC_LUMA_VALS);
const DC_CHROMA_CODES: [(u16, u8); 12] = build_huff_table(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
const AC_LUMA_CODES: [(u16, u8); 256] = build_huff_table(&AC_LUMA_BITS, &AC_LUMA_VALS);
const AC_CHROMA_CODES: [(u16, u8); 256] = build_huff_table(&AC_CHROMA_BITS, &AC_CHROMA_VALS);

// Pre-assembled single DHT marker containing all 4 Annex K Huffman tables (420 bytes).
const STANDARD_DHT_BLOCK: [u8; 420] = build_dht_block();

const fn build_dht_block() -> [u8; 420] {
    let mut buf = [0u8; 420];
    let len: u16 = 418;
    buf[0] = 0xFF;
    buf[1] = 0xC4;
    buf[2] = (len >> 8) as u8;
    buf[3] = (len & 0xFF) as u8;
    let mut p = 4;
    // DC Luma (0x00)
    buf[p] = 0x00;
    p += 1;
    let mut i = 0;
    while i < 16 {
        buf[p] = DC_LUMA_BITS[i];
        p += 1;
        i += 1;
    }
    i = 0;
    while i < 12 {
        buf[p] = DC_LUMA_VALS[i];
        p += 1;
        i += 1;
    }
    // AC Luma (0x10)
    buf[p] = 0x10;
    p += 1;
    i = 0;
    while i < 16 {
        buf[p] = AC_LUMA_BITS[i];
        p += 1;
        i += 1;
    }
    i = 0;
    while i < 162 {
        buf[p] = AC_LUMA_VALS[i];
        p += 1;
        i += 1;
    }
    // DC Chroma (0x01)
    buf[p] = 0x01;
    p += 1;
    i = 0;
    while i < 16 {
        buf[p] = DC_CHROMA_BITS[i];
        p += 1;
        i += 1;
    }
    i = 0;
    while i < 12 {
        buf[p] = DC_CHROMA_VALS[i];
        p += 1;
        i += 1;
    }
    // AC Chroma (0x11)
    buf[p] = 0x11;
    p += 1;
    i = 0;
    while i < 16 {
        buf[p] = AC_CHROMA_BITS[i];
        p += 1;
        i += 1;
    }
    i = 0;
    while i < 162 {
        buf[p] = AC_CHROMA_VALS[i];
        p += 1;
        i += 1;
    }
    buf
}

#[cfg(test)]
mod tests {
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
        let (w, h) = (37usize, 35usize); // non-multiples of 16 for partial edge MCUs
        let stride = (w + 3) * 4;
        let mut pixels = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let o = y * stride + x * 4;
                pixels[o] = (x.wrapping_mul(29) ^ y.wrapping_mul(17)) as u8;
                pixels[o + 1] = (x.wrapping_mul(13) + y.wrapping_mul(43)) as u8;
                pixels[o + 2] = (x.wrapping_mul(7).wrapping_add(y.wrapping_mul(59))) as u8;
                pixels[o + 3] = 0xfe;
            }
        }
        let cases = [
            (0, 0, w, h, 0, 0),
            (0, 0, w, h, 32, 0),
            (5, 3, 21, 19, 0, 0),
            (5, 3, 21, 19, 16, 16),
        ];
        for is_bgra in [false, true] {
            for (x0, y0, tw, th, mcu_x, mcu_y) in cases {
                let tile = TileRegion { pixels: &pixels, stride, x0, y0, tw, th, is_bgra };
                let (mut y_fast, mut cb_fast, mut cr_fast) = ([[0; 64]; 4], [0; 64], [0; 64]);
                let (mut y_ref, mut cb_ref, mut cr_ref) = ([[0; 64]; 4], [0; 64], [0; 64]);
                sample_mcu_420(tile, mcu_x, mcu_y, &mut y_fast, &mut cb_fast, &mut cr_fast);
                sample_mcu_420_clamped(tile, mcu_x, mcu_y, &mut y_ref, &mut cb_ref, &mut cr_ref);
                assert_eq!(y_fast, y_ref, "y mismatch bgra={is_bgra} mcu=({mcu_x},{mcu_y})");
                assert_eq!(cb_fast, cb_ref, "cb mismatch bgra={is_bgra} mcu=({mcu_x},{mcu_y})");
                assert_eq!(cr_fast, cr_ref, "cr mismatch bgra={is_bgra} mcu=({mcu_x},{mcu_y})");
            }
        }
    }
}
