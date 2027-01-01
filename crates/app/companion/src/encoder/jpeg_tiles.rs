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

use super::jpeg_bits::{BitWriter, tile_output_reserve};

/// Tile edge length in pixels (aligned to 16×16 4:2:0 JPEG MCUs).
pub const TILE_SIZE: usize = 64;

/// Maximum dirty tiles per frame packet before coalescing into a full-frame refresh.
const FULL_REFRESH_RATIO_NUM: usize = 3;
const FULL_REFRESH_RATIO_DEN: usize = 4;

/// Returns `true` when dirty tiles should be coalesced into a full-frame refresh
/// (explicitly requested, exceeds `u16::MAX` wire tile count, or meets the 3/4 ratio).
fn should_send_full_frame(force_full: bool, dirty_count: usize, total_tiles: usize) -> bool {
    force_full
        || dirty_count > u16::MAX as usize
        || dirty_count.saturating_mul(FULL_REFRESH_RATIO_DEN)
            >= total_tiles.saturating_mul(FULL_REFRESH_RATIO_NUM)
}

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
    qt_y_recip: [u64; 64],
    qt_c_recip: [u64; 64],
    qt_y_u8: [u8; 64],
    qt_c_u8: [u8; 64],
    tile_buf: Vec<u8>,
    dirty_tiles: Vec<(usize, usize)>,
    last_tile_bytes: usize,
}

impl Default for DirtyTileEncoder {
    fn default() -> Self {
        Self::new(76)
    }
}

/// Input frame parameters for [`DirtyTileEncoder::encode_frame_into`].
#[derive(Clone, Copy)]
pub struct TileFrame<'a> {
    /// Raw RGBA or BGRA frame bytes.
    pub pixels: &'a [u8],
    /// Byte stride between consecutive rows.
    pub stride: usize,
    /// Frame width in pixels.
    pub width: usize,
    /// Frame height in pixels.
    pub height: usize,
    /// Whether `pixels` are BGRA (`true`) or RGBA (`false`).
    pub is_bgra: bool,
    /// Forces a full-frame keyframe encode regardless of dirty tiles.
    pub force_full: bool,
}

impl DirtyTileEncoder {
    /// Creates a new dirty-tile encoder initialized with JPEG `quality` (`25..=95`).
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
            qt_y_recip: [quant_recip(16); 64],
            qt_c_recip: [quant_recip(16); 64],
            qt_y_u8: [16; 64],
            qt_c_u8: [16; 64],
            tile_buf: Vec::with_capacity(8192),
            dirty_tiles: Vec::new(),
            last_tile_bytes: 0,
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
        for (i, (&base_y, &base_c)) in BASE_LUMA_QT.iter().zip(BASE_CHROMA_QT.iter()).enumerate() {
            let yv = ((i32::from(base_y) * scale + 50) / 100).clamp(1, 255);
            let cv = ((i32::from(base_c) * scale + 50) / 100).clamp(1, 255);
            if let Some(s) = self.qt_y.get_mut(i) {
                *s = yv;
            }
            if let Some(s) = self.qt_c.get_mut(i) {
                *s = cv;
            }
            if let Some(s) = self.qt_y_recip.get_mut(i) {
                *s = quant_recip(yv);
            }
            if let Some(s) = self.qt_c_recip.get_mut(i) {
                *s = quant_recip(cv);
            }
            if let Some(s) = self.qt_y_u8.get_mut(i) {
                *s = yv as u8;
            }
            if let Some(s) = self.qt_c_u8.get_mut(i) {
                *s = cv as u8;
            }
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
        let mut out = Vec::new();
        let (is_full, count) = self.encode_frame_into(
            TileFrame {
                pixels,
                stride,
                width,
                height,
                is_bgra,
                force_full,
            },
            &mut out,
        )?;
        Some((out, is_full, count))
    }

