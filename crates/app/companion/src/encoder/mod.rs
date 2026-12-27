//! Multi-tier ultra-low-latency video encoder suite for Companion Screen.
//!
//! Automatically selects the highest-performance zero-copy hardware encoder available on
//! the host and supported by the connected browser:
//! - **Tier A (Windows):** D3D11 + Media Foundation Hardware H.264 / HEVC MFT
//!   (NVENC / AMD AMF / Intel QuickSync) with `CODECAPI_AVLowLatencyMode` and zero-copy
//!   GPU BGRA/HDR -> NV12 conversion via `ID3D11VideoProcessor`.
//! - **Tier B (Universal Fallback):** Zero-dependency pure-Rust 64×64 dirty-tile baseline
//!   JPEG encoder with VR-style rolling intra-refresh (`jpeg_tiles.rs`) — works on every
//!   GPU, VM, headless CI, and browser with zero codec licensing or HTTPS requirements.
//!   Active non-Windows builds currently use this tier.
//!
//! Hardware H.264 bitstreams can also be wrapped into single-frame fMP4 (`fmp4.rs`) so
//! plain-HTTP browsers without WebCodecs still get hardware H.264 decoding via MSE.

pub mod fmp4;
mod jpeg_bits;
pub mod jpeg_tiles;
#[cfg(windows)]
pub mod mf_win;

/// Hardware codec preference when opening a native GPU encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwCodec {
    /// H.264 / AVC (broadest hardware decode + lowest decode latency).
    H264,
    /// H.265 / HEVC (higher visual crispness at lower Wi-Fi bitrates).
    Hevc,
}

/// Returns the name of an active hardware video encoder supported by this build, if any.
pub fn probe_hardware_encoder_name() -> Option<&'static str> {
    #[cfg(windows)]
    {
        mf_win::probe_available_name()
    }
    #[cfg(not(windows))]
    {
        // Active non-Windows streaming currently uses the universal Adaptive Tiles encoder.
        None
    }
}
