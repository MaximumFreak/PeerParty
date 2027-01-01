//! Procedural PNG icon and Steam grid artwork generation (no committed PNGs).

use std::fs;
use std::path::Path;

use peerparty_rt::icon_art;
use peerparty_rt::store::unique_tmp_path;

use crate::art as steamos_art;
use crate::error::SteamosError;

fn write_png(path: &Path, rgba: &[u8], w: u32, h: u32) -> Result<(), SteamosError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| SteamosError::io(parent, e))?;
    }
    let tmp = unique_tmp_path(path);
    if let Err(e) = image::save_buffer_with_format(
        &tmp,
        rgba,
        w,
        h,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    ) {
        let _ = fs::remove_file(&tmp);
        return Err(SteamosError::Image {
            path: path.display().to_string(),
            source: e,
        });
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        SteamosError::io(path, e)
    })
}

fn copy_file_atomic(src: &Path, dst: &Path) -> Result<(), SteamosError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| SteamosError::io(parent, e))?;
    }
    let tmp = unique_tmp_path(dst);
    if let Err(e) = fs::copy(src, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(SteamosError::io(dst, e));
    }
    fs::rename(&tmp, dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        SteamosError::io(dst, e)
    })
}

pub(crate) fn write_artwork(install_dir: &Path, icon_dir: &Path) -> Result<(), SteamosError> {
    let icon_px = icon_art::icon_rgba(256);
    let install_icon = install_dir.join("peerparty.png");
    write_png(&install_icon, &icon_px, 256, 256)?;
    copy_file_atomic(&install_icon, &icon_dir.join("peerparty.png"))?;

    let (cw, ch) = steamos_art::CAPSULE_SIZE;
    let capsule = steamos_art::render_capsule();
    write_png(&install_dir.join("grid-capsule.png"), &capsule, cw, ch)?;

    let (ww, wh) = steamos_art::WIDE_SIZE;
    let wide = steamos_art::render_wide();
    write_png(&install_dir.join("grid-wide.png"), &wide, ww, wh)?;

    let (hw, hh) = steamos_art::HERO_SIZE;
    let hero = steamos_art::render_hero();
    write_png(&install_dir.join("grid-hero.png"), &hero, hw, hh)?;

    let (lw, lh) = steamos_art::LOGO_SIZE;
    let logo = steamos_art::render_logo();
    write_png(&install_dir.join("grid-logo.png"), &logo, lw, lh)?;
    Ok(())
}