    /// Encodes an RGBA8 or BGRA8 frame into `out`, reusing its allocation across frames.
    /// Returns `(is_full_keyframe, dirty_tile_count)`.
    pub fn encode_frame_into(
        &mut self,
        frame: TileFrame<'_>,
        out: &mut Vec<u8>,
    ) -> Option<(bool, usize)> {
        let TileFrame {
            pixels,
            stride,
            width,
            height,
            is_bgra,
            force_full,
        } = frame;
        out.clear();
        let min_stride = width.checked_mul(4)?;
        let min_len = stride.checked_mul(height)?;
        if width == 0
            || height == 0
            || width > u16::MAX as usize
            || height > u16::MAX as usize
            || stride < min_stride
            || pixels.len() < min_len
        {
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

        self.dirty_tiles.clear();
        let total_tiles = cols * rows;
        if self.dirty_tiles.capacity() < total_tiles {
            self.dirty_tiles
                .reserve(total_tiles - self.dirty_tiles.len());
        }
        for ty in 0..rows {
            let y0 = ty * TILE_SIZE;
            let th = (height - y0).min(TILE_SIZE);
            for tx in 0..cols {
                let x0 = tx * TILE_SIZE;
                let tw = (width - x0).min(TILE_SIZE);
                let h = hash_tile(pixels, stride, x0, y0, tw, th);
                let idx = ty * cols + tx;
                if let Some(prev) = self.prev_hashes.get_mut(idx)
                    && (full || intra_row == Some(ty) || *prev != h)
                {
                    *prev = h;
                    self.dirty_tiles.push((tx, ty));
                }
            }
        }

        if self.dirty_tiles.is_empty() {
            return Some((false, 0));
        }

        let is_full_frame = should_send_full_frame(full, self.dirty_tiles.len(), total_tiles);

        // Coalesce into a single full-frame JPEG when most tiles changed (avoids repeating
        // ~600 B of DQT/DHT headers and hundreds of `createImageBitmap` calls per frame).
        if is_full_frame && self.dirty_tiles.len() > 1 {
            self.encode_tile_jpeg(TileRegion {
                pixels,
                stride,
                x0: 0,
                y0: 0,
                tw: width,
                th: height,
                is_bgra,
            })?;
            out.reserve(self.tile_buf.len() + 16);
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&u16::try_from(width).ok()?.to_le_bytes());
            out.extend_from_slice(&u16::try_from(height).ok()?.to_le_bytes());
            out.extend_from_slice(&u32::try_from(self.tile_buf.len()).ok()?.to_le_bytes());
            out.extend_from_slice(&self.tile_buf);
            return Some((true, 1));
        }

        // Payload layout: [tile_count:u16] followed by repeated [x:u16][y:u16][w:u16][h:u16][len:u32][jpeg...]
        let dirty_len = self.dirty_tiles.len();
        out.reserve(tile_output_reserve(
            dirty_len,
            self.last_tile_bytes,
            out.capacity(),
        ));
        out.extend_from_slice(&u16::try_from(dirty_len).ok()?.to_le_bytes());
        for i in 0..dirty_len {
            let Some(&(tx, ty)) = self.dirty_tiles.get(i) else {
                continue;
            };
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
            })?;
            out.extend_from_slice(&u16::try_from(x0).ok()?.to_le_bytes());
            out.extend_from_slice(&u16::try_from(y0).ok()?.to_le_bytes());
            out.extend_from_slice(&u16::try_from(tw).ok()?.to_le_bytes());
            out.extend_from_slice(&u16::try_from(th).ok()?.to_le_bytes());
            out.extend_from_slice(&u32::try_from(self.tile_buf.len()).ok()?.to_le_bytes());
            out.extend_from_slice(&self.tile_buf);
        }
        self.last_tile_bytes = out.len();
        Some((is_full_frame, dirty_len))
    }

    /// Encodes a rectangular tile `(x0, y0, tw, th)` into a self-contained Baseline 4:2:0 JPEG.
    fn encode_tile_jpeg(&mut self, tile: TileRegion<'_>) -> Option<()> {
        let sof_w = u16::try_from(tile.tw).ok()?;
        let sof_h = u16::try_from(tile.th).ok()?;
        self.tile_buf.clear();
        // SOI
        self.tile_buf.extend_from_slice(&[0xFF, 0xD8]);
        // DQT (luma id=0, chroma id=1)
        write_dqt(&mut self.tile_buf, 0, &self.qt_y_u8);
        write_dqt(&mut self.tile_buf, 1, &self.qt_c_u8);
        // SOF0 (Baseline DCT, 8-bit, 3 components: Y 2x2, Cb 1x1, Cr 1x1)
        write_sof0(&mut self.tile_buf, sof_w, sof_h);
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
                        &self.qt_y_recip,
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
                    &self.qt_c_recip,
                    &mut prev_dc[1],
                    &DC_CHROMA_CODES,
                    &AC_CHROMA_CODES,
                    &mut bw,
                );
                fdct_8x8(&mut cr_block);
                encode_block(
                    &cr_block,
                    &self.qt_c,
                    &self.qt_c_recip,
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
        Some(())
    }
}

