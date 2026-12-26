//! Configuration, pairing credentials, quality presets, and live UI telemetry snapshots
//! for Companion Screen streaming.

use serde::{Deserialize, Serialize};

/// Default TCP port tried first for the Companion Screen HTTP/HTTPS + WebSocket server.
/// If busy, the server binds an OS-assigned ephemeral port automatically.
pub const DEFAULT_PORT: u16 = 37890;

/// Maximum pixel dimension allowed when a companion device requests its native viewport size.
pub const MAX_COMPANION_WIDTH: u32 = 2560;
/// Maximum vertical pixel dimension allowed for a companion viewport.
pub const MAX_COMPANION_HEIGHT: u16 = 1600;

/// Streaming latency vs visual crispness preset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityPreset {
    /// Minimum glass-to-glass latency (aggressive congestion backoff, 60-120 fps, cap 1080p).
    UltraLowLatency,
    /// Balanced latency and sharpness (default: 1080p60-120, up to 24 Mbps).
    #[default]
    Balanced,
    /// Maximum clarity on wired USB-C or clean 5/6 GHz Wi-Fi (up to 1440p, 40 Mbps).
    Crisp,
}

impl QualityPreset {
    /// Wire identifier string for this preset.
    pub fn as_str(self) -> &'static str {
        match self {
            QualityPreset::UltraLowLatency => "ultra_low_latency",
            QualityPreset::Balanced => "balanced",
            QualityPreset::Crisp => "crisp",
        }
    }

    /// Parses a preset wire string.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ultra_low_latency" | "low_latency" | "fast" => Some(Self::UltraLowLatency),
            "balanced" | "auto" => Some(Self::Balanced),
            "crisp" | "high" | "quality" => Some(Self::Crisp),
            _ => None,
        }
    }

    /// Cycles to the next quality preset.
    pub fn next(self) -> Self {
        match self {
            QualityPreset::UltraLowLatency => QualityPreset::Balanced,
            QualityPreset::Balanced => QualityPreset::Crisp,
            QualityPreset::Crisp => QualityPreset::UltraLowLatency,
        }
    }

    /// Target bitrate bounds `(min_kbps, start_kbps, max_kbps)` for the VR-style ABR loop.
    pub fn bitrate_bounds_kbps(self) -> (u32, u32, u32) {
        match self {
            QualityPreset::UltraLowLatency => (3_000, 10_000, 18_000),
            QualityPreset::Balanced => (4_000, 14_000, 26_000),
            QualityPreset::Crisp => (6_000, 22_000, 42_000),
        }
    }

    /// JPEG tile quality bounds `(min_q, start_q, max_q)` for universal delta-tile fallback.
    pub fn tile_quality_bounds(self) -> (u8, u8, u8) {
        match self {
            QualityPreset::UltraLowLatency => (48, 68, 80),
            QualityPreset::Balanced => (55, 76, 86),
            QualityPreset::Crisp => (65, 84, 92),
        }
    }

    /// Maximum horizontal pixels for the virtual companion display under this preset.
    pub fn max_width(self) -> u32 {
        match self {
            QualityPreset::UltraLowLatency => 1600,
            QualityPreset::Balanced => 1920,
            QualityPreset::Crisp => MAX_COMPANION_WIDTH,
        }
    }

    /// Maximum vertical pixels for the virtual companion display under this preset.
    pub fn max_height(self) -> u32 {
        match self {
            QualityPreset::UltraLowLatency => 1000,
            QualityPreset::Balanced => 1200,
            QualityPreset::Crisp => u32::from(MAX_COMPANION_HEIGHT),
        }
    }

    /// Queueing delay threshold in microseconds before AIMD multiplicative backoff fires.
    pub fn delay_threshold_us(self) -> u32 {
        match self {
            QualityPreset::UltraLowLatency => 6_000,
            QualityPreset::Balanced => 9_000,
            QualityPreset::Crisp => 14_000,
        }
    }
}

