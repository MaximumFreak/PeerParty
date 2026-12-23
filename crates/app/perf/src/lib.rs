//! Live split-screen performance telemetry, frame-pacing diagnostics, and RTSS-class
//! tuning controls for the unified shell's `Performance` tab and optional in-game HUD.
//!
//! Sampling runs ONLY while the `Performance` tab, Shell UI, or In-Game Performance HUD
//! is active, throttled to ~2 Hz (`SAMPLE_INTERVAL = 500 ms`) on the host process so
//! games pay zero monitoring overhead. Windows APIs load strictly from System32
//! (`LOAD_LIBRARY_SEARCH_SYSTEM32`); Linux reads `/proc`, `/sys/class/drm`, `hwmon`,
//! and optional `libnvidia-ml.so.1`.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]

pub mod hud;
#[cfg(any(unix, test))]
mod linux;
#[cfg(windows)]
mod win;

mod affinity;
mod diag;
mod pacer;
#[cfg(test)]
mod tests;
mod worker;

pub use affinity::*;
pub use diag::{DiagContext, IssueKind, IssueSeverity, PerfFix, PerfIssue, diagnose_issues};
pub use pacer::{AutoFairPacer, AutoPaceChange};
pub use worker::{BackgroundPerfMonitor, PerfSampleRequest};

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use diag::IssueTracker;
use peerparty_rt::t;

/// Controls how much OS telemetry [`PerfMonitor::sample_with_mode`] collects.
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

/// Lightweight per-copy snapshot passed into [`PerfMonitor::sample`].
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
const HISTORY_LEN: usize = 60;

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
        match s.trim().to_ascii_lowercase().as_str() {
            "minimal" | "min" => Self::Minimal,
            "compact" => Self::Compact,
            "full" | "detailed" => Self::Full,
            _ => Self::Off,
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
    pub issues: Vec<PerfIssue>,
}

#[derive(Clone, Copy)]
struct PrevSample {
    pid: u32,
    at: Instant,
    generation: u32,
    seq: u32,
    cpu_100ns: Option<u64>,
}

/// Stateful ~2 Hz sampler tracking deltas across ticks for smooth FPS, CPU, GPU, and VRAM readings.
#[derive(Default)]
pub struct PerfMonitor {
    last_at: Option<Instant>,
    last_mode: SampleMode,
    prev_sys_cpu: Option<(u64, u64)>,
    sys_cpu_pct: f32,
    sys_cpu_history: VecDeque<f32>,
    sys_gpu_history: VecDeque<f32>,
    prev: HashMap<usize, PrevSample>,
    fps_history: HashMap<usize, VecDeque<f32>>,
    ft_history: HashMap<usize, VecDeque<f32>>,
    #[cfg(windows)]
    gpu: win::PlatformGpuSampler,
    #[cfg(unix)]
    gpu: linux::PlatformGpuSampler,
    issue_tracker: IssueTracker,
    snapshot: PerfSnapshot,
}

impl PerfMonitor {
    /// Returns the most recently captured telemetry snapshot.
    pub fn snapshot(&self) -> &PerfSnapshot {
        &self.snapshot
    }

    /// Refreshes the full snapshot if `SAMPLE_INTERVAL` has elapsed (or if never sampled yet).
    pub fn sample(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
    ) -> &PerfSnapshot {
        self.sample_with_mode(instances, target_hz, monitor_hz, diag, SampleMode::Full)
    }

    /// Refreshes the snapshot in `mode` if `SAMPLE_INTERVAL` has elapsed, instance count
    /// changed, or `mode` upgraded from [`SampleMode::SystemOnly`] to [`SampleMode::Full`].
    pub fn sample_with_mode(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
        mode: SampleMode,
    ) -> &PerfSnapshot {
        self.sample_with_mode_at(instances, target_hz, monitor_hz, diag, mode, Instant::now())
    }