/// Fast non-zero 4-way FNV-1a tile hash sampling 32-byte blocks (plus trailing 8-byte pairs
/// and 4-byte odd pixel) to break the scalar dependency chain across 64-pixel tile rows.
fn hash_tile(pixels: &[u8], stride: usize, x0: usize, y0: usize, tw: usize, th: usize) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h0 = FNV_OFFSET;
    let mut h1 = FNV_OFFSET ^ 0x9e37_79b9_7f4a_7c15;
    let mut h2 = FNV_OFFSET ^ 0xbf58_476d_1ce4_e5b9;
    let mut h3 = FNV_OFFSET ^ 0x94d0_49bb_1331_11eb;
    for dy in 0..th {
        let row_start = (y0 + dy) * stride + x0 * 4;
        let Some(row) = pixels.get(row_start..row_start + tw * 4) else {
            break;
        };
        let (blocks, rem) = row.as_chunks::<32>();
        for blk in blocks {
            let (lanes, _) = blk.as_chunks::<8>();
            if let [l0, l1, l2, l3] = lanes {
                h0 = (h0 ^ u64::from_ne_bytes(*l0)).wrapping_mul(FNV_PRIME);
                h1 = (h1 ^ u64::from_ne_bytes(*l1)).wrapping_mul(FNV_PRIME);
                h2 = (h2 ^ u64::from_ne_bytes(*l2)).wrapping_mul(FNV_PRIME);
                h3 = (h3 ^ u64::from_ne_bytes(*l3)).wrapping_mul(FNV_PRIME);
            }
        }
        let (pairs, tail_bytes) = rem.as_chunks::<8>();
        for chunk in pairs {
            h0 = (h0 ^ u64::from_ne_bytes(*chunk)).wrapping_mul(FNV_PRIME);
        }
        if let Ok(tail) = <[u8; 4]>::try_from(tail_bytes) {
            h1 = (h1 ^ u64::from(u32::from_ne_bytes(tail))).wrapping_mul(FNV_PRIME);
        }
    }
    let mut h = h0;
    h = (h ^ h1).wrapping_mul(FNV_PRIME);
    h = (h ^ h2).wrapping_mul(FNV_PRIME);
    h = (h ^ h3).wrapping_mul(FNV_PRIME);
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

