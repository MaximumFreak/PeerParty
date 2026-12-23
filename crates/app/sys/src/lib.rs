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
pub mod linux_audio_map;
#[cfg(unix)]
pub mod linux_console;
#[cfg(unix)]
pub mod linux_control;
#[cfg(unix)]
pub mod linux_fs;
#[cfg(unix)]
pub mod linux_http;
pub mod linux_proton;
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
#[cfg(windows)]
pub mod win_reg;
#[cfg(windows)]
pub mod win_shell;

/// An image's pixels, RGBA, row by row.
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

/// Typed error returned by the platform HTTPS clients (`win_http` and `linux_http`).
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("{what}: {source}")]
    Os {
        what: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid header")]
    InvalidHeader,
    #[error("invalid url")]
    InvalidUrl,
    #[error("only https")]
    OnlyHttps,
    #[error("invalid host")]
    InvalidHost,
    #[error("invalid port")]
    InvalidPort,
    #[error("request body too large")]
    BodyTooLarge,
    #[error("HTTP {0}")]
    Status(u32),
    #[error("the answer is too long")]
    AnswerTooLong,
    #[error("the download is too large")]
    DownloadTooLarge,
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Curl(String),
}