    pub(crate) fn sample_with_mode_at(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
        mode: SampleMode,
        now: Instant,
    ) -> &PerfSnapshot {
        let upgrading_mode = mode == SampleMode::Full && self.last_mode == SampleMode::SystemOnly;
        if !upgrading_mode
            && self
                .last_at
                .is_some_and(|t| now.saturating_duration_since(t) < SAMPLE_INTERVAL)
            && self.snapshot.copies.len() == instances.len()
        {
            return &self.snapshot;
        }
        self.sample_now(instances, target_hz, monitor_hz, diag, mode, now)
    }

    /// Always performs a fresh sample immediately (used by [`BackgroundPerfMonitor`], which
    /// already throttles submissions to `SAMPLE_INTERVAL` on the calling thread).
    pub(crate) fn sample_unthrottled(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
        mode: SampleMode,
    ) -> &PerfSnapshot {
        self.sample_now(instances, target_hz, monitor_hz, diag, mode, Instant::now())
    }

    fn sample_now(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
        mode: SampleMode,
        now: Instant,
    ) -> &PerfSnapshot {
        self.last_at = Some(now);
        self.last_mode = mode;
        let logical_cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let (ram_used_mib, ram_total_mib) = query_system_ram_mib();
        self.update_system_cpu();

        let platform = self.sample_platform(instances, mode, now);
        if let Some(gp) = platform.gpu_sys.gpu_pct {
            push_history(&mut self.sys_gpu_history, gp);
        }

        let system = SystemPerf {
            logical_cores,
            cpu_pct: self.sys_cpu_pct,
            gpu_pct: platform.gpu_sys.gpu_pct,
            gpu_name: platform.gpu_sys.gpu_name.clone(),
            gpu_temp_c: platform.gpu_sys.gpu_temp_c,
            gpu_power_w: platform.gpu_sys.gpu_power_w,
            ram_used_mib,
            ram_total_mib,
            vram_used_mib: platform.gpu_sys.vram_used_mib,
            vram_budget_mib: platform.gpu_sys.vram_budget_mib,
            target_hz: target_hz.max(30),
            cpu_history: self.sys_cpu_history.iter().copied().collect(),
            gpu_history: self.sys_gpu_history.iter().copied().collect(),
        };

        let mut copies = Vec::with_capacity(instances.len());
        self.prev.retain(|&idx, _| idx < instances.len());
        self.fps_history.retain(|&idx, _| idx < instances.len());
        self.ft_history.retain(|&idx, _| idx < instances.len());
        let mut proc_threads = platform.proc_threads;
        for (i, inst) in instances.iter().enumerate() {
            copies.push(self.sample_copy(
                i,
                inst,
                mode,
                now,
                logical_cores,
                target_hz,
                monitor_hz,
                &mut proc_threads,
                &platform.proc_groups,
            ));
        }

        let issues = if mode == SampleMode::Full {
            let raw_issues = diagnose_issues(&copies, &system, diag);
            self.issue_tracker.update(raw_issues)
        } else {
            Vec::new()
        };
        self.snapshot = PerfSnapshot {
            copies,
            system,
            issues,
        };
        &self.snapshot
    }

    fn update_system_cpu(&mut self) {
        if let Some((idle, total)) = query_system_cpu_ticks() {
            if let Some((prev_idle, prev_total)) = self.prev_sys_cpu {
                let d_total = total.saturating_sub(prev_total);
                let d_idle = idle.saturating_sub(prev_idle);
                if d_total > 0 {
                    let busy = d_total.saturating_sub(d_idle) as f64;
                    self.sys_cpu_pct = ((busy / d_total as f64) * 100.0) as f32;
                    self.sys_cpu_pct = self.sys_cpu_pct.clamp(0.0, 100.0);
                }
            }
            self.prev_sys_cpu = Some((idle, total));
        }
        push_history(&mut self.sys_cpu_history, self.sys_cpu_pct);
    }