#[inline]
fn sample_row8_420<const BGRA: bool>(
    row32: &[u8],
    y_out: &mut [i32; 8],
    cb_out: &mut [i32],
    cr_out: &mut [i32],
) {
    let (px_pairs, _) = row32.as_chunks::<8>();
    for (((px2, [y0, y1]), cb_s), cr_s) in px_pairs
        .iter()
        .zip(y_out.as_chunks_mut::<2>().0.iter_mut())
        .zip(cb_out.iter_mut())
        .zip(cr_out.iter_mut())
    {
        let [p0, p1, p2, _, p4, p5, p6, _] = *px2;
        let (r0, g0, b0) = if BGRA {
            (i32::from(p2), i32::from(p1), i32::from(p0))
        } else {
            (i32::from(p0), i32::from(p1), i32::from(p2))
        };
        let (r1, g1, b1) = if BGRA {
            (i32::from(p6), i32::from(p5), i32::from(p4))
        } else {
            (i32::from(p4), i32::from(p5), i32::from(p6))
        };
        // ITU-R BT.601 full-range JFIF RGB -> YCbCr shifted to [-128, 127].
        *y0 = ((19_595 * r0 + 38_470 * g0 + 7_471 * b0 + 32_768) >> 16) - 128;
        *y1 = ((19_595 * r1 + 38_470 * g1 + 7_471 * b1 + 32_768) >> 16) - 128;
        let cb0 = (-11_056 * r0 - 21_712 * g0 + 32_768 * b0 + 32_768) >> 16;
        let cb1 = (-11_056 * r1 - 21_712 * g1 + 32_768 * b1 + 32_768) >> 16;
        let cr0 = (32_768 * r0 - 27_440 * g0 - 5_328 * b0 + 32_768) >> 16;
        let cr1 = (32_768 * r1 - 27_440 * g1 - 5_328 * b1 + 32_768) >> 16;
        *cb_s += cb0 + cb1;
        *cr_s += cr0 + cr1;
    }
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
    let [y_tl, y_tr, y_bl, y_br] = y_mcu;
    let (cb_top, cb_bot) = cb_sum.split_at_mut(32);
    let (cr_top, cr_bot) = cr_sum.split_at_mut(32);
    let row_base = base_y * stride + base_x * 4;
    let halves = [
        (0usize, y_tl, y_tr, cb_top, cr_top),
        (8usize, y_bl, y_br, cb_bot, cr_bot),
    ];
    for (y_off, y_left, y_right, cb_half, cr_half) in halves {
        let mut cb_rows = cb_half.as_chunks_mut::<8>().0.iter_mut();
        let mut cr_rows = cr_half.as_chunks_mut::<8>().0.iter_mut();
        let mut yl_rows = y_left.as_chunks_mut::<8>().0.iter_mut();
        let mut yr_rows = y_right.as_chunks_mut::<8>().0.iter_mut();
        for pair in 0..4 {
            let (Some(cb_row), Some(cr_row)) = (cb_rows.next(), cr_rows.next()) else {
                break;
            };
            for sub in 0..2 {
                let dy = y_off + pair * 2 + sub;
                let off = row_base + dy * stride;
                let Some(row_slice) = pixels.get(off..off + 64) else {
                    return;
                };
                let (Some(yl_row), Some(yr_row)) = (yl_rows.next(), yr_rows.next()) else {
                    return;
                };
                let (left_px, right_px) = row_slice.split_at(32);
                let (cb_l, cb_r) = cb_row.split_at_mut(4);
                let (cr_l, cr_r) = cr_row.split_at_mut(4);
                sample_row8_420::<BGRA>(left_px, yl_row, cb_l, cr_l);
                sample_row8_420::<BGRA>(right_px, yr_row, cb_r, cr_r);
            }
        }
    }
    for ((cb_out, cr_out), (&cb_s, &cr_s)) in cb_block
        .iter_mut()
        .zip(cr_block.iter_mut())
        .zip(cb_sum.iter().zip(cr_sum.iter()))
    {
        *cb_out = cb_s >> 2;
        *cr_out = cr_s >> 2;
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
            let Some(&[p0, p1, p2, ..]) = pixels.get(off..off + 3) else {
                return;
            };
            let (r, g, b) = if is_bgra {
                (i32::from(p2), i32::from(p1), i32::from(p0))
            } else {
                (i32::from(p0), i32::from(p1), i32::from(p2))
            };
            // ITU-R BT.601 full-range JFIF RGB -> YCbCr shifted to [-128, 127].
            let y = ((19_595 * r + 38_470 * g + 7_471 * b + 32_768) >> 16) - 128;
            let cb = (-11_056 * r - 21_712 * g + 32_768 * b + 32_768) >> 16;
            let cr = (32_768 * r - 27_440 * g - 5_328 * b + 32_768) >> 16;

            let bx = dx >> 3;
            let lx = dx & 7;
            if let Some(slot) = y_mcu
                .get_mut(by * 2 + bx)
                .and_then(|blk| blk.get_mut(ly * 8 + lx))
            {
                *slot = y;
            }
            let cidx = cy * 8 + (dx >> 1);
            if let Some(slot) = cb_sum.get_mut(cidx) {
                *slot += cb;
            }
            if let Some(slot) = cr_sum.get_mut(cidx) {
                *slot += cr;
            }
        }
    }
    for ((cb_out, cr_out), (&cb_s, &cr_s)) in cb_block
        .iter_mut()
        .zip(cr_block.iter_mut())
        .zip(cb_sum.iter().zip(cr_sum.iter()))
    {
        *cb_out = cb_s >> 2;
        *cr_out = cr_s >> 2;
    }
}

