//! OS/system services, split-screen audio routing, Windows Firewall policy checks,
//! diagnostics, QR encoding, PE icon extraction, SteamOS artwork, native HTTP clients,
//! Proton/Vulkan layer helpers, and release verification modularized from `app`.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub mod anticheat;
pub mod audio;
pub mod desktop_os;
pub mod diagnostics;
pub mod firewall;
pub mod gameroot;
#[cfg_attr(not(unix), expect(dead_code, reason = "used only on Unix targets"))]
pub mod linux_audio_map;
#[cfg(unix)]
pub mod linux_console;
#[cfg(unix)]
pub mod linux_control;
#[cfg(unix)]
pub mod linux_http;
#[cfg_attr(not(unix), expect(dead_code, reason = "used only on Unix targets"))]
pub mod linux_proton;
#[cfg_attr(not(unix), expect(dead_code, reason = "used only on Unix targets"))]
pub mod linux_vk_layer;
pub mod pe_icon;
pub mod qr;
pub mod release;
pub mod steamos_art;
#[cfg(windows)]
pub mod win_console;
#[cfg(windows)]
pub mod win_cpu;
#[cfg(windows)]
pub mod win_http;

/// An image's pixels, RGBA, row by row.
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}
