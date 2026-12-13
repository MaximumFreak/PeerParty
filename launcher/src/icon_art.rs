//! Re-exports `icon_rgba` from `peerparty_launcher_rt::icon_art` and keeps the
//! optional PNG preview-sheet test (which depends on `image`).

pub use peerparty_launcher_rt::icon_art::icon_rgba;

#[cfg(test)]
mod tests {
    use super::*;

    /// PNG previews (`PEERPARTY_ICON_DIR`): the icon at 256 pixels, and a sheet of every
    /// size the exe has, at 1x and blown up 4x, on dark and light backgrounds.
    #[test]
    fn previews() {
        let Some(dir) = std::env::var_os("PEERPARTY_ICON_DIR").map(std::path::PathBuf::from) else {
            return;
        };
        std::fs::create_dir_all(&dir).unwrap();
        image::save_buffer(
            dir.join("icon-256.png"),
            &icon_rgba(256),
            256,
            256,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
        let sizes = [256usize, 64, 48, 40, 32, 24, 20, 16];
        let pad = 16;
        let row_w: usize = sizes.iter().map(|n| n + pad).sum::<usize>() + pad;
        let small = [32usize, 24, 20, 16];
        let zoom_w: usize = small.iter().map(|n| n * 4 + pad).sum::<usize>() + pad;
        let w = row_w.max(zoom_w);
        let half_h = 256 + 2 * pad + 32 * 4 + pad;
        let h = half_h * 2;
        let mut sheet = vec![0u8; w * h * 4];
        let blit = |sheet: &mut Vec<u8>, px: &[u8], n: usize, zoom: usize, x0: usize, y0: usize| {
            for y in 0..n * zoom {
                for x in 0..n * zoom {
                    let s = ((y / zoom) * n + x / zoom) * 4;
                    let a = px[s + 3] as f32 / 255.0;
                    let d = ((y0 + y) * w + x0 + x) * 4;
                    for c in 0..3 {
                        sheet[d + c] =
                            (px[s + c] as f32 * a + sheet[d + c] as f32 * (1.0 - a)).round() as u8;
                    }
                }
            }
        };
        for (half, bg) in [[0x1a, 0x1d, 0x26], [0xf2, 0xf3, 0xf6]].iter().enumerate() {
            let y0 = half * half_h;
            for y in y0..y0 + half_h {
                for x in 0..w {
                    let i = (y * w + x) * 4;
                    sheet[i..i + 4].copy_from_slice(&[bg[0], bg[1], bg[2], 255]);
                }
            }
            let mut x = pad;
            for n in sizes {
                blit(&mut sheet, &icon_rgba(n), n, 1, x, y0 + pad + (256 - n) / 2);
                x += n + pad;
            }
            let mut x = pad;
            for n in small {
                blit(&mut sheet, &icon_rgba(n), n, 4, x, y0 + 256 + 2 * pad);
                x += n * 4 + pad;
            }
        }
        image::save_buffer(
            dir.join("icon-sheet.png"),
            &sheet,
            w as u32,
            h as u32,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    }
}