const FDCT_CONST_BITS: u32 = 13;
const FDCT_PASS1_BITS: u32 = 2;
const FDCT_PASS1_SHIFT: u32 = FDCT_CONST_BITS - FDCT_PASS1_BITS;
const FDCT_PASS2_DC_SHIFT: u32 = FDCT_PASS1_BITS + 3;
const FDCT_PASS2_AC_SHIFT: u32 = FDCT_CONST_BITS + FDCT_PASS1_BITS + 3;

#[inline]
const fn descale(x: i32, shift: u32) -> i32 {
    (x + (1 << (shift - 1))) >> shift
}

/// 1D Loeffler 8-point Forward DCT using pure 13-bit fixed-point `i32` arithmetic.
///
/// With `PASS1 = true`, outputs are scaled by `2^(FDCT_PASS1_BITS) * 2 * sqrt(2)`.
/// With `PASS1 = false`, outputs are descaled by `8 * 2^(FDCT_PASS1_BITS)` so the
/// separable 2D transform yields exact JPEG-normalized orthonormal coefficients.
#[inline]
fn loeffler_1d<const PASS1: bool>(x: [i32; 8]) -> [i32; 8] {
    // IJG/Loeffler 13-bit fixed-point cosine constants: round(c * 2^13).
    const K_0_298: i32 = 2_446;
    const K_0_390: i32 = 3_196;
    let [x0, x1, x2, x3, x4, x5, x6, x7] = x;

    let t0 = x0 + x7;
    let t7 = x0 - x7;
    let t1 = x1 + x6;
    let t6 = x1 - x6;
    let t2 = x2 + x5;
    let t5 = x2 - x5;
    let t3 = x3 + x4;
    let t4 = x3 - x4;

    // Even part (4 points).
    let t10 = t0 + t3;
    let t13 = t0 - t3;
    let t11 = t1 + t2;
    let t12 = t1 - t2;

    let (y0, y4) = if PASS1 {
        (
            (t10 + t11) << FDCT_PASS1_BITS,
            (t10 - t11) << FDCT_PASS1_BITS,
        )
    } else {
        (
            descale(t10 + t11, FDCT_PASS2_DC_SHIFT),
            descale(t10 - t11, FDCT_PASS2_DC_SHIFT),
        )
    };
    let ac_shift = if PASS1 {
        FDCT_PASS1_SHIFT
    } else {
        FDCT_PASS2_AC_SHIFT
    };

    let z_even = (t12 + t13) * 4_433;
    let y2 = descale(z_even + t13 * 6_270, ac_shift);
    let y6 = descale(z_even - t12 * 15_137, ac_shift);

    // Odd part (4 points).
    let z1 = t4 + t7;
    let z2 = t5 + t6;
    let z3 = t4 + t6;
    let z4 = t5 + t7;
    let z5 = (z3 + z4) * 9_633;

    let z1m = z1 * 7_373;
    let z2m = z2 * 20_995;
    let z3m = z5 - z3 * 16_069;
    let z4m = z5 - z4 * K_0_390;

    let y7 = descale(t4 * K_0_298 - z1m + z3m, ac_shift);
    let y5 = descale(t5 * 16_819 - z2m + z4m, ac_shift);
    let y3 = descale(t6 * 25_172 - z2m + z3m, ac_shift);
    let y1 = descale(t7 * 12_299 - z1m + z4m, ac_shift);

    [y0, y1, y2, y3, y4, y5, y6, y7]
}

