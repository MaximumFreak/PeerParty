//! Telemetry data types, constants, and HUD/preset enums for `peerparty_perf`.

use std::time::Duration;

use peerparty_rt::t;

/// Controls how much OS telemetry [`crate::PerfMonitor::sample_with_mode`] collects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SampleMode {
    /// Collects full system + per-process telemetry (CPU, RAM, threads, per-process GPU % &
    /// VRAM, DRM `fdinfo` / `TH32CS_SNAPPROCESS` / per-process `D3DKMTQueryStatistics`).
    #[default]
    Full,
    /// Lightweight mode for closed-loop auto-pacing when Perf HUD and Shell UI are off:
    /// collects system-wide GPU/CPU/RAM metrics and per-copy frame-ring FPS/jitter, skipping
    /// expensive per-process `/proc/<pid>/fd` `read_link` walks (`query_group_drm_fdinfo`),
    /// `/proc` process-group scans, Windows `TH32CS_SNAPPROCESS` thread snapshots, and
    /// per-process `D3DKMTQueryStatistics` / `OpenProcess` calls.
    SystemOnly,
}

/// Lightweight per-copy snapshot passed into [`crate::PerfMonitor::sample`].
#[derive(Clone, Debug, Default)]
pub struct PerfInstanceInput {
    /// Display name for this player copy.
    pub name: String,
    /// Primary game process ID.
    pub pid: u32,
    /// Wrapper/launcher process ID on Unix process trees.
    pub launch_pid: u32,
    /// Whether this game copy has exited.
    pub gone: bool,
    /// Frame-ring generation counter for detecting resets.
    pub generation: u32,
    /// Latest presented frame sequence number from the hook.
    pub seq: u32,
    /// Optional hook-side per-frame timing summary.
    pub ring_perf: Option<peerparty_protocol::frame_ring::RingPerfSummary>,
    /// Whether the copy currently has an active compositor surface.
    pub has_surface: bool,
    /// Rendering API label (e.g. `"d3d11"`, `"vulkan"`).
    pub api: String,
    /// Current render viewport size `(width, height)` in pixels.
    pub viewport: (u32, u32),
    /// Whether live GPU shared-texture/pixel capture is active.
    pub gpu_live: bool,
    /// Whether Windows DWM thumbnail fallback capture is active.
    pub dwm_fallback: bool,
    /// Monitor index hosting this copy.
    pub monitor: u8,
    /// Active render scale percentage (`50..=100`).
    pub render_scale: u8,
}

/// Minimum interval between telemetry samples (~2 Hz).
pub const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
/// Sampling interval in seconds as `f32`.
pub const SAMPLE_SECS: f32 = 0.5;
pub(crate) const HISTORY_LEN: usize = 60;

/// In-Game Performance HUD detail preset (inspired by RTSS / MangoHud).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PerfHudMode {
    /// HUD hidden.
    #[default]
    Off,
    /// FPS and frametime only.
    Minimal,
    /// FPS, 1% low, GPU/CPU, and RAM.
    Compact,
    /// Full metrics including resolution, render scale, and pacing jitter.
    Full,
}

impl PerfHudMode {
    /// All HUD modes in cycle order.
    pub const ALL: [PerfHudMode; 4] = [
        PerfHudMode::Off,
        PerfHudMode::Minimal,
        PerfHudMode::Compact,
        PerfHudMode::Full,
    ];

    /// Parses a persisted preference string into a [`PerfHudMode`].
    pub fn from_pref(s: &str) -> Self {
        let s = s.trim();
        if s.eq_ignore_ascii_case("minimal") || s.eq_ignore_ascii_case("min") {
            Self::Minimal
        } else if s.eq_ignore_ascii_case("compact") {
            Self::Compact
        } else if s.eq_ignore_ascii_case("full") || s.eq_ignore_ascii_case("detailed") {
            Self::Full
        } else {
            Self::Off
        }
    }