/// Active video transport codec negotiated with the connected companion browser.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveCodec {
    /// No client connected yet.
    #[default]
    Idle,
    /// Hardware H.264 Annex-B decoded via WebCodecs (`VideoDecoder`, realtime mode).
    H264WebCodecs,
    /// Hardware HEVC (H.265) Annex-B decoded via WebCodecs (`VideoDecoder`, realtime mode).
    HevcWebCodecs,
    /// Hardware H.264 wrapped in ultra-low-latency fMP4 for plain-HTTP MSE browsers.
    H264Mse,
    /// Universal zero-dependency dirty-tile adaptive JPEG with rolling intra-refresh.
    DeltaTiles,
}

impl ActiveCodec {
    /// Short human-readable label for status badges.
    pub fn label(self) -> &'static str {
        match self {
            ActiveCodec::Idle => "Idle",
            ActiveCodec::H264WebCodecs => "H.264 WebCodecs",
            ActiveCodec::HevcWebCodecs => "HEVC WebCodecs",
            ActiveCodec::H264Mse => "H.264 MSE",
            ActiveCodec::DeltaTiles => "Adaptive Tiles",
        }
    }
}

/// Runtime configuration for a `CompanionServer` instance.
#[derive(Clone, Debug)]
pub struct CompanionConfig {
    /// TCP port to bind (`0` = try `DEFAULT_PORT`, then fall back to OS ephemeral).
    pub port: u16,
    /// Prefer `https://` in the primary QR code (both HTTP and HTTPS always work on the same port).
    pub prefer_https: bool,
    /// Streaming latency vs quality preset.
    pub preset: QualityPreset,
    /// Allow controller/touch/keyboard/mouse inputs sent from the companion browser to feed `InputHub`.
    pub input_enabled: bool,
    /// Initial virtual display resolution before any companion connects.
    pub default_size: (u32, u32),
    /// Initial virtual display refresh rate in Hz.
    pub default_refresh_hz: u32,
    /// Game display title shown in the companion HUD.
    pub game_title: String,
    /// Cryptographically random URL-safe pairing token embedded in the QR fragment.
    pub token: String,
    /// Short 6-character human-typable pairing PIN (alphanumeric, unambiguous glyphs).
    pub pin: String,
}

impl Default for CompanionConfig {
    fn default() -> Self {
        let port = std::env::var(peerparty_protocol::env::COMPANION_PORT)
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(0);
        Self {
            port,
            prefer_https: false,
            preset: QualityPreset::Balanced,
            input_enabled: true,
            default_size: (1280, 720),
            default_refresh_hz: 60,
            game_title: String::new(),
            token: generate_token(),
            pin: generate_pin(),
        }
    }
}

/// Live streaming metrics reported by the host encoder and companion client.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompanionTelemetry {
    /// Smoothed round-trip network time in milliseconds.
    pub rtt_ms: f32,
    /// Smoothed host frame encode duration in milliseconds.
    pub encode_ms: f32,
    /// Smoothed client decode duration in milliseconds.
    pub decode_ms: f32,
    /// Smoothed client GPU render duration in milliseconds.
    pub render_ms: f32,
    /// Achieved frames per second delivered to the companion.
    pub fps: f32,
    /// Current adaptive target bitrate in kilobits per second.
    pub bitrate_kbps: u32,
    /// Actual measured wire throughput in kilobits per second.
    pub wire_kbps: u32,
    /// Total frames dropped due to congestion or decoder backpressure.
    pub dropped_frames: u32,
}