    fn sample_platform(
        &mut self,
        instances: &[PerfInstanceInput],
        mode: SampleMode,
        now: Instant,
    ) -> PlatformBatch {
        #[cfg(windows)]
        let (gpu_sys, proc_threads) = if mode == SampleMode::Full {
            let pids: Vec<u32> = instances
                .iter()
                .filter(|i| !i.gone && i.pid != 0)
                .map(|i| i.pid)
                .collect();
            (self.gpu.sample(&pids, now), win::query_thread_counts())
        } else {
            (self.gpu.sample(&[], now), HashMap::new())
        };
        #[cfg(not(windows))]
        let proc_threads = HashMap::new();

        #[cfg(unix)]
        let (gpu_sys, proc_groups) = if mode == SampleMode::Full {
            let launch_pids: Vec<u32> = instances
                .iter()
                .filter(|i| !i.gone)
                .map(|i| {
                    if i.launch_pid != 0 {
                        i.launch_pid
                    } else {
                        i.pid
                    }
                })
                .filter(|&p| p != 0)
                .collect();
            let groups = linux::query_process_groups(&launch_pids);
            let gpu = self.gpu.sample_groups(&groups, now, mode);
            (gpu, groups)
        } else {
            let empty = HashMap::new();
            let gpu = self.gpu.sample_groups(&empty, now, mode);
            (gpu, empty)
        };
        #[cfg(not(unix))]
        let proc_groups = HashMap::new();

        #[cfg(not(any(windows, unix)))]
        let gpu_sys = GpuSystemSample::default();

        PlatformBatch {
            gpu_sys,
            proc_threads,
            proc_groups,
        }
    }

    fn sample_copy(
        &mut self,
        i: usize,
        inst: &PerfInstanceInput,
        mode: SampleMode,
        now: Instant,
        logical_cores: u32,
        target_hz: u32,
        monitor_hz: &[u32],
        proc_threads: &mut HashMap<u32, u32>,
        proc_groups: &HashMap<u32, (u64, u32, u32, Vec<u32>)>,
    ) -> CopyPerf {
        let name = inst.name.clone();
        #[cfg(unix)]
        let stat_pid = if inst.launch_pid != 0 {
            inst.launch_pid
        } else {
            inst.pid
        };
        #[cfg(not(unix))]
        let stat_pid = inst.pid;

        let ring_perf = inst.ring_perf;
        let (generation, seq) = (inst.generation, inst.seq);
        let (cpu_100ns, ram_mib, threads, gpu_pct, vram_mib) =
            self.query_copy_stats(inst, mode, stat_pid, proc_threads, proc_groups);

        let (fps, cpu_pct, short_dt) =
            self.compute_rates(i, stat_pid, now, generation, seq, cpu_100ns, logical_cores);
        let frame_ms = if short_dt {
            self.snapshot
                .copies
                .get(i)
                .filter(|c| !c.gone)
                .map_or(0.0, |c| c.frame_ms)
        } else if fps >= 0.5 {
            ring_perf.map_or(1000.0 / fps, |rp| rp.avg_ms)
        } else {
            0.0
        };

        let (fps_history, frame_ms_history) = self.update_copy_history(
            i, inst.gone, stat_pid, short_dt, now, generation, seq, cpu_100ns, fps, frame_ms,
        );
        let (fps_1pct_low, frame_ms_p99, pacing_jitter_ms) =
            compute_pacing(fps, frame_ms, ring_perf, &fps_history);

        let capture = classify_capture(
            inst.gone,
            inst.gpu_live,
            inst.dwm_fallback,
            inst.has_surface,
            cfg!(unix),
        );
        let monitor = inst.monitor;
        let copy_hz = monitor_hz
            .get(usize::from(monitor))
            .copied()
            .unwrap_or(target_hz)
            .max(30);
        CopyPerf {
            index: i,
            name,
            pid: inst.pid,
            gone: inst.gone,
            fps,
            frame_ms,
            fps_1pct_low,
            frame_ms_p99,
            pacing_jitter_ms,
            cpu_pct,
            gpu_pct,
            vram_mib,
            ram_mib,
            threads,
            capture,
            api: inst.api.clone(),
            viewport: inst.viewport,
            render_scale: inst.render_scale,
            monitor,
            monitor_hz: copy_hz,
            fps_history,
            frame_ms_history,
        }
    }

