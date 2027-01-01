//! Procedural SteamOS / Steam Gaming Mode artwork for PeerParty:
//!
//! - Vertical Library poster (`grid-capsule.png`, 600x900)
//! - Wide Home recent-play tile (`grid-wide.png`, 920x430)
//! - Widescreen detail-page hero banner (`grid-hero.png`, 1920x620)
//! - Transparent detail-page logo (`grid-logo.png`, 800x240)
//!
//! Everything is rendered analytically via signed-distance fields (no committed
//! binary PNGs and no dependency on installed system fonts).

mod assets;
mod sdf;
mod text;

pub use assets::{render_capsule, render_hero, render_logo, render_wide};

/// Dimensions `(width, height)` of the vertical Library poster (`grid-capsule.png`).
pub const CAPSULE_SIZE: (u32, u32) = (600, 900);
/// Dimensions `(width, height)` of the wide Home recent-play tile (`grid-wide.png`).
pub const WIDE_SIZE: (u32, u32) = (920, 430);
/// Dimensions `(width, height)` of the widescreen hero banner (`grid-hero.png`).
pub const HERO_SIZE: (u32, u32) = (1920, 620);
/// Dimensions `(width, height)` of the transparent logo image (`grid-logo.png`).
pub const LOGO_SIZE: (u32, u32) = (800, 240);

#[cfg(test)]
mod tests {
    use super::*;

    fn bright_pixel_count(rgba: &[u8], w: u32, x0: u32, x1: u32, y0: u32, y1: u32) -> usize {
        let mut count = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                let luma = u16::from(rgba[i]) + u16::from(rgba[i + 1]) + u16::from(rgba[i + 2]);
                if rgba[i + 3] > 200 && luma > 480 {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn renders_all_steamos_grid_assets_with_expected_layout() {
        let capsule = render_capsule();
        assert_eq!(
            capsule.len(),
            (CAPSULE_SIZE.0 * CAPSULE_SIZE.1 * 4) as usize
        );
        assert_eq!(capsule[3], 255, "capsule corners are opaque");
        assert!(
            bright_pixel_count(&capsule, CAPSULE_SIZE.0, 60, 540, 635, 725) > 2_000,
            "capsule renders bright PEERPARTY wordmark in lower third"
        );
        assert!(
            bright_pixel_count(&capsule, CAPSULE_SIZE.0, 80, 520, 760, 805) > 300,
            "capsule renders subtitle below accent bar"
        );

        let wide = render_wide();
        assert_eq!(wide.len(), (WIDE_SIZE.0 * WIDE_SIZE.1 * 4) as usize);
        assert_eq!(wide[3], 255, "wide capsule is opaque");
        assert!(
            bright_pixel_count(&wide, WIDE_SIZE.0, 380, 870, 140, 225) > 2_000,
            "wide capsule renders bright PEERPARTY wordmark on right"
        );

        let hero = render_hero();
        assert_eq!(hero.len(), (HERO_SIZE.0 * HERO_SIZE.1 * 4) as usize);
        assert_eq!(hero[3], 255, "hero banner is opaque");

        let logo = render_logo();
        assert_eq!(logo.len(), (LOGO_SIZE.0 * LOGO_SIZE.1 * 4) as usize);
        assert_eq!(logo[3], 0, "logo corners stay transparent");
        assert!(
            bright_pixel_count(&logo, LOGO_SIZE.0, 240, 760, 60, 145) > 2_000,
            "logo renders bright PEERPARTY wordmark on transparent backdrop"
        );
    }
}