/// Snapshot of Companion Screen server state rendered in the PeerParty Shell UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompanionStatus {
    /// Whether the Companion Screen server is running.
    pub active: bool,
    /// Bound TCP port.
    pub port: u16,
    /// Plain HTTP pairing URL (`http://<ip>:<port>/#t=<token>`).
    pub http_url: String,
    /// Encrypted HTTPS pairing URL (`https://<ip>:<port>/#t=<token>`), unlocking WebGPU/WebCodecs/Gamepad.
    pub https_url: String,
    /// Whether the QR code currently encodes `https_url` instead of `http_url`.
    pub prefer_https: bool,
    /// Short 6-character manual pairing PIN.
    pub pin: String,
    /// Active quality preset.
    pub preset: QualityPreset,
    /// Whether remote companion input forwarding into `InputHub` is allowed.
    pub input_enabled: bool,
    /// Whether a companion device is currently paired and streaming.
    pub connected: bool,
    /// Friendly name of the connected device (e.g. `"iPad Safari"`, `"Android Chrome"`).
    pub device_name: String,
    /// Negotiated companion viewport width & height in pixels.
    pub viewport: (u32, u32),
    /// Negotiated companion display refresh rate in Hz.
    pub refresh_hz: u32,
    /// Active video codec path.
    pub codec: ActiveCodec,
    /// Active host encoder backend label (e.g. `"D3D11 MF H.264"`, `"VA-API H.264"`, `"Adaptive Tiles"`).
    pub encoder_name: String,
    /// Client renderer path (e.g. `"WebGPU + CAS"`, `"WebGL2 + CAS"`, `"Canvas 2D"`).
    pub client_renderer: String,
    /// Whether the connected client currently has a physical or virtual gamepad active.
    pub has_remote_gamepad: bool,
    /// Live glass-to-glass telemetry.
    pub telemetry: CompanionTelemetry,
}

impl CompanionStatus {
    /// Returns the URL currently represented by the displayed QR code.
    pub fn qr_url(&self) -> &str {
        if self.prefer_https && !self.https_url.is_empty() {
            &self.https_url
        } else {
            &self.http_url
        }
    }
}

/// Generates a 192-bit URL-safe base64url pairing token.
pub fn generate_token() -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let raw = peerparty_base::random_array::<24>();
    let mut out = String::with_capacity(32);
    for chunk in raw.as_chunks::<3>().0 {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
    }
    out
}

/// Generates a 6-character human-friendly pairing PIN omitting visually ambiguous characters
/// (`0`, `O`, `1`, `I`, `L`).
pub fn generate_pin() -> String {
    const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
    const LIMIT: u8 = (256 / ALPHABET.len()) as u8 * ALPHABET.len() as u8;
    let mut out = String::with_capacity(6);
    while out.len() < 6 {
        for b in peerparty_base::random_array::<16>() {
            if b < LIMIT {
                out.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
                if out.len() == 6 {
                    break;
                }
            }
        }
    }
    out
}

/// Clamps and aligns a companion-requested viewport `(w, h)` to even dimensions within
/// `[320x240 .. max_w x max_h]` while preserving the device's exact aspect ratio.
pub fn clamp_companion_viewport(w: u32, h: u32, preset: QualityPreset) -> (u32, u32) {
    let w = w.max(320);
    let h = h.max(240);
    let max_w = preset.max_width();
    let max_h = preset.max_height();
    let (mut cw, mut ch) = (w, h);
    if cw > max_w || ch > max_h {
        let sx = max_w as f64 / cw as f64;
        let sy = max_h as f64 / ch as f64;
        let s = sx.min(sy);
        cw = ((cw as f64 * s).round() as u32).max(320);
        ch = ((ch as f64 * s).round() as u32).max(240);
    }
    // Even dimensions keep YUV 4:2:0 encoders and GPU swapchains aligned.
    cw = (cw & !1).max(320);
    ch = (ch & !1).max(240);
    (cw, ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_and_pin_are_well_formed() {
        let t = generate_token();
        assert_eq!(t.len(), 32);
        assert!(
            t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        let p = generate_pin();
        assert_eq!(p.len(), 6);
        assert!(!p.contains(['0', 'O', '1', 'I', 'L']));
    }

    #[test]
    fn clamp_preserves_aspect_and_even_dimensions() {
        let (w, h) = clamp_companion_viewport(2388, 1668, QualityPreset::Balanced);
        assert!(w <= 1920 && h <= 1200);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        let orig_ratio = 2388.0 / 1668.0;
        let new_ratio = w as f64 / h as f64;
        assert!((orig_ratio - new_ratio).abs() < 0.02);
    }
}
