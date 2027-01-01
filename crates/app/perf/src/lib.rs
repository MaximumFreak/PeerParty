//! Live split-screen performance telemetry, frame-pacing diagnostics, and RTSS-class
//! tuning controls for the unified shell's `Performance` tab and optional in-game HUD.
//!
//! Sampling runs ONLY while the `Performance` tab, Shell UI, or In-Game Performance HUD
//! is active, throttled to ~2 Hz (`SAMPLE_INTERVAL = 500 ms`) on the host process so
//! games pay zero monitoring overhead. Windows APIs load strictly from System32
//! (`LOAD_LIBRARY_SEARCH_SYSTEM32`); Linux reads `/proc`, `/sys/class/drm`, `hwmon`,
//! and optional `libnvidia-ml.so.1`.

#![deny(clippy::undocumented_unsafe_blocks)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod hud;
#[cfg(any(unix, test))]
mod linux;
#[cfg(windows)]
mod win;

mod affinity;
mod diag;
mod monitor;
mod pacer;
mod platform;
#[cfg(test)]
mod tests;
mod types;
mod worker;

#[cfg(windows)]
pub use affinity::disable_background_throttling;
#[cfg(unix)]
pub use affinity::{apply_cpu_affinity_pid, format_proton_cpu_topology, slot_cpu_partition};
pub use affinity::{apply_cpu_balance_live_pids, apply_priority_boost_live_pids};
pub use diag::{DiagContext, IssueKind, IssueSeverity, PerfFix, PerfIssue, diagnose_issues};
pub use monitor::PerfMonitor;
#[cfg(test)]
use monitor::classify_capture;
pub use pacer::{AutoFairPacer, AutoPaceChange};
pub(crate) use types::GpuSystemSample;
pub use types::{
    CaptureKind, CopyPerf, PerfHudMode, PerfInstanceInput, PerfPreset, PerfSnapshot,
    SAMPLE_INTERVAL, SAMPLE_SECS, SampleMode, SystemPerf,
};
pub use worker::{BackgroundPerfMonitor, PerfSampleRequest};
