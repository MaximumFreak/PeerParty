use std::env;
use std::path::{Path, PathBuf};

const ICON_INPUTS: &[&str] = &[
    "crates/core/protocol/src/icon_art.rs",
    "crates/app/app/build_support/icon.rs",
];

/// Emits `cargo:rerun-if-changed` for the icon inputs so icon outputs stay fresh even
/// when `emit_hook_rerun_directives` is skipped (Linux, `PEERPARTY_HOOKS=none`, or
/// `PEERPARTY_HOOK_DIR` builds).
pub fn emit_icon_rerun_directives(root: &Path) {
    for rel in ICON_INPUTS {
        let input = root.join(rel);
        if input.is_file() {
            println!("cargo:rerun-if-changed={}", input.display());
        }
    }
}

/// Returns `true` when `output` already exists as a non-empty file and its mtime is
/// strictly newer than `icon_art.rs` and `icon.rs`. Falls back to `false` (regenerate)
/// on any metadata or missing-file error.
pub fn is_up_to_date(root: &Path, output: &Path) -> bool {
    let Ok(out_meta) = std::fs::metadata(output) else {
        return false;
    };
    if !out_meta.is_file() || out_meta.len() == 0 {
        return false;
    }
    let Ok(out_mtime) = out_meta.modified() else {
        return false;
    };
    ICON_INPUTS.iter().all(|rel| {
        std::fs::metadata(root.join(rel))
            .and_then(|m| m.modified())
            .is_ok_and(|src_mtime| out_mtime > src_mtime)
    })
}

/// Optional build-time 256x256 PNG icon export (used by Linux AppImage packaging in CI).
pub fn emit_icon_png(root: &Path) {
    println!("cargo:rerun-if-env-changed=PEERPARTY_ICON_OUT");
    let Ok(path) = env::var("PEERPARTY_ICON_OUT") else {
        return;
    };
    if path.is_empty() {
        return;
    }
    let p = PathBuf::from(path);
    if is_up_to_date(root, &p) {
        return;
    }
    if let Some(parent) = p.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).expect("creating PEERPARTY_ICON_OUT parent dir");
    }
    std::fs::write(&p, png_image(256)).expect("writing PEERPARTY_ICON_OUT");
}

/// The 256-pixel icon PNG for Linux desktop integration (`platform/linux.rs`),
/// embedded from `OUT_DIR` so the launcher never re-encodes it at startup.
pub fn emit_linux_icon(root: &Path, out: &Path) {
    if env::var_os("CARGO_CFG_UNIX").is_none() {
        return;
    }
    let png = out.join("peerparty.png");
    if is_up_to_date(root, &png) {
        return;
    }
    std::fs::write(&png, png_image(256)).expect("writing peerparty.png");
}

/// An `.ico` with one 32-bit image per size, drawn by `icon_art`: BMP for the small
/// ones, PNG (which an icon may hold since Windows Vista) from 64 pixels up, where an
/// uncompressed bitmap was most of the exe's resources (the 256-pixel one alone 270 KB).
pub fn ico_file(sizes: &[usize]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes
        .iter()
        .map(|&s| if s >= 64 { png_image(s) } else { bmp_image(s) })
        .collect();
    let mut f = Vec::new();
    // ICONDIR: reserved, type 1 (icon), count.
    f.extend_from_slice(&0u16.to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (&s, img) in sizes.iter().zip(&images) {
        // ICONDIRENTRY: 256 is written as 0.
        let dim = if s >= 256 { 0 } else { s as u8 };
        f.extend_from_slice(&[dim, dim, 0, 0]);
        f.extend_from_slice(&1u16.to_le_bytes()); // planes
        f.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        f.extend_from_slice(&(img.len() as u32).to_le_bytes());
        f.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += img.len();
    }
    for img in images {
        f.extend_from_slice(&img);
    }
    f
}

/// A PNG of the icon at `size` (RGBA).
pub fn png_image(size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, size as u32, size as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::High);
    let mut w = enc.write_header().expect("writing the icon's PNG header");
    w.write_image_data(&peerparty_protocol::icon_art::icon_rgba(size))
        .expect("writing the icon's PNG");
    w.finish().expect("finishing the icon's PNG");
    out
}

/// BITMAPINFOHEADER, bottom-up BGRA pixels, then an empty AND mask (the alpha channel
/// does the masking).
fn bmp_image(size: usize) -> Vec<u8> {
    let rgba = peerparty_protocol::icon_art::icon_rgba(size);
    let mask_row = size.div_ceil(32) * 4;
    let mut b = Vec::with_capacity(40 + size * size * 4 + mask_row * size);
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(size as i32).to_le_bytes());
    b.extend_from_slice(&(2 * size as i32).to_le_bytes()); // XOR + AND
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&32u16.to_le_bytes());
    b.extend_from_slice(&[0u8; 24]); // BI_RGB, sizes, resolution, palette
    for y in (0..size).rev() {
        for x in 0..size {
            let i = (y * size + x) * 4;
            b.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    b.resize(b.len() + mask_row * size, 0);
    b
}