    /// Returns the persisted preference string for this mode.
    pub fn as_pref(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Compact => "compact",
            Self::Full => "full",
        }
    }

    /// Advances to the next HUD mode in cycle order.
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Minimal,
            Self::Minimal => Self::Compact,
            Self::Compact => Self::Full,
            Self::Full => Self::Off,
        }
    }

    /// Localized display label for this HUD mode.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => t!("common.off"),
            Self::Minimal => t!("perf.hud_minimal"),
            Self::Compact => t!("perf.hud_compact"),
            Self::Full => t!("perf.hud_full"),
        }
    }
}

/// 1-click live split-screen performance tuning presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfPreset {
    /// Native resolution and uncapped pacing.
    Native,
    /// Balanced quality and frame-pacing headroom.
    Balanced,
    /// Maximum FPS and responsiveness.
    Performance,
    /// Lower power draw and fan noise.
    Quiet,
}

impl PerfPreset {
    /// All performance presets in display order.
    pub const ALL: [PerfPreset; 4] = [
        PerfPreset::Native,
        PerfPreset::Balanced,
        PerfPreset::Performance,
        PerfPreset::Quiet,
    ];

    /// Localized display label for this preset.
    pub fn label(self) -> &'static str {
        match self {
            Self::Native => t!("perf.preset_native"),
            Self::Balanced => t!("perf.preset_balanced"),
            Self::Performance => t!("perf.preset_performance"),
            Self::Quiet => t!("perf.preset_quiet"),
        }
    }

    /// Localized tooltip explaining what this preset changes.
    pub fn tip(self) -> &'static str {
        match self {
            Self::Native => t!("perf.preset_native_tip"),
            Self::Balanced => t!("perf.preset_balanced_tip"),
            Self::Performance => t!("perf.preset_performance_tip"),
            Self::Quiet => t!("perf.preset_quiet_tip"),
        }
    }
}

/// How a copy's frames currently reach the compositor window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureKind {
    /// Zero-copy GPU shared texture / DMA-BUF capture.
    GpuShared,
    /// Windows DWM thumbnail fallback capture.
    DwmFallback,
    /// Host-composited pixel/Vulkan copy path.
    PixelCopy,
    /// Copy is still starting up or has no frames yet.
    Starting,
}

impl CaptureKind {
    /// Localized display label for this capture path.
    pub fn label(self) -> &'static str {
        match self {
            CaptureKind::GpuShared => t!("perf.capture_gpu"),
            CaptureKind::DwmFallback => t!("perf.capture_dwm"),
            CaptureKind::PixelCopy => t!("perf.capture_pixel"),
            CaptureKind::Starting => t!("studio.starting"),
        }
    }
}

/// Live telemetry for one running game copy.
#[derive(Clone, Debug, PartialEq)]
pub struct CopyPerf {
    /// Zero-based player slot index.
    pub index: usize,
    /// Display name for this player copy.
    pub name: String,
    /// Primary game process ID.
    pub pid: u32,
    /// Whether this game copy has exited.
    pub gone: bool,
    /// Current average frames per second.
    pub fps: f32,
    /// Current average frame time in milliseconds.
    pub frame_ms: f32,
    /// True 1% Low FPS (derived from hook-side per-frame P99 when available, else recent history).
    pub fps_1pct_low: f32,
    /// 99th-percentile frame time in ms.
    pub frame_ms_p99: f32,
    /// Mean absolute frame-time jitter in ms (RTSS pacing stability metric).
    pub pacing_jitter_ms: f32,
    /// Whether `fps_1pct_low`/`pacing_jitter_ms` came from a hook-side `RingPerfSummary`
    /// rather than host-side FPS history estimates.
    pub has_ring_perf: bool,
    /// Per-copy CPU utilization percentage (`0..=100`).
    pub cpu_pct: f32,
    /// Per-player GPU engine utilization % (`None` when OS driver does not report per-process GPU time).
    pub gpu_pct: Option<f32>,
    /// Per-player dedicated VRAM usage in MiB (`None` when unavailable).
    pub vram_mib: Option<u32>,
    /// Working set / resident RAM usage in MiB.
    pub ram_mib: u32,
    /// Active OS thread count for this copy.
    pub threads: u32,
    /// Active frame capture path reaching the compositor.
    pub capture: CaptureKind,
    /// Rendering API label (e.g. `"d3d11"`, `"vulkan"`).
    pub api: String,
    /// Current render viewport size `(width, height)` in pixels.
    pub viewport: (u32, u32),
    /// Effective resolution scale % currently active for this player (`50..=100`).
    pub render_scale: u8,
    /// Monitor index hosting this copy.
    pub monitor: u8,
    /// Refresh rate (Hz) of the monitor hosting this copy.
    pub monitor_hz: u32,
    /// Recent FPS samples (up to 60 samples at ~2 Hz) for live sparkline visualization.
    pub fps_history: Vec<f32>,
    /// Recent frame-time samples in ms (up to 60 samples at ~2 Hz) for RTSS-style frametime graphs.
    pub frame_ms_history: Vec<f32>,
}

