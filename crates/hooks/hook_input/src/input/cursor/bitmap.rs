//! In-process `HCURSOR` bitmap capture and `CursorBitmapSlot` publication.

use super::*;

/// Captures `HCURSOR`'s BGRA8 bitmap and hotspot in-process (handles both 32-bit ARGB /
/// color+mask cursors and 1-bit monochrome AND/XOR cursors, scaling down if > 64x64).
pub(super) fn capture_cursor_bitmap(cursor: isize) -> Option<(u32, u32, i32, i32, Vec<u8>)> {
    use peerparty_protocol::input_shm::CURSOR_BITMAP_MAX_DIM;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    if cursor == 0 {
        return None;
    }
    // SAFETY: `ICONINFO` is a plain-old-data Win32 struct valid when zero-initialized.
    let mut info: ICONINFO = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid writable `ICONINFO` out-parameter.
    if unsafe { GetIconInfo(cursor as HICON, &mut info) } == 0 {
        return None;
    }
    struct Guard(
        windows_sys::Win32::Graphics::Gdi::HBITMAP,
        windows_sys::Win32::Graphics::Gdi::HBITMAP,
    );
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: Non-null `hbmMask`/`hbmColor` returned by `GetIconInfo` are owned
            // by this function and released once via `DeleteObject`.
            unsafe {
                if !self.0.is_null() {
                    DeleteObject(self.0);
                }
                if !self.1.is_null() {
                    DeleteObject(self.1);
                }
            }
        }
    }
    let _g = Guard(info.hbmMask, info.hbmColor);
    // SAFETY: Passing null creates a memory DC compatible with the current screen.
    let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
    if dc.is_null() {
        return None;
    }
    struct DcGuard(windows_sys::Win32::Graphics::Gdi::HDC);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid non-null memory DC created by `CreateCompatibleDC`.
            unsafe { DeleteDC(self.0) };
        }
    }
    let _dcg = DcGuard(dc);

    let read_bgra =
        |hbm: windows_sys::Win32::Graphics::Gdi::HBITMAP, w: i32, h: i32| -> Option<Vec<u8>> {
            if hbm.is_null() || w <= 0 || h <= 0 || w > 512 || h > 512 {
                return None;
            }
            // SAFETY: `BITMAPINFO` is a plain-old-data Win32 struct valid when zeroed.
            let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                // SAFETY: Remaining `BITMAPINFOHEADER` fields are plain integers valid as zero.
                ..unsafe { std::mem::zeroed() }
            };
            let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
            // SAFETY: `dc`, `hbm`, `buf` (sized for `w * h * 4` 32-bit pixels), and `bi`
            // are all valid for the duration of `GetDIBits`.
            let lines = unsafe {
                GetDIBits(
                    dc,
                    hbm,
                    0,
                    h as u32,
                    buf.as_mut_ptr().cast(),
                    &mut bi,
                    DIB_RGB_COLORS,
                )
            };
            (lines > 0).then_some(buf)
        };

    let (raw_w, raw_h, mut pixels) = if !info.hbmColor.is_null() {
        // SAFETY: `BITMAP` is a plain-old-data Win32 struct valid when zeroed.
        let mut bm: BITMAP = unsafe { std::mem::zeroed() };
        // SAFETY: `bm` is a valid writable `BITMAP` buffer with exact byte size passed.
        if unsafe {
            GetObjectW(
                info.hbmColor,
                std::mem::size_of::<BITMAP>() as i32,
                (&mut bm as *mut BITMAP).cast(),
            )
        } == 0
        {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let mut color = read_bgra(info.hbmColor, w, h)?;
        let has_alpha = color.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
        if !has_alpha {
            if let Some(mask) = read_bgra(info.hbmMask, w, h) {
                for (c, m) in color
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(mask.as_chunks::<4>().0)
                {
                    // In AND mask: 0 = opaque, 255 = transparent (unless XOR color is non-black).
                    c[3] = if m[0] == 0 || (c[0] | c[1] | c[2]) != 0 {
                        255
                    } else {
                        0
                    };
                }
            } else {
                for c in color.as_chunks_mut::<4>().0 {
                    c[3] = 255;
                }
            }
        }
        (w as u32, h as u32, color)
    } else if !info.hbmMask.is_null() {
        // SAFETY: `BITMAP` is a plain-old-data Win32 struct valid when zeroed.
        let mut bm: BITMAP = unsafe { std::mem::zeroed() };
        // SAFETY: `bm` is a valid writable `BITMAP` buffer with exact byte size passed.
        if unsafe {
            GetObjectW(
                info.hbmMask,
                std::mem::size_of::<BITMAP>() as i32,
                (&mut bm as *mut BITMAP).cast(),
            )
        } == 0
        {
            return None;
        }
        let w = bm.bmWidth;
        let full_h = bm.bmHeight.abs();
        let h = full_h / 2;
        if w <= 0 || h <= 0 {
            return None;
        }
        let mask = read_bgra(info.hbmMask, w, full_h)?;
        let half = (w as usize) * (h as usize) * 4;
        let (and_half, xor_half) = mask.split_at(half);
        let mut out = vec![0u8; half];
        for ((dst, a), x) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(and_half.as_chunks::<4>().0)
            .zip(xor_half.as_chunks::<4>().0)
        {
            let and_bit = a[0] != 0;
            let xor_bit = x[0] != 0;
            *dst = match (and_bit, xor_bit) {
                (false, false) => [0, 0, 0, 255],
                (false, true) => [255, 255, 255, 255],
                (true, false) => [0, 0, 0, 0],
                (true, true) => [255, 255, 255, 255],
            };
        }
        (w as u32, h as u32, out)
    } else {
        return None;
    };

    let (mut w, mut h, mut hx, mut hy) = (raw_w, raw_h, info.xHotspot as i32, info.yHotspot as i32);
    let max_d = CURSOR_BITMAP_MAX_DIM as u32;
    if w > max_d || h > max_d {
        let scale = (max_d as f32 / w.max(h) as f32).min(1.0);
        let nw = ((w as f32 * scale).round() as u32).clamp(1, max_d);
        let nh = ((h as f32 * scale).round() as u32).clamp(1, max_d);
        let mut scaled = vec![0u8; (nw as usize) * (nh as usize) * 4];
        for y in 0..nh {
            let sy = ((y as u64 * h as u64) / nh as u64).min(h as u64 - 1) as usize;
            for x in 0..nw {
                let sx = ((x as u64 * w as u64) / nw as u64).min(w as u64 - 1) as usize;
                let src_off = (sy * w as usize + sx) * 4;
                let dst_off = (y as usize * nw as usize + x as usize) * 4;
                if let (Some(dst), Some(src)) = (
                    scaled.get_mut(dst_off..dst_off + 4),
                    pixels.get(src_off..src_off + 4),
                ) {
                    dst.copy_from_slice(src);
                }
            }
        }
        hx = ((hx as f32 * nw as f32 / w as f32).round() as i32).clamp(0, nw as i32 - 1);
        hy = ((hy as f32 * nh as f32 / h as f32).round() as i32).clamp(0, nh as i32 - 1);
        w = nw;
        h = nh;
        pixels = scaled;
    }
    Some((w, h, hx, hy, pixels))
}

/// Captures and publishes `cursor`'s bitmap into `CursorBitmapSlot` (or clears when 0).
pub(super) fn publish_bitmap_data(bmp: Option<(u32, u32, i32, i32, Vec<u8>)>, shape_gen: u32) {
    let Some(slot) = shm::cursor_bitmap() else {
        return;
    };
    let mut last_gen = crate::input::lock_state(&STATE.publish_lock, "cursor::publish_lock");
    if shape_gen.wrapping_sub(*last_gen) > u32::MAX / 2 {
        return;
    }
    *last_gen = shape_gen;
    if let Some((w, h, hx, hy, bgra)) = bmp {
        slot.publish(shape_gen, w, h, hx, hy, &bgra);
    } else {
        slot.clear(shape_gen);
    }
}

pub(super) fn publish_bitmap(cursor: isize, shape_gen: u32) {
    let bmp = if cursor != 0 {
        capture_cursor_bitmap(cursor)
    } else {
        None
    };
    publish_bitmap_data(bmp, shape_gen);
}
