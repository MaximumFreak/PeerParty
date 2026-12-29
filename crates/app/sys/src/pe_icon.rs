//! Pure-Rust PE (`.exe`) icon extractor for Linux/Unix: reads `RT_GROUP_ICON` and
//! `RT_ICON` resources directly from Windows PE32 / PE32+ executables using seek-based I/O
//! (so multi-hundred-megabyte game binaries are never loaded into memory), decodes
//! embedded PNG or DIB (1/4/8/24/32-bpp + AND mask) icons, and returns RGBA pixels.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use super::Rgba;

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Safety caps so malformed or hostile executables cannot exhaust memory or CPU.
const MAX_SECTIONS: usize = 256;
const MAX_DIR_ENTRIES: usize = 4096;
const MAX_GROUP_ENTRIES: usize = 256;
const MAX_ICON_BYTES: usize = 16 * 1024 * 1024;
const MAX_ICON_DIM: u32 = 1024;

#[derive(Clone, Copy)]
struct Section {
    va: u32,
    virtual_size: u32,
    raw_ptr: u32,
    raw_size: u32,
}

#[derive(Clone, Copy)]
struct DataEntry {
    rva: u32,
    size: u32,
}

#[derive(Clone, Copy)]
struct GroupIconEntry {
    width: u32,
    height: u32,
    bit_count: u16,
    bytes_in_res: u32,
    id: u16,
}

/// Extracts the primary icon from a Windows PE executable, preferring the entry closest
/// to `size` pixels (and downscaling larger icons to fit within `size x size`).
pub fn extract_exe_icon(exe: &Path, size: i32) -> Option<Rgba> {
    if size <= 0 {
        return None;
    }
    let mut file = File::open(exe).ok()?;
    extract_from_reader(&mut file, size as u32)
}

fn extract_from_reader<R: Read + Seek>(r: &mut R, target_size: u32) -> Option<Rgba> {
    let file_len = r.seek(SeekFrom::End(0)).ok()?;
    let (rsrc_rva, sections) = parse_pe_resource_table(r, file_len)?;

    let root_entries = read_dir_entries(r, file_len, &sections, rsrc_rva, 0)?;
    let group_dir = find_id_subdir(&root_entries, RT_GROUP_ICON)?;
    let icon_dir = find_id_subdir(&root_entries, RT_ICON)?;

    // Level 2 under RT_GROUP_ICON: Windows PrivateExtractIconsW(..., 0, ...) uses the
    // first group; fall back to subsequent groups only if decoding fails.
    let group_nodes = read_dir_entries(r, file_len, &sections, rsrc_rva, group_dir)?;
    let icon_nodes = read_dir_entries(r, file_len, &sections, rsrc_rva, icon_dir)?;

    for &(_, group_off) in group_nodes.iter().take(8) {
        let Some(group_data) = first_leaf_data(r, file_len, &sections, rsrc_rva, group_off) else {
            continue;
        };
        let Some(group_bytes) = read_rva_bytes(
            r,
            file_len,
            &sections,
            group_data.rva,
            group_data.size,
            64 * 1024,
        ) else {
            continue;
        };
        let Some(mut entries) = parse_group_icon_dir(&group_bytes) else {
            continue;
        };
        entries.sort_by_key(|a| icon_rank(a, target_size));

        for entry in entries {
            let Some(icon_off) = find_id_entry(&icon_nodes, u32::from(entry.id)) else {
                continue;
            };
            let Some(icon_data) = first_leaf_data(r, file_len, &sections, rsrc_rva, icon_off)
            else {
                continue;
            };
            let Some(blob) = read_rva_bytes(
                r,
                file_len,
                &sections,
                icon_data.rva,
                icon_data.size,
                MAX_ICON_BYTES,
            ) else {
                continue;
            };
            if let Some(rgba) = decode_icon_blob(&blob, target_size) {
                return Some(rgba);
            }
        }
    }
    None
}

fn u16_le(b: &[u8], off: usize) -> Option<u16> {
    let s: [u8; 2] = b.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(s))
}