/// Host system, CPU, GPU, VRAM, and RAM telemetry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemPerf {
    /// Total logical CPU cores reported by the OS.
    pub logical_cores: u32,
    /// Total system-wide CPU utilization (0..100%).
    pub cpu_pct: f32,
    /// Total system-wide GPU utilization (0..100%), when reported by the OS/driver.
    pub gpu_pct: Option<f32>,
    /// Friendly GPU adapter name (e.g. "NVIDIA GeForce RTX 4080").
    pub gpu_name: String,
    /// GPU temperature in Celsius when available.
    pub gpu_temp_c: Option<f32>,
    /// GPU board power draw in Watts when available (Linux hwmon / NVML).
    pub gpu_power_w: Option<f32>,
    /// System RAM currently in use in MiB.
    pub ram_used_mib: u32,
    /// Total system RAM installed in MiB.
    pub ram_total_mib: u32,
    /// Dedicated GPU VRAM currently in use in MiB.
    pub vram_used_mib: u32,
    /// Dedicated GPU VRAM budget reported by the driver in MiB.
    pub vram_budget_mib: u32,
    /// Target compositor refresh rate in Hz.
    pub target_hz: u32,
    /// Recent system CPU % samples (up to 60 at ~2 Hz).
    pub cpu_history: Vec<f32>,
    /// Recent system GPU % samples (up to 60 at ~2 Hz).
    pub gpu_history: Vec<f32>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct GpuSystemSample {
    pub gpu_name: String,
    pub gpu_pct: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_power_w: Option<f32>,
    pub vram_used_mib: u32,
    pub vram_budget_mib: u32,
}

/// Complete telemetry snapshot rendered by the `Performance` tab & pane HUDs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerfSnapshot {
    /// Per-copy telemetry entries in slot order.
    pub copies: Vec<CopyPerf>,
    /// Aggregate host system telemetry.
    pub system: SystemPerf,
    /// Active debounced diagnostic callouts.
    pub issues: Vec<crate::diag::PerfIssue>,
}

#[cfg(test)]
mod tests {
    use super::PerfHudMode;

    #[test]
    fn hud_mode_from_pref_matches_case_insensitively() {
        assert_eq!(PerfHudMode::from_pref("minimal"), PerfHudMode::Minimal);
        assert_eq!(PerfHudMode::from_pref("  MiN\t"), PerfHudMode::Minimal);
        assert_eq!(PerfHudMode::from_pref("COMPACT"), PerfHudMode::Compact);
        assert_eq!(PerfHudMode::from_pref("Full"), PerfHudMode::Full);
        assert_eq!(PerfHudMode::from_pref("DeTaIlEd"), PerfHudMode::Full);
        assert_eq!(PerfHudMode::from_pref("off"), PerfHudMode::Off);
        assert_eq!(PerfHudMode::from_pref("füll"), PerfHudMode::Off);
        assert_eq!(PerfHudMode::from_pref(""), PerfHudMode::Off);
    }
}