    fn query_copy_stats(
        &self,
        inst: &PerfInstanceInput,
        mode: SampleMode,
        stat_pid: u32,
        proc_threads: &mut HashMap<u32, u32>,
        proc_groups: &HashMap<u32, (u64, u32, u32, Vec<u32>)>,
    ) -> (Option<u64>, u32, u32, Option<f32>, Option<u32>) {
        if mode == SampleMode::SystemOnly || inst.gone || stat_pid == 0 {
            return (None, 0, 0, None, None);
        }
        #[cfg(windows)]
        {
            let _ = proc_groups;
            let (cpu, ram, st_t) = win::query_process_cpu_ram_threads(stat_pid);
            let thr = if st_t > 0 {
                st_t
            } else {
                proc_threads.remove(&stat_pid).unwrap_or(0)
            };
            (
                Some(cpu),
                ram,
                thr,
                self.gpu.process_gpu_pct(stat_pid),
                self.gpu.process_vram_mib(stat_pid),
            )
        }
        #[cfg(unix)]
        {
            let _ = proc_threads;
            let (cpu, ram, thr) = proc_groups
                .get(&stat_pid)
                .map_or((0, 0, 0), |&(c, r, t, _)| (c, r, t));
            (
                Some(cpu),
                ram,
                thr,
                self.gpu.process_gpu_pct(stat_pid),
                self.gpu.process_vram_mib(stat_pid),
            )
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (proc_threads, proc_groups);
            (None, 0, 0, None, None)
        }
    }

    fn compute_rates(
        &self,
        i: usize,
        stat_pid: u32,
        now: Instant,
        generation: u32,
        seq: u32,
        cpu_100ns: Option<u64>,
        logical_cores: u32,
    ) -> (f32, f32, bool) {
        let mut fps = 0.0f32;
        let mut cpu_pct = 0.0f32;
        let mut short_dt = false;
        if let Some(prev) = self.prev.get(&i).copied()
            && prev.pid == stat_pid
        {
            let dt = now.saturating_duration_since(prev.at).as_secs_f32();
            if dt >= 0.05 {
                if generation != 0 && generation == prev.generation {
                    let dp = seq.wrapping_sub(prev.seq) & 0xff_ffff;
                    if dp < 0x80_0000 {
                        fps = (dp as f32 / dt).clamp(0.0, 999.0);
                    }
                }
                if let (Some(curr_cpu), Some(prev_cpu)) = (cpu_100ns, prev.cpu_100ns) {
                    let dcpu = curr_cpu.saturating_sub(prev_cpu) as f64;
                    let pct = (dcpu / 10_000_000.0)
                        / (f64::from(dt) * f64::from(logical_cores.max(1)))
                        * 100.0;
                    cpu_pct = (pct as f32).clamp(0.0, 100.0);
                }
            } else {
                short_dt = true;
                if let Some(prev_copy) = self.snapshot.copies.get(i).filter(|c| !c.gone) {
                    fps = prev_copy.fps;
                    cpu_pct = prev_copy.cpu_pct;
                }
            }
        }
        (fps, cpu_pct, short_dt)
    }

