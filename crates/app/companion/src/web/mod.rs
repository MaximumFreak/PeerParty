//! Embedded, pre-compressed Companion Screen PWA web client assets.
//!
//! Serves a self-contained zero-install web app with:
//! - WebGPU + WGSL FidelityFX Contrast Adaptive Sharpening (CAS)
//! - WebGL2 + GLSL FidelityFX CAS fallback
//! - WebCodecs `VideoDecoder` (`latencyMode: 'realtime'`) + MSE low-latency fMP4 + dirty-tile fallback
//! - W3C Gamepad API + dual-rumble feedback + glassmorphic multi-touch virtual controller + KBM/Pointer Lock
//! - VR-inspired glass-to-glass frame-time HUD and 1-tap HTTPS Secure Context upgrade

use std::sync::LazyLock;

use crate::http::gzip_bytes;

/// Raw HTML shell of the Companion Screen PWA.
const INDEX_HTML: &str = include_str!("index.html");
/// Embedded WebGPU/WebGL2 FidelityFX CAS shaders and renderer.
const SHADERS_JS: &str = include_str!("shaders.js");
/// Embedded W3C Gamepad API, multi-touch virtual controller, and KBM/Pointer Lock driver.
const GAMEPAD_JS: &str = include_str!("gamepad.js");
/// Embedded core PPCS v1 binary WebSocket client, decoders, clock sync, and HUD.
const APP_JS: &str = include_str!("app.js");

/// PWA manifest allowing iPad/Android/Chrome "Add to Home Screen" fullscreen mode.
pub const MANIFEST_JSON: &str = r##"{
  "name": "PeerParty Companion Screen",
  "short_name": "PeerParty",
  "display": "standalone",
  "orientation": "landscape",
  "background_color": "#090b10",
  "theme_color": "#090b10",
  "start_url": "/"
}"##;

static BUNDLED_HTML: LazyLock<Vec<u8>> = LazyLock::new(|| {
    INDEX_HTML
        .replace("/*__SHADERS_JS__*/", SHADERS_JS)
        .replace("/*__GAMEPAD_JS__*/", GAMEPAD_JS)
        .replace("/*__APP_JS__*/", APP_JS)
        .into_bytes()
});

static BUNDLED_HTML_GZ: LazyLock<Vec<u8>> = LazyLock::new(|| gzip_bytes(&BUNDLED_HTML));

/// Returns the complete self-contained HTML page (plain or gzip-compressed).
pub fn index_html(accept_gzip: bool) -> (&'static [u8], bool) {
    if accept_gzip {
        (&BUNDLED_HTML_GZ, true)
    } else {
        (&BUNDLED_HTML, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_all_scripts_and_compresses_cleanly() {
        let (plain, gz_flag) = index_html(false);
        assert!(!gz_flag);
        let text = std::str::from_utf8(plain).expect("utf8");
        assert!(text.contains("FidelityFX CAS"));
        assert!(text.contains("WebGpuCasRenderer"));
        assert!(text.contains("CompanionInput"));
        assert!(!text.contains("/*__APP_JS__*/"));

        let (gz, is_gz) = index_html(true);
        assert!(is_gz);
        assert!(gz.len() < plain.len());
    }
}
