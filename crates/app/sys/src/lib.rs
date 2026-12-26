//! OS/system services, split-screen audio routing, Windows Firewall policy checks,
//! diagnostics, QR encoding, PE icon extraction, SteamOS artwork, native HTTP clients,
//! Proton/Vulkan layer helpers, and release verification modularized from `app`.

#![deny(
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc,
    missing_docs
)]

#[cfg(windows)]
macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)* $(,)?) => {{
        let obj = $obj as usize;
        // SAFETY: `obj` is a live COM interface pointer with a valid vtable containing `$slot`.
        let vt = unsafe { *(obj as *const *const usize) };
        // SAFETY: `$slot` is within the interface's vtable bounds and matches the declared signature.
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*vt.add($slot)) };
        // SAFETY: Caller passes valid arguments matching the live COM method contract.
        unsafe { f(obj $(, $arg)*) }
    }};
}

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
    /// Image width in pixels.
    pub width: usize,
    /// Image height in pixels.
    pub height: usize,
    /// Raw RGBA pixel bytes (`width * height * 4`).
    pub pixels: Vec<u8>,
}

/// Typed error returned by the platform HTTPS clients (`win_http` and `linux_http`).
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// Underlying operating-system error during an HTTP call.
    #[error("{what}: {source}")]
    Os {
        /// Short label identifying the failing operation.
        what: &'static str,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A request header name or value was malformed.
    #[error("invalid header")]
    InvalidHeader,
    /// The request URL could not be parsed.
    #[error("invalid url")]
    InvalidUrl,
    /// Only `https://` URLs are accepted.
    #[error("only https")]
    OnlyHttps,
    /// The URL did not contain a valid host.
    #[error("invalid host")]
    InvalidHost,
    /// The URL specified an invalid port.
    #[error("invalid port")]
    InvalidPort,
    /// The request body exceeded the allowed size limit.
    #[error("request body too large")]
    BodyTooLarge,
    /// The server returned a non-success HTTP status code.
    #[error("HTTP {0}")]
    Status(u32),
    /// The response body exceeded the allowed size limit.
    #[error("the answer is too long")]
    AnswerTooLong,
    /// The streamed download exceeded the allowed size limit.
    #[error("the download is too large")]
    DownloadTooLarge,
    /// The request or download was cancelled by the caller.
    #[error("cancelled")]
    Cancelled,
    /// Error message reported by `curl` on Unix.
    #[error("{0}")]
    Curl(String),
}