    fn update_copy_history(
        &mut self,
        i: usize,
        gone: bool,
        stat_pid: u32,
        short_dt: bool,
        now: Instant,
        generation: u32,
        seq: u32,
        cpu_100ns: Option<u64>,
        fps: f32,
        frame_ms: f32,
    ) -> (Vec<f32>, Vec<f32>) {
        let prev_pid = self.prev.get(&i).map(|p| p.pid);
        if !gone && stat_pid != 0 {
            if short_dt {
                if let Some(prev) = self.prev.get_mut(&i)
                    && prev.cpu_100ns.is_none()
                    && cpu_100ns.is_some()
                {
                    prev.cpu_100ns = cpu_100ns;
                }
            } else {
                self.prev.insert(
                    i,
                    PrevSample {
                        pid: stat_pid,
                        at: now,
                        generation,
                        seq,
                        cpu_100ns,
                    },
                );
                let f_hist = self.fps_history.entry(i).or_default();
                let ft_hist = self.ft_history.entry(i).or_default();
                if prev_pid.is_some_and(|p| p != stat_pid) {
                    f_hist.clear();
                    ft_hist.clear();
                }
                if fps >= 0.5 || !f_hist.is_empty() {
                    push_history(f_hist, fps);
                    push_history(ft_hist, if frame_ms > 0.0 { frame_ms } else { 0.0 });
                }
            }
        } else {
            self.prev.remove(&i);
            self.fps_history.remove(&i);
            self.ft_history.remove(&i);
        }
        let fps_history: Vec<f32> = self
            .fps_history
            .get(&i)
            .map(|h| h.iter().copied().collect())
            .unwrap_or_default();
        let frame_ms_history: Vec<f32> = self
            .ft_history
            .get(&i)
            .map(|h| h.iter().copied().collect())
            .unwrap_or_default();
        (fps_history, frame_ms_history)
    }
}

struct PlatformBatch {
    gpu_sys: GpuSystemSample,
    proc_threads: HashMap<u32, u32>,
    proc_groups: HashMap<u32, (u64, u32, u32, Vec<u32>)>,
}

fn compute_pacing(
    fps: f32,
    frame_ms: f32,
    ring_perf: Option<peerparty_protocol::frame_ring::RingPerfSummary>,
    fps_history: &[f32],
) -> (f32, f32, f32) {
    if fps < 0.5 {
        return (0.0, 0.0, 0.0);
    }
    if let Some(rp) = ring_perf {
        let p99 = rp.p99_ms.max(frame_ms);
        let low = if p99 > 0.1 {
            (1000.0 / p99).min(fps)
        } else {
            fps
        };
        (low, p99, rp.jitter_ms)
    } else {
        let low = estimate_1pct_low(fps_history, fps);
        let p99 = if low >= 0.5 { 1000.0 / low } else { frame_ms };
        (low, p99, 0.0)
    }
}

fn push_history(q: &mut VecDeque<f32>, val: f32) {
    if q.len() >= HISTORY_LEN {
        q.pop_front();
    }
    q.push_back(val);
}

fn estimate_1pct_low(history: &[f32], current_fps: f32) -> f32 {
    let mut live: Vec<f32> = history.iter().copied().filter(|&v| v >= 0.5).collect();
    if live.len() < 3 {
        return current_fps;
    }
    live.sort_by(|a, b| a.total_cmp(b));
    // 5th percentile across 2 Hz samples approximates the 1% low floor when hook summary isn't populated.
    let idx = (live.len() / 20).min(live.len() - 1);
    live[idx].min(current_fps)
}

fn query_system_cpu_ticks() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        win::query_system_cpu_ticks()
    }
    #[cfg(unix)]
    {
        linux::query_system_cpu_ticks()
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

fn query_system_ram_mib() -> (u32, u32) {
    #[cfg(windows)]
    {
        win::query_system_ram_mib()
    }
    #[cfg(unix)]
    {
        linux::query_system_ram_mib()
    }
    #[cfg(not(any(windows, unix)))]
    {
        (0, 0)
    }
}

/// Classifies a copy's active capture path without falsely flagging loading panes as
/// `DwmFallback` just because their window/viewport exists.
fn classify_capture(
    gone: bool,
    gpu_live: bool,
    dwm_fallback: bool,
    has_surface: bool,
    is_unix: bool,
) -> CaptureKind {
    if gone {
        CaptureKind::Starting
    } else if gpu_live {
        if is_unix {
            CaptureKind::PixelCopy
        } else {
            CaptureKind::GpuShared
        }
    } else if dwm_fallback {
        CaptureKind::DwmFallback
    } else if has_surface {
        CaptureKind::GpuShared
    } else {
        CaptureKind::Starting
    }
}