/// Fast separable 8x8 fixed-point integer Forward DCT (Loeffler algorithm, exact JPEG normalization).
fn fdct_8x8(block: &mut [i32; 64]) {
    let mut tmp = [0i32; 64];
    // Horizontal 1D DCT
    for (row_in, row_out) in block
        .as_chunks::<8>()
        .0
        .iter()
        .zip(tmp.as_chunks_mut::<8>().0.iter_mut())
    {
        *row_out = loeffler_1d::<true>(*row_in);
    }
    // Vertical 1D DCT
    let [tr0, tr1, tr2, tr3, tr4, tr5, tr6, tr7] = tmp.as_chunks::<8>().0 else {
        return;
    };
    let [br0, br1, br2, br3, br4, br5, br6, br7] = block.as_chunks_mut::<8>().0 else {
        return;
    };
    let in_cols = tr0
        .iter()
        .zip(tr1)
        .zip(tr2)
        .zip(tr3)
        .zip(tr4)
        .zip(tr5)
        .zip(tr6)
        .zip(tr7);
    let out_cols = br0
        .iter_mut()
        .zip(br1)
        .zip(br2)
        .zip(br3)
        .zip(br4)
        .zip(br5)
        .zip(br6)
        .zip(br7);
    for (
        (((((((&x0, &x1), &x2), &x3), &x4), &x5), &x6), &x7),
        (((((((y0, y1), y2), y3), y4), y5), y6), y7),
    ) in in_cols.zip(out_cols)
    {
        let [o0, o1, o2, o3, o4, o5, o6, o7] =
            loeffler_1d::<false>([x0, x1, x2, x3, x4, x5, x6, x7]);
        *y0 = o0;
        *y1 = o1;
        *y2 = o2;
        *y3 = o3;
        *y4 = o4;
        *y5 = o5;
        *y6 = o6;
        *y7 = o7;
    }
}

#[inline]
const fn quant_recip(q: i32) -> u64 {
    let qu = q as u64;
    (1u64 << 32).div_ceil(qu)
}

#[inline]
fn quant_coeff(v: i32, q: i32, recip: u64) -> i32 {
    let half = (q >> 1) as u64;
    let mag = ((v.unsigned_abs() as u64 + half) * recip) >> 32;
    if v >= 0 { mag as i32 } else { -(mag as i32) }
}

fn encode_block(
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
    let dc = zz[0];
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
                    let (c, l) = ac_table[0xF0];
                    bw.put_bits(u32::from(c), l);
                    run = 0;
                }
            } else {
                // Baseline Annex K AC Huffman tables define categories 1..=10 (magnitudes <= 1023).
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

#[expect(
    clippy::indexing_slicing,
    reason = "compile-time const Huffman table init; slice::get/get_mut are not stable in const fn"
)]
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

#[expect(
    clippy::indexing_slicing,
    reason = "compile-time const DHT table init; slice::get/get_mut are not stable in const fn"
)]
const fn copy_bytes_const(dst: &mut [u8], pos: &mut usize, src: &[u8]) {
    let mut i = 0;
    while i < src.len() {
        if *pos < dst.len() {
            dst[*pos] = src[i];
        }
        *pos += 1;
        i += 1;
    }
}

const fn build_dht_block() -> [u8; 420] {
    let mut buf = [0u8; 420];
    let len: u16 = 418;
    buf[0] = 0xFF;
    buf[1] = 0xC4;
    buf[2] = (len >> 8) as u8;
    buf[3] = (len & 0xFF) as u8;
    let mut p = 4;
    // DC Luma (0x00)
    copy_bytes_const(&mut buf, &mut p, &[0x00]);
    copy_bytes_const(&mut buf, &mut p, &DC_LUMA_BITS);
    copy_bytes_const(&mut buf, &mut p, &DC_LUMA_VALS);
    // AC Luma (0x10)
    copy_bytes_const(&mut buf, &mut p, &[0x10]);
    copy_bytes_const(&mut buf, &mut p, &AC_LUMA_BITS);
    copy_bytes_const(&mut buf, &mut p, &AC_LUMA_VALS);
    // DC Chroma (0x01)
    copy_bytes_const(&mut buf, &mut p, &[0x01]);
    copy_bytes_const(&mut buf, &mut p, &DC_CHROMA_BITS);
    copy_bytes_const(&mut buf, &mut p, &DC_CHROMA_VALS);
    // AC Chroma (0x11)
    copy_bytes_const(&mut buf, &mut p, &[0x11]);
    copy_bytes_const(&mut buf, &mut p, &AC_CHROMA_BITS);
    copy_bytes_const(&mut buf, &mut p, &AC_CHROMA_VALS);
    buf
}

#[cfg(test)]
#[path = "jpeg_tiles_tests.rs"]
mod tests;