fn u32_le(b: &[u8], off: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

fn i32_le(b: &[u8], off: usize) -> Option<i32> {
    let s: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
    Some(i32::from_le_bytes(s))
}

fn read_exact_at<R: Read + Seek>(
    r: &mut R,
    file_len: u64,
    off: u64,
    len: usize,
) -> Option<Vec<u8>> {
    let end = off.checked_add(len as u64)?;
    if end > file_len {
        return None;
    }
    r.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_array_at<const N: usize, R: Read + Seek>(
    r: &mut R,
    file_len: u64,
    off: u64,
) -> Option<[u8; N]> {
    let end = off.checked_add(N as u64)?;
    if end > file_len {
        return None;
    }
    r.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = [0u8; N];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Reads the PE header, resource directory RVA, and section table.
fn parse_pe_resource_table<R: Read + Seek>(
    r: &mut R,
    file_len: u64,
) -> Option<(u32, Vec<Section>)> {
    let dos = read_array_at::<64, _>(r, file_len, 0)?;
    if &dos[0..2] != b"MZ" {
        return None;
    }
    let pe_off = u64::from(u32_le(&dos, 0x3c)?);
    let coff = read_array_at::<24, _>(r, file_len, pe_off)?;
    if &coff[0..4] != b"PE\0\0" {
        return None;
    }
    let num_sections = usize::from(u16_le(&coff, 6)?).min(MAX_SECTIONS);
    let opt_size = usize::from(u16_le(&coff, 20)?);
    if num_sections == 0 || !(112..=4096).contains(&opt_size) {
        return None;
    }

    let opt = read_exact_at(r, file_len, pe_off.checked_add(24)?, opt_size)?;
    let magic = u16_le(&opt, 0)?;
    let (num_dd_off, dd_off) = match magic {
        0x10b => (92usize, 96usize),   // PE32
        0x20b => (108usize, 112usize), // PE32+
        _ => return None,
    };
    let num_dd = u32_le(&opt, num_dd_off)?;
    if num_dd <= 2 || opt.len() < dd_off + 24 {
        return None;
    }
    let rsrc_rva = u32_le(&opt, dd_off + 16)?;
    let rsrc_size = u32_le(&opt, dd_off + 20)?;
    if rsrc_rva == 0 || rsrc_size == 0 {
        return None;
    }

    let sec_off = pe_off.checked_add(24)?.checked_add(opt_size as u64)?;
    let sec_bytes = read_exact_at(r, file_len, sec_off, num_sections.checked_mul(40)?)?;
    let mut sections = Vec::with_capacity(num_sections);
    for chunk in sec_bytes.as_chunks::<40>().0 {
        sections.push(Section {
            virtual_size: u32_le(chunk, 8)?,
            va: u32_le(chunk, 12)?,
            raw_size: u32_le(chunk, 16)?,
            raw_ptr: u32_le(chunk, 20)?,
        });
    }
    Some((rsrc_rva, sections))
}

fn rva_to_offset(sections: &[Section], rva: u32) -> Option<(u64, usize)> {
    for s in sections {
        let span = s.virtual_size.max(s.raw_size);
        if rva >= s.va && rva < s.va.saturating_add(span) {
            let delta = rva - s.va;
            if delta < s.raw_size {
                let off = u64::from(s.raw_ptr).checked_add(u64::from(delta))?;
                let avail = (s.raw_size - delta) as usize;
                return Some((off, avail));
            }
        }
    }
    None
}

fn read_rva_bytes<R: Read + Seek>(
    r: &mut R,
    file_len: u64,
    sections: &[Section],
    rva: u32,
    size: u32,
    max_len: usize,
) -> Option<Vec<u8>> {
    let want = usize::try_from(size).ok()?;
    if want == 0 || want > max_len {
        return None;
    }
    let (off, avail) = rva_to_offset(sections, rva)?;
    if want > avail {
        return None;
    }
    read_exact_at(r, file_len, off, want)
}

fn read_rva_array<const N: usize, R: Read + Seek>(
    r: &mut R,
    file_len: u64,
    sections: &[Section],
    rva: u32,
) -> Option<[u8; N]> {
    let (off, avail) = rva_to_offset(sections, rva)?;
    if N > avail {
        return None;
    }
    read_array_at::<N, _>(r, file_len, off)
}

/// Reads an `IMAGE_RESOURCE_DIRECTORY` at `rsrc_rva + dir_rel` and returns its
/// `(NameOrId, OffsetToData)` entries.
fn read_dir_entries<R: Read + Seek>(
    r: &mut R,
    file_len: u64,
    sections: &[Section],
    rsrc_rva: u32,
    dir_rel: u32,
) -> Option<Vec<(u32, u32)>> {
    let dir_rva = rsrc_rva.checked_add(dir_rel)?;
    let hdr = read_rva_array::<16, _>(r, file_len, sections, dir_rva)?;
    let named = usize::from(u16_le(&hdr, 12)?);
    let ids = usize::from(u16_le(&hdr, 14)?);
    let total = named.checked_add(ids)?.min(MAX_DIR_ENTRIES);
    if total == 0 {
        return Some(Vec::new());
    }
    let list_bytes = read_rva_bytes(
        r,
        file_len,
        sections,
        dir_rva.checked_add(16)?,
        (total * 8) as u32,
        MAX_DIR_ENTRIES * 8,
    )?;
    let mut out = Vec::with_capacity(total);
    for c in list_bytes.as_chunks::<8>().0 {
        out.push((u32_le(c, 0)?, u32_le(c, 4)?));
    }
    Some(out)
}

/// Finds a subdirectory entry matching integer `id` (high bit clear on NameOrId, high bit
/// set on OffsetToData) and returns its offset relative to `rsrc_rva`.
fn find_id_subdir(entries: &[(u32, u32)], id: u32) -> Option<u32> {
    entries.iter().find_map(|&(name_or_id, off)| {
        ((name_or_id & 0x8000_0000) == 0 && name_or_id == id && (off & 0x8000_0000) != 0)
            .then_some(off & 0x7fff_ffff)
    })
}

/// Finds an integer-ID entry and returns its raw `OffsetToData` (preserving bit 31 so
/// `first_leaf_data` knows whether it points to a language subdirectory or a leaf).
fn find_id_entry(entries: &[(u32, u32)], id: u32) -> Option<u32> {
    entries.iter().find_map(|&(name_or_id, off)| {
        ((name_or_id & 0x8000_0000) == 0 && name_or_id == id).then_some(off)
    })
}

/// Resolves a Level 2 entry (either directly a data leaf or a Level 3 language directory)
/// to its first `IMAGE_RESOURCE_DATA_ENTRY`.
fn first_leaf_data<R: Read + Seek>(
    r: &mut R,
    file_len: u64,
    sections: &[Section],
    rsrc_rva: u32,
    level2_off: u32,
) -> Option<DataEntry> {
    let data_rel = if (level2_off & 0x8000_0000) != 0 {
        let lang_entries =
            read_dir_entries(r, file_len, sections, rsrc_rva, level2_off & 0x7fff_ffff)?;
        lang_entries
            .iter()
            .find_map(|&(_, off)| ((off & 0x8000_0000) == 0).then_some(off))?
    } else {
        level2_off
    };
    let raw = read_rva_array::<16, _>(r, file_len, sections, rsrc_rva.checked_add(data_rel)?)?;
    Some(DataEntry {
        rva: u32_le(&raw, 0)?,
        size: u32_le(&raw, 4)?,
    })
}

/// Parses `GRPICONDIR` + `GRPICONDIRENTRY` (14 bytes per entry).
fn parse_group_icon_dir(data: &[u8]) -> Option<Vec<GroupIconEntry>> {
    if data.len() < 6 {
        return None;
    }
    let reserved = u16_le(data, 0)?;
    let kind = u16_le(data, 2)?;
    let count = usize::from(u16_le(data, 4)?).min(MAX_GROUP_ENTRIES);
    if reserved != 0 || kind != 1 || count == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 6 + i * 14;
        let e = data.get(off..off + 14)?;
        let [w_byte, h_byte, ..] = *e else {
            return None;
        };
        let w = if w_byte == 0 { 256 } else { u32::from(w_byte) };
        let h = if h_byte == 0 { 256 } else { u32::from(h_byte) };
        out.push(GroupIconEntry {
            width: w,
            height: h,
            bit_count: u16_le(e, 6)?,
            bytes_in_res: u32_le(e, 8)?,
            id: u16_le(e, 12)?,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// Lower key is preferred: smallest icon `>= target_size` first, else largest available;
/// ties break by higher bit depth (treating 0 as 32-bit, common for PNG entries) then size.
fn icon_rank(
    e: &GroupIconEntry,
    target_size: u32,
) -> (u8, u32, std::cmp::Reverse<u16>, std::cmp::Reverse<u32>) {
    let dim = e.width.max(e.height);
    let bpp = if e.bit_count == 0 { 32 } else { e.bit_count };
    if dim >= target_size {
        (
            0,
            dim - target_size,
            std::cmp::Reverse(bpp),
            std::cmp::Reverse(e.bytes_in_res),
        )
    } else {
        (
            1,
            target_size - dim,
            std::cmp::Reverse(bpp),
            std::cmp::Reverse(e.bytes_in_res),
        )
    }
}

fn decode_icon_blob(blob: &[u8], target_size: u32) -> Option<Rgba> {
    let mut rgba = if blob.starts_with(PNG_SIG) {
        decode_png(blob)?
    } else {
        decode_dib(blob)?
    };
    if rgba.width == 0 || rgba.height == 0 {
        return None;
    }
    let max_side = target_size.max(1);
    if rgba.width as u32 > max_side || rgba.height as u32 > max_side {
        let img = image::RgbaImage::from_raw(rgba.width as u32, rgba.height as u32, rgba.pixels)?;
        let scaled = image::DynamicImage::ImageRgba8(img)
            .resize(max_side, max_side, image::imageops::FilterType::Lanczos3)
            .into_rgba8();
        rgba = Rgba {
            width: scaled.width() as usize,
            height: scaled.height() as usize,
            pixels: scaled.into_raw(),
        };
    }
    Some(rgba)
}

fn decode_png(blob: &[u8]) -> Option<Rgba> {
    // Check IHDR dimensions before decompressing so a malformed PNG cannot allocate huge buffers.
    if blob.get(12..16) != Some(b"IHDR") {
        return None;
    }
    let w_bytes: [u8; 4] = blob.get(16..20)?.try_into().ok()?;
    let h_bytes: [u8; 4] = blob.get(20..24)?.try_into().ok()?;
    let w = u32::from_be_bytes(w_bytes);
    let h = u32::from_be_bytes(h_bytes);
    if w == 0 || h == 0 || w > MAX_ICON_DIM || h > MAX_ICON_DIM {
        return None;
    }
    let img = image::load_from_memory_with_format(blob, image::ImageFormat::Png).ok()?;
    let rgba = img.to_rgba8();
    Some(Rgba {
        width: rgba.width() as usize,
        height: rgba.height() as usize,
        pixels: rgba.into_raw(),
    })
}

/// Decodes a Windows `RT_ICON` DIB (`BITMAPINFOHEADER` + optional palette + XOR pixels +
/// 1-bpp AND transparency mask).
fn decode_dib(blob: &[u8]) -> Option<Rgba> {
    if blob.len() < 40 {
        return None;
    }
    let bi_size = usize::try_from(u32_le(blob, 0)?).ok()?;
    if bi_size < 40 || bi_size > blob.len() {
        return None;
    }
    let w_raw = i32_le(blob, 4)?;
    let h_raw = i32_le(blob, 8)?;
    let bpp = u16_le(blob, 14)?;
    let compression = u32_le(blob, 16)?;
    let clr_used = u32_le(blob, 32)?;

    if w_raw <= 0 || h_raw == 0 || compression != 0 {
        return None;
    }
    let w = w_raw as u32;
    let top_down = h_raw < 0;
    let h = h_raw.unsigned_abs() / 2;
    if w == 0 || h == 0 || w > MAX_ICON_DIM || h > MAX_ICON_DIM {
        return None;
    }
    if !matches!(bpp, 1 | 4 | 8 | 24 | 32) {
        return None;
    }

    let palette_entries: usize = if bpp <= 8 {
        let default_n = 1usize << bpp;
        if clr_used > 0 {
            (clr_used as usize).min(256)
        } else {
            default_n
        }
    } else {
        (clr_used as usize).min(256)
    };
    let palette_bytes = palette_entries.checked_mul(4)?;
    let xor_off = bi_size.checked_add(palette_bytes)?;
    let palette = blob.get(bi_size..xor_off)?;

    let xor_stride = (w as usize * usize::from(bpp)).div_ceil(32) * 4;
    let xor_bytes = xor_stride.checked_mul(h as usize)?;
    let xor_data = blob.get(xor_off..xor_off.checked_add(xor_bytes)?)?;

    let w_usize = w as usize;
    let h_usize = h as usize;
    let mut pixels = vec![0u8; w_usize.checked_mul(h_usize)?.checked_mul(4)?];

    for y in 0..h_usize {
        let src_y = if top_down { y } else { h_usize - 1 - y };
        let row = xor_data.get(src_y * xor_stride..(src_y + 1) * xor_stride)?;
        for x in 0..w_usize {
            let dst = (y * w_usize + x) * 4;
            let dst_px = pixels.get_mut(dst..dst + 4)?;
            match bpp {
                32 => {
                    let s = x * 4;
                    let [b, g, r, a] = *row.get(s..s + 4)? else {
                        return None;
                    };
                    dst_px.copy_from_slice(&[r, g, b, a]);
                }
                24 => {
                    let s = x * 3;
                    let [b, g, r] = *row.get(s..s + 3)? else {
                        return None;
                    };
                    dst_px.copy_from_slice(&[r, g, b, 255]);
                }
                8 | 4 | 1 => {
                    let idx = match bpp {
                        8 => usize::from(*row.get(x)?),
                        4 => {
                            let byte = *row.get(x / 2)?;
                            usize::from(if x % 2 == 0 { byte >> 4 } else { byte & 0x0f })
                        }
                        _ => usize::from((*row.get(x / 8)? >> (7 - (x % 8))) & 1),
                    };
                    if let Some(&[b, g, r, _]) = palette.get(idx * 4..idx * 4 + 4) {
                        dst_px.copy_from_slice(&[r, g, b, 255]);
                    }
                }
                _ => return None,
            }
        }
    }

    // Old 32-bpp icons carry all-zero alpha and rely on the 1-bpp AND mask, just like
    // `< 32-bpp` icons always do.
    let needs_mask = bpp < 32 || pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
    if needs_mask {
        let mask_off = xor_off + xor_bytes;
        let mask_stride = w_usize.div_ceil(32) * 4;
        let mask_bytes = mask_stride.checked_mul(h_usize)?;
        if let Some(mask) = blob.get(mask_off..mask_off.checked_add(mask_bytes)?) {
            for y in 0..h_usize {
                let src_y = if top_down { y } else { h_usize - 1 - y };
                let row = mask.get(src_y * mask_stride..(src_y + 1) * mask_stride)?;
                for x in 0..w_usize {
                    let transparent = ((row.get(x / 8)? >> (7 - (x % 8))) & 1) != 0;
                    let dst = (y * w_usize + x) * 4;
                    if let Some(alpha) = pixels.get_mut(dst + 3) {
                        *alpha = if transparent { 0 } else { 255 };
                    }
                }
            }
        } else if bpp == 32 {
            // No AND mask present and all alpha bytes were zero: make opaque.
            for p in pixels.as_chunks_mut::<4>().0 {
                p[3] = 255;
            }
        }
    }

    Some(Rgba {
        width: w_usize,
        height: h_usize,
        pixels,
    })
}

/// Exercises the in-memory PE icon extractor on arbitrary bytes (for fuzz testing).
#[doc(hidden)]
pub fn fuzz_pe_icon(data: &[u8]) {
    let _ = extract_from_reader(&mut std::io::Cursor::new(data), 128);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Builds a minimal synthetic PE32 or PE32+ executable with a `.rsrc` section holding
    /// one `RT_GROUP_ICON` and the given `(id, width, height, bpp, blob)` `RT_ICON` entries.
    fn build_test_pe(pe64: bool, icons: &[(u16, u8, u8, u16, Vec<u8>)]) -> Vec<u8> {
        let rsrc_rva: u32 = 0x2000;
        let rsrc_raw: u32 = 0x200;

        // Build GRPICONDIR
        let mut group = Vec::new();
        group.extend_from_slice(&0u16.to_le_bytes()); // reserved
        group.extend_from_slice(&1u16.to_le_bytes()); // type = icon
        group.extend_from_slice(&(icons.len() as u16).to_le_bytes());
        for (id, w, h, bpp, blob) in icons {
            group.push(*w);
            group.push(*h);
            group.push(0); // color count
            group.push(0); // reserved
            group.extend_from_slice(&1u16.to_le_bytes()); // planes
            group.extend_from_slice(&bpp.to_le_bytes());
            group.extend_from_slice(&(blob.len() as u32).to_le_bytes());
            group.extend_from_slice(&id.to_le_bytes());
        }

        // Lay out `.rsrc` directory tree:
        //   root dir (16 + 2*8 = 32)
        //   type RT_ICON dir (16 + n*8)
        //   type RT_GROUP_ICON dir (16 + 1*8 = 24)
        //   n language dirs for RT_ICON (each 16 + 8 = 24)
        //   1 language dir for RT_GROUP_ICON (24)
        //   n data entries for RT_ICON (each 16)
        //   1 data entry for RT_GROUP_ICON (16)
        //   raw payloads (group, then each icon)
        let n = icons.len();
        let root_off = 0usize;
        let icon_type_off = root_off + 32;
        let group_type_off = icon_type_off + 16 + n * 8;
        let icon_lang_base = group_type_off + 24;
        let group_lang_off = icon_lang_base + n * 24;
        let icon_data_base = group_lang_off + 24;
        let group_data_off = icon_data_base + n * 16;
        let payload_base = group_data_off + 16;

        let mut rsrc = vec![0u8; payload_base];

        let put_dir = |buf: &mut [u8], off: usize, entries: &[(u32, u32)]| {
            buf[off + 12..off + 14].copy_from_slice(&0u16.to_le_bytes());
            buf[off + 14..off + 16].copy_from_slice(&(entries.len() as u16).to_le_bytes());
            for (i, &(k, v)) in entries.iter().enumerate() {
                let e = off + 16 + i * 8;
                buf[e..e + 4].copy_from_slice(&k.to_le_bytes());
                buf[e + 4..e + 8].copy_from_slice(&v.to_le_bytes());
            }
        };

        put_dir(
            &mut rsrc,
            root_off,
            &[
                (RT_ICON, 0x8000_0000 | icon_type_off as u32),
                (RT_GROUP_ICON, 0x8000_0000 | group_type_off as u32),
            ],
        );

        let icon_entries: Vec<(u32, u32)> = icons
            .iter()
            .enumerate()
            .map(|(i, (id, ..))| {
                (
                    u32::from(*id),
                    0x8000_0000 | (icon_lang_base + i * 24) as u32,
                )
            })
            .collect();
        put_dir(&mut rsrc, icon_type_off, &icon_entries);
        put_dir(
            &mut rsrc,
            group_type_off,
            &[(1, 0x8000_0000 | group_lang_off as u32)],
        );

        for i in 0..n {
            put_dir(
                &mut rsrc,
                icon_lang_base + i * 24,
                &[(0x0409, (icon_data_base + i * 16) as u32)],
            );
        }
        put_dir(
            &mut rsrc,
            group_lang_off,
            &[(0x0409, group_data_off as u32)],
        );

        // Append group payload
        let group_payload_rel = rsrc.len() as u32;
        rsrc.extend_from_slice(&group);
        rsrc[group_data_off..group_data_off + 4]
            .copy_from_slice(&(rsrc_rva + group_payload_rel).to_le_bytes());
        rsrc[group_data_off + 4..group_data_off + 8]
            .copy_from_slice(&(group.len() as u32).to_le_bytes());

        // Append icon payloads
        for (i, (_, _, _, _, blob)) in icons.iter().enumerate() {
            let rel = rsrc.len() as u32;
            rsrc.extend_from_slice(blob);
            let de = icon_data_base + i * 16;
            rsrc[de..de + 4].copy_from_slice(&(rsrc_rva + rel).to_le_bytes());
            rsrc[de + 4..de + 8].copy_from_slice(&(blob.len() as u32).to_le_bytes());
        }

        // Build DOS + PE + Section Header
        let mut pe = vec![0u8; rsrc_raw as usize];
        pe[0..2].copy_from_slice(b"MZ");
        let pe_off = 0x80usize;
        pe[0x3c..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
        pe[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
        pe[pe_off + 6..pe_off + 8].copy_from_slice(&1u16.to_le_bytes()); // 1 section
        let opt_size: u16 = if pe64 { 240 } else { 224 };
        pe[pe_off + 20..pe_off + 22].copy_from_slice(&opt_size.to_le_bytes());

        let opt_off = pe_off + 24;
        let magic: u16 = if pe64 { 0x20b } else { 0x10b };
        pe[opt_off..opt_off + 2].copy_from_slice(&magic.to_le_bytes());
        let (num_dd_off, dd_off) = if pe64 { (108, 112) } else { (92, 96) };
        pe[opt_off + num_dd_off..opt_off + num_dd_off + 4].copy_from_slice(&16u32.to_le_bytes());
        pe[opt_off + dd_off + 16..opt_off + dd_off + 20].copy_from_slice(&rsrc_rva.to_le_bytes());
        pe[opt_off + dd_off + 20..opt_off + dd_off + 24]
            .copy_from_slice(&(rsrc.len() as u32).to_le_bytes());

        let sec_off = opt_off + usize::from(opt_size);
        pe[sec_off..sec_off + 5].copy_from_slice(b".rsrc");
        pe[sec_off + 8..sec_off + 12].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
        pe[sec_off + 12..sec_off + 16].copy_from_slice(&rsrc_rva.to_le_bytes());
        pe[sec_off + 16..sec_off + 20].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
        pe[sec_off + 20..sec_off + 24].copy_from_slice(&rsrc_raw.to_le_bytes());

        pe.extend_from_slice(&rsrc);
        pe
    }

    fn png_bytes(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn dib_32(w: u32, h: u32, bgra_rows_bottom_up: &[u8], and_mask: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 40];
        out[0..4].copy_from_slice(&40u32.to_le_bytes());
        out[4..8].copy_from_slice(&(w as i32).to_le_bytes());
        out[8..12].copy_from_slice(&((h * 2) as i32).to_le_bytes());
        out[12..14].copy_from_slice(&1u16.to_le_bytes());
        out[14..16].copy_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(bgra_rows_bottom_up);
        out.extend_from_slice(and_mask);
        out
    }

    #[test]
    fn extracts_png_icon_from_pe64_and_scales_to_target() {
        let small = png_bytes(32, 32, [200, 10, 10, 255]);
        let big = png_bytes(256, 256, [10, 120, 240, 255]);
        let pe = build_test_pe(true, &[(1, 32, 32, 32, small), (2, 0, 0, 0, big)]);

        let got = extract_from_reader(&mut Cursor::new(&pe), 128).expect("icon extracted");
        assert_eq!((got.width, got.height), (128, 128));
        assert_eq!(&got.pixels[0..4], &[10, 120, 240, 255]);
    }

    #[test]
    fn extracts_32bpp_dib_with_alpha_and_legacy_and_mask_from_pe32() {
        // 2x2 bottom-up BGRA: bottom row green (alpha 200), top row red (alpha 255).
        let bgra = [
            0, 255, 0, 200, 0, 255, 0, 200, // bottom row (y = 1)
            0, 0, 255, 255, 0, 0, 255, 255, // top row (y = 0)
        ];
        let pe = build_test_pe(false, &[(10, 2, 2, 32, dib_32(2, 2, &bgra, &[0; 8]))]);
        let got = extract_from_reader(&mut Cursor::new(&pe), 128).expect("32bpp DIB");
        assert_eq!((got.width, got.height), (2, 2));
        assert_eq!(&got.pixels[0..4], &[255, 0, 0, 255], "top-left is red");
        assert_eq!(
            &got.pixels[8..12],
            &[0, 255, 0, 200],
            "bottom-left is green"
        );

        // Legacy 32-bpp with all-zero alpha: AND mask hides top-right pixel (bit 6 of top row).
        let zero_alpha = [
            255, 0, 0, 0, 255, 0, 0, 0, // bottom row: blue
            0, 0, 255, 0, 0, 0, 255, 0, // top row: red
        ];
        let mask = [
            0x00, 0, 0, 0, // bottom row: both opaque
            0x40, 0, 0, 0, // top row: x=0 opaque (0), x=1 transparent (1)
        ];
        let pe2 = build_test_pe(false, &[(11, 2, 2, 32, dib_32(2, 2, &zero_alpha, &mask))]);
        let got2 = extract_from_reader(&mut Cursor::new(&pe2), 128).expect("legacy 32bpp DIB");
        assert_eq!(&got2.pixels[0..4], &[255, 0, 0, 255], "top-left opaque");
        assert_eq!(got2.pixels[7], 0, "top-right masked transparent");
        assert_eq!(
            &got2.pixels[8..12],
            &[0, 0, 255, 255],
            "bottom-left opaque blue"
        );
    }

    #[test]
    fn extracts_paletted_8bpp_dib_with_and_mask() {
        let mut dib = vec![0u8; 40];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&2i32.to_le_bytes());
        dib[8..12].copy_from_slice(&4i32.to_le_bytes()); // 2 * 2
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&8u16.to_le_bytes());
        dib[32..36].copy_from_slice(&2u32.to_le_bytes()); // biClrUsed = 2
        // Palette: 0 = yellow (B=0,G=255,R=255), 1 = cyan (B=255,G=255,R=0)
        dib.extend_from_slice(&[0, 255, 255, 0, 255, 255, 0, 0]);
        // XOR rows (4-byte aligned): bottom row [1, 1], top row [0, 1]
        dib.extend_from_slice(&[1, 1, 0, 0, 0, 1, 0, 0]);
        // AND mask: bottom row opaque, top row x=0 transparent
        dib.extend_from_slice(&[0x00, 0, 0, 0, 0x80, 0, 0, 0]);

        let pe = build_test_pe(true, &[(5, 2, 2, 8, dib)]);
        let got = extract_from_reader(&mut Cursor::new(&pe), 64).expect("8bpp DIB");
        assert_eq!((got.width, got.height), (2, 2));
        assert_eq!(got.pixels[3], 0, "top-left transparent via AND mask");
        assert_eq!(&got.pixels[4..8], &[0, 255, 255, 255], "top-right cyan");
    }

    #[test]
    fn rejects_non_pe_and_truncated_files_cleanly() {
        assert!(extract_from_reader(&mut Cursor::new(b"\x7fELF\x02\x01\x01\0"), 128).is_none());
        assert!(extract_from_reader(&mut Cursor::new(b""), 128).is_none());
        assert!(extract_from_reader(&mut Cursor::new(b"MZshort"), 128).is_none());
    }

    #[test]
    fn extracts_icon_from_pe_file_on_disk() {
        let dir = std::env::temp_dir().join(format!("peerparty-pe-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.exe");
        let pe = build_test_pe(
            true,
            &[(1, 48, 48, 32, png_bytes(48, 48, [30, 180, 90, 255]))],
        );
        std::fs::write(&path, &pe).unwrap();

        let got = extract_exe_icon(&path, 128).expect("disk PE icon");
        assert_eq!((got.width, got.height), (48, 48));
        assert_eq!(&got.pixels[0..4], &[30, 180, 90, 255]);
        assert!(extract_exe_icon(&path, 0).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_truncated_group_icon_dir_entry() {
        let mut data = vec![0u8; 6 + 14 + 5];
        data[0..2].copy_from_slice(&0u16.to_le_bytes()); // reserved
        data[2..4].copy_from_slice(&1u16.to_le_bytes()); // type = icon
        data[4..6].copy_from_slice(&2u16.to_le_bytes()); // claims 2 entries, only 1 full + 5 bytes
        data[6] = 32;
        data[7] = 32;
        data[12..14].copy_from_slice(&32u16.to_le_bytes());
        data[14..18].copy_from_slice(&100u32.to_le_bytes());
        data[18..20].copy_from_slice(&1u16.to_le_bytes());
        assert!(parse_group_icon_dir(&data).is_none());
    }
}
