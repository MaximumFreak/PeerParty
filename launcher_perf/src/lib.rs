//! Live split-screen performance telemetry, frame-pacing diagnostics, and RTSS-class
//! tuning controls for the unified shell's `Performance` tab and optional in-game HUD.
//!
//! Sampling runs ONLY while the `Performance` tab, Shell UI, or In-Game Performance HUD
//! is active, throttled to ~2 Hz (`SAMPLE_INTERVAL = 500 ms`) on the host process so
//! games pay zero monitoring overhead. Windows APIs load strictly from System32
//! (`LOAD_LIBRARY_SEARCH_SYSTEM32`); Linux reads `/proc`, `/sys/class/drm`, `hwmon`,
//! and optional `libnvidia-ml.so.1`.

pub mod hud;
#[cfg(any(unix, test))]
mod linux;
#[cfg(windows)]
mod win;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use peerparty_launcher_rt::t;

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
    pub name: String,
    pub pid: u32,
    pub launch_pid: u32,
    pub gone: bool,
    pub generation: u32,
    pub seq: u32,
    pub ring_perf: Option<peerparty_protocol::frame_ring::RingPerfSummary>,
    pub has_surface: bool,
    pub api: String,
    pub viewport: (u32, u32),
    pub gpu_live: bool,
    pub dwm_fallback: bool,
    pub monitor: u8,
    pub render_scale: u8,
}

pub const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
pub const SAMPLE_SECS: f32 = 0.5;
const HISTORY_LEN: usize = 60;

/// In-Game Performance HUD detail preset (inspired by RTSS / MangoHud).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PerfHudMode {
    #[default]
    Off,
    Minimal,
    Compact,
    Full,
}

impl PerfHudMode {
    pub const ALL: [PerfHudMode; 4] = [
        PerfHudMode::Off,
        PerfHudMode::Minimal,
        PerfHudMode::Compact,
        PerfHudMode::Full,
    ];

    pub fn from_pref(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "minimal" | "min" => Self::Minimal,
            "compact" => Self::Compact,
            "full" | "detailed" => Self::Full,
            _ => Self::Off,
        }
    }

    pub fn as_pref(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Compact => "compact",
            Self::Full => "full",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Minimal,
            Self::Minimal => Self::Compact,
            Self::Compact => Self::Full,
            Self::Full => Self::Off,
        }
    }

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
    Native,
    Balanced,
    Performance,
    Quiet,
}

impl PerfPreset {
    pub const ALL: [PerfPreset; 4] = [
        PerfPreset::Native,
        PerfPreset::Balanced,
        PerfPreset::Performance,
        PerfPreset::Quiet,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Native => t!("perf.preset_native"),
            Self::Balanced => t!("perf.preset_balanced"),
            Self::Performance => t!("perf.preset_performance"),
            Self::Quiet => t!("perf.preset_quiet"),
        }
    }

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
    GpuShared,
    DwmFallback,
    PixelCopy,
    Starting,
}

impl CaptureKind {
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
    pub index: usize,
    pub name: String,
    pub pid: u32,
    pub gone: bool,
    pub fps: f32,
    pub frame_ms: f32,
    /// True 1% Low FPS (derived from hook-side per-frame P99 when available, else recent history).
    pub fps_1pct_low: f32,
    /// 99th-percentile frame time in ms.
    pub frame_ms_p99: f32,
    /// Mean absolute frame-time jitter in ms (RTSS pacing stability metric).
    pub pacing_jitter_ms: f32,
    pub cpu_pct: f32,
    /// Per-player GPU engine utilization % (`None` when OS driver does not report per-process GPU time).
    pub gpu_pct: Option<f32>,
    /// Per-player dedicated VRAM usage in MiB (`None` when unavailable).
    pub vram_mib: Option<u32>,
    pub ram_mib: u32,
    pub threads: u32,
    pub capture: CaptureKind,
    pub api: String,
    pub viewport: (u32, u32),
    /// Effective resolution scale % currently active for this player (`50..=100`).
    pub render_scale: u8,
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
    pub ram_used_mib: u32,
    pub ram_total_mib: u32,
    pub vram_used_mib: u32,
    pub vram_budget_mib: u32,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueSeverity {
    Info,
    Warning,
}

/// Stable diagnostic category used for hysteresis tracking and UI identity so notices
/// never shift widget IDs or jump around when telemetry fluctuates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IssueKind {
    UnevenFps,
    HighVram,
    GpuBottleneck,
    HighCpu,
    FrameStutter,
    DwmFallback,
}

impl IssueKind {
    const ALL: [IssueKind; 6] = [
        Self::UnevenFps,
        Self::HighVram,
        Self::GpuBottleneck,
        Self::HighCpu,
        Self::FrameStutter,
        Self::DwmFallback,
    ];
}

/// Consecutive ~2 Hz samples an issue must persist before surfacing (1.0 s) and remain
/// clear before dismissing (3.0 s), preventing threshold flicker in the Performance UI.
const ISSUE_SHOW_STREAK: u8 = 2;
const ISSUE_HIDE_STREAK: u8 = 6;

#[derive(Clone, Debug)]
struct TrackedIssue {
    active: bool,
    seen_streak: u8,
    clear_streak: u8,
    latest: PerfIssue,
}

/// Debounces raw `diagnose_issues` output across ~2 Hz samples so transient frame spikes
/// never flicker notices in and out.
#[derive(Default)]
struct IssueTracker {
    entries: HashMap<IssueKind, TrackedIssue>,
}

impl IssueTracker {
    fn update(&mut self, raw: Vec<PerfIssue>) -> Vec<PerfIssue> {
        let mut by_kind: HashMap<IssueKind, PerfIssue> =
            raw.into_iter().map(|i| (i.kind, i)).collect();
        for kind in IssueKind::ALL {
            if let Some(issue) = by_kind.remove(&kind) {
                let entry = self.entries.entry(kind).or_insert_with(|| TrackedIssue {
                    active: false,
                    seen_streak: 0,
                    clear_streak: 0,
                    latest: issue.clone(),
                });
                entry.seen_streak = entry.seen_streak.saturating_add(1);
                entry.clear_streak = 0;
                entry.latest = issue;
                if entry.seen_streak >= ISSUE_SHOW_STREAK {
                    entry.active = true;
                }
            } else if let Some(entry) = self.entries.get_mut(&kind) {
                entry.seen_streak = 0;
                if entry.active {
                    entry.clear_streak = entry.clear_streak.saturating_add(1);
                    if entry.clear_streak >= ISSUE_HIDE_STREAK {
                        self.entries.remove(&kind);
                    }
                } else {
                    self.entries.remove(&kind);
                }
            }
        }
        IssueKind::ALL
            .into_iter()
            .filter_map(|k| {
                self.entries
                    .get(&k)
                    .filter(|e| e.active)
                    .map(|e| e.latest.clone())
            })
            .collect()
    }
}

/// One-click live remediation action attached to a diagnostic callout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfFix {
    LockSharedFps(u16),
    SetRenderScale(u8),
    SetHalfRefresh,
    EnableVramBudget,
    EnableCpuBalance,
    EnablePriorityBoost,
}

impl PerfFix {
    pub fn label(self) -> String {
        match self {
            Self::LockSharedFps(fps) => t!("perf.fix_lock_fps", fps = fps),
            Self::SetRenderScale(pct) if pct == peerparty_protocol::session::RENDER_SCALE_AUTO => {
                format!("{} + CAS", t!("shell.fps_auto"))
            }
            Self::SetRenderScale(pct) => t!("perf.fix_scale", pct = pct),
            Self::SetHalfRefresh => t!("perf.fix_half_refresh").to_string(),
            Self::EnableVramBudget => t!("perf.fix_vram_budget").to_string(),
            Self::EnableCpuBalance => t!("perf.fix_cpu_balance").to_string(),
            Self::EnablePriorityBoost => t!("perf.fix_priority").to_string(),
        }
    }
}

/// An actionable diagnostic callout shown in the `Performance` tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerfIssue {
    pub kind: IssueKind,
    pub severity: IssueSeverity,
    pub title: String,
    pub detail: String,
    pub fix: Option<PerfFix>,
}

/// Session flags passed into diagnostics so auto-fix buttons never suggest already-enabled options.
#[derive(Clone, Copy, Debug, Default)]
pub struct DiagContext {
    pub vram_budget_on: bool,
    pub cpu_balance_on: bool,
    pub priority_boost_on: bool,
    pub render_scale: u8,
}

/// Complete telemetry snapshot rendered by the `Performance` tab & pane HUDs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerfSnapshot {
    pub copies: Vec<CopyPerf>,
    pub system: SystemPerf,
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
        let now = Instant::now();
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

        // System-wide CPU %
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

        // Platform-specific GPU + per-process stats batch.
        #[cfg(windows)]
        let (gpu_sys, mut proc_threads) = if mode == SampleMode::Full {
            let pids: Vec<u32> = instances
                .iter()
                .filter(|i| !i.gone && i.pid != 0)
                .map(|i| i.pid)
                .collect();
            (self.gpu.sample(&pids, now), win::query_thread_counts())
        } else {
            (self.gpu.sample(&[], now), HashMap::new())
        };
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
        #[cfg(not(any(windows, unix)))]
        let gpu_sys = GpuSystemSample::default();

        if let Some(gp) = gpu_sys.gpu_pct {
            push_history(&mut self.sys_gpu_history, gp);
        }

        let system = SystemPerf {
            logical_cores,
            cpu_pct: self.sys_cpu_pct,
            gpu_pct: gpu_sys.gpu_pct,
            gpu_name: gpu_sys.gpu_name,
            gpu_temp_c: gpu_sys.gpu_temp_c,
            gpu_power_w: gpu_sys.gpu_power_w,
            ram_used_mib,
            ram_total_mib,
            vram_used_mib: gpu_sys.vram_used_mib,
            vram_budget_mib: gpu_sys.vram_budget_mib,
            target_hz: target_hz.max(30),
            cpu_history: self.sys_cpu_history.iter().copied().collect(),
            gpu_history: self.sys_gpu_history.iter().copied().collect(),
        };

        let mut copies = Vec::with_capacity(instances.len());
        self.prev.retain(|&idx, _| idx < instances.len());
        self.fps_history.retain(|&idx, _| idx < instances.len());
        self.ft_history.retain(|&idx, _| idx < instances.len());
        for (i, inst) in instances.iter().enumerate() {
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

            #[cfg(windows)]
            let (cpu_100ns, ram_mib, threads, gpu_pct, vram_mib) =
                if mode == SampleMode::SystemOnly || inst.gone || stat_pid == 0 {
                    (None, 0, 0, None, None)
                } else {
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
                };
            #[cfg(unix)]
            let (cpu_100ns, ram_mib, threads, gpu_pct, vram_mib) =
                if mode == SampleMode::SystemOnly || inst.gone || stat_pid == 0 {
                    (None, 0, 0, None, None)
                } else {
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
                };
            #[cfg(not(any(windows, unix)))]
            let (cpu_100ns, ram_mib, threads, gpu_pct, vram_mib) =
                (None::<u64>, 0u32, 0u32, None, None);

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

            let prev_pid = self.prev.get(&i).map(|p| p.pid);
            if !inst.gone && stat_pid != 0 {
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

            let (fps_1pct_low, frame_ms_p99, pacing_jitter_ms) = if fps >= 0.5 {
                if let Some(rp) = ring_perf {
                    let p99 = rp.p99_ms.max(frame_ms);
                    let low = if p99 > 0.1 {
                        (1000.0 / p99).min(fps)
                    } else {
                        fps
                    };
                    (low, p99, rp.jitter_ms)
                } else {
                    let low = estimate_1pct_low(&fps_history, fps);
                    let p99 = if low >= 0.5 { 1000.0 / low } else { frame_ms };
                    (low, p99, 0.0)
                }
            } else {
                (0.0, 0.0, 0.0)
            };

            let capture = classify_capture(
                inst.gone,
                inst.gpu_live,
                inst.dwm_fallback,
                inst.has_surface,
                cfg!(unix),
            );
            let api = inst.api.clone();
            let viewport = inst.viewport;
            let monitor = inst.monitor;
            let copy_hz = monitor_hz
                .get(usize::from(monitor))
                .copied()
                .unwrap_or(target_hz)
                .max(30);
            let render_scale = inst.render_scale;
            copies.push(CopyPerf {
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
                api,
                viewport,
                render_scale,
                monitor,
                monitor_hz: copy_hz,
                fps_history,
                frame_ms_history,
            });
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
}

/// Input bundle sent to the background `peerparty-perf` thread only when a new sample is due.
#[derive(Clone, Debug)]
pub struct PerfSampleRequest {
    pub instances: Vec<PerfInstanceInput>,
    pub target_hz: u32,
    pub monitor_hz: Vec<u32>,
    pub diag: DiagContext,
    pub mode: SampleMode,
}

struct WorkerState {
    pending: Option<PerfSampleRequest>,
    stop: bool,
}

struct WorkerShared {
    state: Mutex<WorkerState>,
    cvar: Condvar,
    latest: Mutex<(u64, Arc<PerfSnapshot>)>,
}

/// Non-blocking wrapper that runs [`PerfMonitor`] on a lazily spawned background thread
/// (`peerparty-perf`), publishing the latest [`Arc<PerfSnapshot>`] so the main input and
/// compositor thread never blocks on `/proc` walks, `read_link` FD scans,
/// `TH32CS_SNAPPROCESS`, or `D3DKMTQueryStatistics`.
pub struct BackgroundPerfMonitor {
    shared: Arc<WorkerShared>,
    worker: Option<std::thread::JoinHandle<()>>,
    last_submitted_at: Option<Instant>,
    last_submitted_mode: SampleMode,
    last_submitted_count: usize,
}

impl Default for BackgroundPerfMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundPerfMonitor {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(WorkerShared {
                state: Mutex::new(WorkerState {
                    pending: None,
                    stop: false,
                }),
                cvar: Condvar::new(),
                latest: Mutex::new((0, Arc::new(PerfSnapshot::default()))),
            }),
            worker: None,
            last_submitted_at: None,
            last_submitted_mode: SampleMode::Full,
            last_submitted_count: 0,
        }
    }

    /// Returns the most recently published telemetry snapshot without blocking.
    pub fn snapshot(&self) -> Arc<PerfSnapshot> {
        let guard = match self.shared.latest.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        Arc::clone(&guard.1)
    }

    /// Returns `(generation, snapshot)` where `generation` increments monotonically on each
    /// completed background sample (`0` before the first sample finishes).
    pub fn snapshot_with_gen(&self) -> (u64, Arc<PerfSnapshot>) {
        let guard = match self.shared.latest.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        (guard.0, Arc::clone(&guard.1))
    }

    /// True if a new background sample should be submitted for `(instance_count, mode)` at `now`.
    pub fn needs_sample(&self, instance_count: usize, mode: SampleMode, now: Instant) -> bool {
        if self.last_submitted_at.is_none() || self.last_submitted_count != instance_count {
            return true;
        }
        if mode == SampleMode::Full && self.last_submitted_mode == SampleMode::SystemOnly {
            return true;
        }
        self.last_submitted_at
            .is_some_and(|t| now.saturating_duration_since(t) >= SAMPLE_INTERVAL)
    }

    /// When the next periodic background sample is due (`None` if never sampled yet).
    pub fn next_sample_at(&self) -> Option<Instant> {
        self.last_submitted_at.map(|t| t + SAMPLE_INTERVAL)
    }

    /// Submits a background sample request if one is due, invoking `build_request` ONLY when
    /// a sample is actually needed so non-due ticks allocate zero `PerfInstanceInput`s or strings.
    /// Always returns the latest published `Arc<PerfSnapshot>` immediately without blocking.
    pub fn request_sample_if_due(
        &mut self,
        instance_count: usize,
        mode: SampleMode,
        build_request: impl FnOnce() -> PerfSampleRequest,
    ) -> Arc<PerfSnapshot> {
        self.request_sample_if_due_at(instance_count, mode, Instant::now(), build_request)
    }

    /// Same as [`Self::request_sample_if_due`] with an explicit timestamp (for deterministic tests).
    pub fn request_sample_if_due_at(
        &mut self,
        instance_count: usize,
        mode: SampleMode,
        now: Instant,
        build_request: impl FnOnce() -> PerfSampleRequest,
    ) -> Arc<PerfSnapshot> {
        if self.needs_sample(instance_count, mode, now) {
            self.ensure_worker();
            self.last_submitted_at = Some(now);
            self.last_submitted_mode = mode;
            self.last_submitted_count = instance_count;
            let req = build_request();
            {
                let mut guard = match self.shared.state.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                guard.pending = Some(req);
            }
            self.shared.cvar.notify_one();
        }
        self.snapshot()
    }

    #[cfg(test)]
    fn has_worker(&self) -> bool {
        self.worker.is_some()
    }

    fn ensure_worker(&mut self) {
        if self.worker.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new()
            .name("peerparty-perf".into())
            .spawn(move || perf_worker_loop(shared))
        {
            Ok(handle) => self.worker = Some(handle),
            Err(err) => {
                peerparty_launcher_rt::logging::shell_note(&format!(
                    "perf: failed to spawn peerparty-perf background thread: {err}"
                ));
            }
        }
    }
}

/// Maximum time [`BackgroundPerfMonitor::drop`] waits for an in-flight OS telemetry query
/// to finish before detaching the worker thread so session teardown never hangs.
const DROP_JOIN_WAIT: Duration = Duration::from_millis(500);

impl Drop for BackgroundPerfMonitor {
    fn drop(&mut self) {
        {
            let mut guard = match self.shared.state.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            guard.stop = true;
            guard.pending = None;
        }
        self.shared.cvar.notify_all();
        if let Some(handle) = self.worker.take() {
            let until = Instant::now() + DROP_JOIN_WAIT;
            while !handle.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

fn perf_worker_loop(shared: Arc<WorkerShared>) {
    let mut monitor = PerfMonitor::default();
    loop {
        let req = {
            let mut guard = match shared.state.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            loop {
                if guard.stop {
                    return;
                }
                if let Some(req) = guard.pending.take() {
                    break req;
                }
                guard = match shared.cvar.wait(guard) {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
            }
        };

        let snap = Arc::new(
            monitor
                .sample_unthrottled(
                    &req.instances,
                    req.target_hz,
                    &req.monitor_hz,
                    req.diag,
                    req.mode,
                )
                .clone(),
        );

        let mut latest = match shared.latest.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        latest.0 = latest.0.wrapping_add(1);
        latest.1 = snap;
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

/// Opts a Windows game process out of Windows 11 EcoQoS execution-speed and
/// timer-resolution background throttling so occluded split-screen panes keep
/// full scheduling and timer precision.
#[cfg(windows)]
pub fn disable_background_throttling(handle: windows_sys::Win32::Foundation::HANDLE) -> bool {
    win::disable_background_throttling(handle)
}

/// Computes the topology-aware physical-core CPU partition for copy `slot` of `count` on Unix.
#[cfg(unix)]
pub fn slot_cpu_partition(slot: usize, count: usize) -> Option<(Vec<usize>, usize)> {
    linux::slot_cpu_partition(slot, count)
}

/// Formats a logical CPU list as Proton's `PROTON_CPU_TOPOLOGY` value (`"<count>:<c0>,<c1>,..."`).
#[cfg(unix)]
pub fn format_proton_cpu_topology(cpus: &[usize]) -> Option<String> {
    linux::format_proton_cpu_topology(cpus)
}

/// Applies topology-aware physical-core CPU affinity to a newly spawned copy on Unix.
#[cfg(unix)]
pub fn apply_cpu_affinity_pid(pid: u32, slot: usize, count: usize) -> Option<(Vec<usize>, usize)> {
    linux::apply_cpu_affinity_pid(pid, slot, count)
}

/// Applies or clears live CPU core affinity partitioning across running game PIDs.
pub fn apply_cpu_balance_live_pids(pids: &[u32], enable: bool) -> usize {
    #[cfg(windows)]
    {
        win::apply_cpu_balance_live(pids, enable)
    }
    #[cfg(unix)]
    {
        linux::apply_cpu_balance_live(pids, enable)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (pids, enable);
        0
    }
}

/// Raises or restores live process priority (and disables Windows EcoQoS background throttling).
pub fn apply_priority_boost_live_pids(pids: &[u32], boost: bool) -> usize {
    #[cfg(windows)]
    {
        win::apply_priority_boost_live(pids, boost)
    }
    #[cfg(unix)]
    {
        linux::apply_priority_boost_live(pids, boost)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (pids, boost);
        0
    }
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

/// Evaluates live metrics and produces concise, actionable callouts with 1-click fixes
/// when copies have mismatched framerates, GPU/VRAM bottlenecks, CPU contention, stutter,
/// or fallback capture.
pub fn diagnose_issues(
    copies: &[CopyPerf],
    system: &SystemPerf,
    diag: DiagContext,
) -> Vec<PerfIssue> {
    let mut issues = Vec::new();

    // 1. Mismatched framerates between active copies (normalized per monitor refresh rate).
    let active_fps: Vec<&CopyPerf> = copies.iter().filter(|c| !c.gone && c.fps >= 5.0).collect();
    if active_fps.len() >= 2 {
        let mut worst: Option<(&CopyPerf, &CopyPerf, f32)> = None;
        for (idx, a) in active_fps.iter().enumerate() {
            for b in &active_fps[idx + 1..] {
                let (hi, lo) = if a.fps >= b.fps { (*a, *b) } else { (*b, *a) };
                let diff = hi.fps - lo.fps;
                if diff < 10.0 || lo.fps >= hi.fps * 0.80 {
                    continue;
                }
                let r_hi = hi.fps / hi.monitor_hz.max(30) as f32;
                let r_lo = lo.fps / lo.monitor_hz.max(30) as f32;
                let (r_max, r_min) = if r_hi >= r_lo {
                    (r_hi, r_lo)
                } else {
                    (r_lo, r_hi)
                };
                if r_min >= r_max * 0.80 {
                    continue;
                }
                if worst.is_none_or(|(_, _, d)| diff > d) {
                    worst = Some((hi, lo, diff));
                }
            }
        }
        if let Some((max_c, min_c, _)) = worst {
            let suggested_cap = if min_c.fps >= 55.0 {
                60
            } else if min_c.fps >= 40.0 {
                45
            } else {
                30
            };
            issues.push(PerfIssue {
                kind: IssueKind::UnevenFps,
                severity: IssueSeverity::Warning,
                title: t!("perf.issue_uneven_title").to_string(),
                detail: t!(
                    "perf.issue_uneven_detail",
                    p1 = max_c.index + 1,
                    n1 = max_c.name,
                    fps1 = format!("{:.0}", max_c.fps),
                    p2 = min_c.index + 1,
                    n2 = min_c.name,
                    fps2 = format!("{:.0}", min_c.fps)
                ),
                fix: Some(PerfFix::LockSharedFps(suggested_cap)),
            });
        }
    }

    // 2. GPU VRAM pressure.
    if system.vram_budget_mib > 0
        && system.vram_used_mib.saturating_mul(100) >= system.vram_budget_mib.saturating_mul(88)
    {
        let pct =
            ((u64::from(system.vram_used_mib) * 100) / u64::from(system.vram_budget_mib)).min(100);
        let fix = if !diag.vram_budget_on {
            Some(PerfFix::EnableVramBudget)
        } else {
            suggested_lower_scale(copies, diag.render_scale, 75).map(PerfFix::SetRenderScale)
        };
        issues.push(PerfIssue {
            kind: IssueKind::HighVram,
            severity: IssueSeverity::Warning,
            title: t!("perf.issue_vram_title", pct = pct),
            detail: t!(
                "perf.issue_vram_detail",
                used = system.vram_used_mib,
                budget = system.vram_budget_mib
            ),
            fix,
        });
    }

    // 3. GPU saturation bottleneck (System GPU >= 95% while at least one copy drops below 85% target).
    if let Some(gpu_pct) = system.gpu_pct
        && gpu_pct >= 95.0
        && let Some(slow) = active_fps
            .iter()
            .find(|c| c.fps < c.monitor_hz.max(30) as f32 * 0.85)
    {
        let next_scale = suggested_lower_scale(copies, diag.render_scale, 85);
        issues.push(PerfIssue {
            kind: IssueKind::GpuBottleneck,
            severity: IssueSeverity::Warning,
            title: t!("perf.issue_gpu_title", pct = format!("{gpu_pct:.0}")),
            detail: t!(
                "perf.issue_gpu_detail",
                p = slow.index + 1,
                fps = format!("{:.0}", slow.fps),
                hz = slow.monitor_hz
            ),
            fix: next_scale
                .map(PerfFix::SetRenderScale)
                .or(Some(PerfFix::SetHalfRefresh)),
        });
    }

    // 4. Aggregate / System CPU contention.
    let total_cpu: f32 = copies.iter().filter(|c| !c.gone).map(|c| c.cpu_pct).sum();
    let total_threads: u32 = copies.iter().filter(|c| !c.gone).map(|c| c.threads).sum();
    let cpu_peak = total_cpu.max(system.cpu_pct);
    if total_cpu >= 90.0 || (system.cpu_pct >= 94.0 && !active_fps.is_empty()) {
        let fix = if !diag.cpu_balance_on && copies.len() >= 2 {
            Some(PerfFix::EnableCpuBalance)
        } else {
            Some(PerfFix::SetHalfRefresh)
        };
        issues.push(PerfIssue {
            kind: IssueKind::HighCpu,
            severity: IssueSeverity::Warning,
            title: t!("perf.issue_cpu_title", pct = format!("{cpu_peak:.0}")),
            detail: t!(
                "perf.issue_cpu_detail",
                threads = total_threads,
                cores = system.logical_cores
            ),
            fix,
        });
    }

    // 5. Severe frame-pacing stutter (1% Low drops below 65% of Avg FPS on an active copy).
    if let Some(stut) = active_fps
        .iter()
        .find(|c| c.fps >= 30.0 && c.fps_1pct_low >= 1.0 && c.fps_1pct_low < c.fps * 0.65)
    {
        let fix = if !diag.priority_boost_on {
            Some(PerfFix::EnablePriorityBoost)
        } else {
            Some(PerfFix::SetHalfRefresh)
        };
        issues.push(PerfIssue {
            kind: IssueKind::FrameStutter,
            severity: IssueSeverity::Info,
            title: t!("perf.issue_stutter_title", p = stut.index + 1),
            detail: t!(
                "perf.issue_stutter_detail",
                fps = format!("{:.0}", stut.fps),
                low = format!("{:.0}", stut.fps_1pct_low)
            ),
            fix,
        });
    }

    // 6. Fallback capture path (Windows DWM thumbnail instead of GPU shared texture).
    let dwm_copies: Vec<String> = copies
        .iter()
        .filter(|c| !c.gone && c.capture == CaptureKind::DwmFallback)
        .map(|c| format!("P{}", c.index + 1))
        .collect();
    if !dwm_copies.is_empty() {
        issues.push(PerfIssue {
            kind: IssueKind::DwmFallback,
            severity: IssueSeverity::Info,
            title: t!("perf.issue_dwm_title", players = dwm_copies.join(", ")),
            detail: t!("perf.issue_dwm_detail").to_string(),
            fix: None,
        });
    }

    issues
}

/// Suggests the next lower render scale when GPU or VRAM is saturated. When any active
/// copy renders at high resolution (e.g. 4K or 1440p) above the handheld pixel budget,
/// recommends `auto_low_power_render_scale_for` directly; otherwise steps down through
/// `[85, 75, 67, 50, 40, 33]`.
fn suggested_lower_scale(copies: &[CopyPerf], current_scale: u8, first_step: u8) -> Option<u8> {
    let cur = if current_scale == 0
        || current_scale == peerparty_protocol::session::RENDER_SCALE_AUTO
    {
        copies
            .iter()
            .filter(|c| !c.gone && c.render_scale >= peerparty_protocol::session::MIN_RENDER_SCALE)
            .map(|c| c.render_scale)
            .max()
            .unwrap_or(100)
    } else {
        current_scale
    };
    if cur <= peerparty_protocol::session::MIN_RENDER_SCALE {
        return None;
    }
    let live_count = copies.iter().filter(|c| !c.gone).count().max(1);
    if let Some((w, h)) = copies
        .iter()
        .filter(|c| !c.gone && c.viewport.0 > 0 && c.viewport.1 > 0)
        .map(|c| {
            let s = if c.render_scale >= peerparty_protocol::session::MIN_RENDER_SCALE
                && c.render_scale < 100
            {
                u32::from(c.render_scale)
            } else {
                100
            };
            (
                c.viewport.0.saturating_mul(100) / s,
                c.viewport.1.saturating_mul(100) / s,
            )
        })
        .max_by_key(|&(w, h)| u64::from(w) * u64::from(h))
        && u64::from(w) * u64::from(h) >= 3_000_000
    {
        let auto = peerparty_protocol::session::auto_low_power_render_scale_for(w, h, live_count);
        if auto < cur {
            return Some(auto);
        }
    }
    [
        85u8,
        75,
        67,
        60,
        50,
        40,
        peerparty_protocol::session::MIN_RENDER_SCALE,
    ]
    .into_iter()
    .find(|&s| s <= first_step && s < cur)
}

const AUTO_PACE_TIERS: [u16; 3] = [60, 45, 30];
const AUTO_PACE_DOWN_HOLD: Duration = Duration::from_secs(5);
const AUTO_PACE_UP_HOLD: Duration = Duration::from_secs(8);
const AUTO_PACE_UP_BACKOFF: Duration = Duration::from_secs(30);
const AUTO_PACE_COOLDOWN: Duration = Duration::from_secs(8);
const AUTO_PACE_SETTLE: Duration = Duration::from_secs(5);
const AUTO_PACE_GPU_HIGH: f32 = 92.0;
const AUTO_PACE_GPU_SAT: f32 = 95.0;
const AUTO_PACE_GPU_LOW: f32 = 72.0;

/// Transition emitted by `AutoFairPacer::update` when the fair-share cap changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoPaceChange {
    pub cap: Option<u16>,
    pub reason: &'static str,
}

/// Explicit hysteresis and hold-off phase for [`AutoFairPacer`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PacerPhase {
    #[default]
    Idle,
    /// Waiting for transition frames to flush before evaluating telemetry.
    Settling { until: Instant },
    /// Holding off further tier changes immediately after a cap step.
    Cooldown { until: Instant },
    /// Sustained GPU pressure / starvation / stutter observed since `since`.
    PressureHold { since: Instant },
    /// Sustained GPU headroom observed since `since` (only when `active_cap.is_some()`).
    HeadroomHold { since: Instant },
}

/// Closed-loop fair-share FPS pacer for low-power handheld APUs.
///
/// When 2+ copies compete for a saturated GPU (`>= 92%` busy) and experience starvation,
/// sustained frametime stutter (low 1% lows backed by elevated MAD jitter), or sustained
/// sub-50 FPS GPU saturation (`>= 95%`), this steps all copies onto a shared
/// headroom-preserving tier (`[60, 45, 30]`) after `AUTO_PACE_DOWN_HOLD` so the faster
/// copy yields GPU budget and drains render-queue latency. When GPU headroom returns
/// (`<= 72%` busy with all copies meeting the cap and stable pacing) for
/// `AUTO_PACE_UP_HOLD` (or `AUTO_PACE_UP_BACKOFF` when retrying a tier that recently
/// stepped down), it steps back up and releases to `None`.
#[derive(Debug, Default)]
pub struct AutoFairPacer {
    active_cap: Option<u16>,
    last_failed_tier: Option<u16>,
    phase: PacerPhase,
}

impl AutoFairPacer {
    /// Clears both active cap and hysteresis timers.
    pub fn reset(&mut self) {
        self.active_cap = None;
        self.last_failed_tier = None;
        self.phase = PacerPhase::Idle;
    }

    /// Clears active cap and timers and enforces a short settle grace period so manual
    /// FPS/VSync changes don't immediately re-trigger on stale transition frames.
    pub fn reset_with_settle(&mut self, now: Instant) {
        self.reset();
        self.phase = PacerPhase::Settling {
            until: now + AUTO_PACE_SETTLE,
        };
    }

    /// Clears only the hysteresis hold timers while keeping any active cap and wait gates steady.
    pub fn pause(&mut self) {
        if matches!(
            self.phase,
            PacerPhase::PressureHold { .. } | PacerPhase::HeadroomHold { .. }
        ) {
            self.phase = PacerPhase::Idle;
        }
    }

    /// Clears hysteresis timers and holds off new evaluations for `AUTO_PACE_SETTLE`
    /// after `now` (used while the Full Menu is open or right as the pacer arms so
    /// transition frames flush from the 120-frame window before counting).
    pub fn pause_until_settled(&mut self, now: Instant) {
        let mut until = now + AUTO_PACE_SETTLE;
        if let PacerPhase::Settling { until: cur } | PacerPhase::Cooldown { until: cur } =
            self.phase
            && cur > until
        {
            until = cur;
        }
        self.phase = PacerPhase::Settling { until };
    }

    /// Evaluates the latest telemetry sample at `now`. Returns `Some(AutoPaceChange)` only
    /// when the target cap changes.
    pub fn update(
        &mut self,
        copies: &[CopyPerf],
        gpu_pct: Option<f32>,
        now: Instant,
    ) -> Option<AutoPaceChange> {
        let live_count = copies.iter().filter(|c| !c.gone).count();
        if live_count < 2 {
            let had = self.active_cap.is_some();
            self.reset();
            return had.then_some(AutoPaceChange {
                cap: None,
                reason: "solo",
            });
        }
        let active: Vec<&CopyPerf> = copies.iter().filter(|c| !c.gone && c.fps >= 5.0).collect();
        let Some(gpu) = gpu_pct else {
            self.pause();
            return None;
        };
        if active.len() < 2 {
            self.pause_until_settled(now);
            return None;
        }
        match self.phase {
            PacerPhase::Settling { until } | PacerPhase::Cooldown { until } if now < until => {
                return None;
            }
            PacerPhase::Settling { .. } | PacerPhase::Cooldown { .. } => {
                self.phase = PacerPhase::Idle;
            }
            PacerPhase::Idle
            | PacerPhase::PressureHold { .. }
            | PacerPhase::HeadroomHold { .. } => {}
        }

        let mut lo_fps = f32::INFINITY;
        let mut hi_fps = 0.0f32;
        let mut sum_fps = 0.0f32;
        let mut stuttering = false;
        let mut low_stutter_at_cap = false;
        for c in &active {
            lo_fps = lo_fps.min(c.fps);
            hi_fps = hi_fps.max(c.fps);
            sum_fps += c.fps;
            if copy_stuttering(c, c.fps, 0.65) {
                stuttering = true;
            }
            if let Some(cap) = self.active_cap
                && copy_stuttering(c, f32::from(cap), 0.62)
            {
                low_stutter_at_cap = true;
            }
        }
        let avg_fps = sum_fps / active.len() as f32;

        // Suppress mixed-refresh disparity ONLY when the faster copy is genuinely near its
        // own display refresh (e.g. 90 FPS @ 90 Hz + 60 FPS @ 60 Hz). When the faster copy
        // is already bottlenecked below its refresh (e.g. 44 FPS @ 90 Hz + 34 FPS @ 60 Hz),
        // raw disparity is real GPU starvation and must not be masked by monitor_hz ratios.
        let mut starving = false;
        for (idx, a) in active.iter().enumerate() {
            for b in &active[idx + 1..] {
                let (hi, lo) = if a.fps >= b.fps { (*a, *b) } else { (*b, *a) };
                if hi.fps - lo.fps < 6.0 || lo.fps >= hi.fps * 0.85 {
                    continue;
                }
                let hi_at_refresh = hi.fps >= hi.monitor_hz.max(30) as f32 * 0.90;
                if hi_at_refresh {
                    let r_hi = hi.fps / hi.monitor_hz.max(30) as f32;
                    let r_lo = lo.fps / lo.monitor_hz.max(30) as f32;
                    let (r_max, r_min) = if r_hi >= r_lo {
                        (r_hi, r_lo)
                    } else {
                        (r_lo, r_hi)
                    };
                    if r_min >= r_max * 0.78 {
                        continue;
                    }
                }
                starving = true;
                break;
            }
            if starving {
                break;
            }
        }

        let gpu_sat_low_fps = gpu >= AUTO_PACE_GPU_SAT && lo_fps < 50.0;
        let cap_struggling = self
            .active_cap
            .is_some_and(|cap| lo_fps < f32::from(cap) * 0.88 || low_stutter_at_cap);
        let pressure_reason = if gpu >= AUTO_PACE_GPU_HIGH {
            if self.active_cap.is_some() {
                if cap_struggling {
                    Some(if low_stutter_at_cap {
                        "step-down-stutter"
                    } else {
                        "step-down"
                    })
                } else if starving {
                    Some("step-down-starvation")
                } else {
                    None
                }
            } else if starving && stuttering {
                Some("starvation+stutter")
            } else if starving {
                Some("starvation")
            } else if stuttering {
                Some("stutter")
            } else if gpu_sat_low_fps {
                Some("gpu-saturated")
            } else {
                None
            }
        } else {
            None
        };

        let stable_lows = active.iter().all(|c| {
            self.active_cap
                .is_none_or(|cap| !copy_stuttering(c, f32::from(cap), 0.72))
        });
        let has_headroom = self.active_cap.is_some_and(|cap| {
            gpu <= AUTO_PACE_GPU_LOW && lo_fps >= f32::from(cap) * 0.90 && stable_lows
        });

        if let Some(reason) = pressure_reason {
            let since = match self.phase {
                PacerPhase::PressureHold { since } => since,
                _ => {
                    self.phase = PacerPhase::PressureHold { since: now };
                    now
                }
            };
            if now.saturating_duration_since(since) >= AUTO_PACE_DOWN_HOLD {
                let target = next_down_cap(self.active_cap, lo_fps, avg_fps, hi_fps);
                if Some(target) != self.active_cap {
                    if let Some(prev) = self.active_cap
                        && target < prev
                    {
                        self.last_failed_tier = Some(prev);
                    }
                    self.active_cap = Some(target);
                    self.phase = PacerPhase::Cooldown {
                        until: now + AUTO_PACE_COOLDOWN,
                    };
                    return Some(AutoPaceChange {
                        cap: self.active_cap,
                        reason,
                    });
                }
            }
        } else if has_headroom {
            let next = next_up_cap(self.active_cap);
            let up_hold = if next.is_some() && next == self.last_failed_tier {
                AUTO_PACE_UP_BACKOFF
            } else {
                AUTO_PACE_UP_HOLD
            };
            let since = match self.phase {
                PacerPhase::HeadroomHold { since } => since,
                _ => {
                    self.phase = PacerPhase::HeadroomHold { since: now };
                    now
                }
            };
            if now.saturating_duration_since(since) >= up_hold {
                if next.is_none() {
                    self.last_failed_tier = None;
                }
                self.active_cap = next;
                self.phase = PacerPhase::Cooldown {
                    until: now + AUTO_PACE_COOLDOWN,
                };
                return Some(AutoPaceChange {
                    cap: next,
                    reason: "headroom",
                });
            }
        } else {
            self.pause();
        }
        None
    }
}

/// Detects sustained frametime stutter rather than isolated 1-2 frame GC/shader hitches.
/// When live hook MAD jitter (`pacing_jitter_ms`) is available, requires both a low 1%-low
/// ratio and elevated window-wide jitter so a smooth lock with a single 35 ms hitch holds steady.
fn copy_stuttering(c: &CopyPerf, ref_fps: f32, ratio: f32) -> bool {
    if c.fps < 15.0 || c.fps_1pct_low < 1.0 || c.fps_1pct_low >= ref_fps * ratio {
        return false;
    }
    let has_ring_jitter = c.pacing_jitter_ms > 0.0
        || matches!(c.capture, CaptureKind::PixelCopy | CaptureKind::GpuShared);
    if has_ring_jitter {
        let min_jitter = (c.frame_ms * 0.18).max(3.0);
        c.pacing_jitter_ms >= min_jitter
    } else {
        true
    }
}

fn next_down_cap(current: Option<u16>, lo_fps: f32, avg_fps: f32, hi_fps: f32) -> u16 {
    match current {
        None => {
            // Choose the highest clean tier that gives real GPU headroom below the faster
            // copy (`< hi_fps * 0.95`) and stays achievable by the slower copy (trying 60 FPS
            // first when copies are near 54-60+ FPS instead of skipping straight to 45 FPS).
            let sustain = lo_fps.min(avg_fps * 0.95);
            AUTO_PACE_TIERS
                .iter()
                .copied()
                .find(|&tier| {
                    let t = f32::from(tier);
                    t <= sustain * 1.12 && t < hi_fps * 0.95
                })
                .unwrap_or(AUTO_PACE_TIERS[AUTO_PACE_TIERS.len() - 1])
        }
        Some(cur) => AUTO_PACE_TIERS
            .iter()
            .copied()
            .find(|&tier| tier < cur)
            .unwrap_or(AUTO_PACE_TIERS[AUTO_PACE_TIERS.len() - 1]),
    }
}

fn next_up_cap(current: Option<u16>) -> Option<u16> {
    let cur = current?;
    AUTO_PACE_TIERS
        .iter()
        .rev()
        .copied()
        .find(|&tier| tier > cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_copy(i: usize, fps: f32, cpu_pct: f32, capture: CaptureKind) -> CopyPerf {
        CopyPerf {
            index: i,
            name: format!("Player {}", i + 1),
            pid: 1000 + i as u32,
            gone: false,
            fps,
            frame_ms: if fps > 0.0 { 1000.0 / fps } else { 0.0 },
            fps_1pct_low: fps * 0.92,
            frame_ms_p99: if fps > 0.0 {
                1000.0 / (fps * 0.92)
            } else {
                0.0
            },
            pacing_jitter_ms: 0.4,
            cpu_pct,
            gpu_pct: Some(35.0),
            vram_mib: Some(1800),
            ram_mib: 1024,
            threads: 24,
            capture,
            api: "d3d11".into(),
            viewport: (960, 1080),
            render_scale: 100,
            monitor: 0,
            monitor_hz: 60,
            fps_history: Vec::new(),
            frame_ms_history: Vec::new(),
        }
    }

    #[test]
    fn diagnoses_framerate_mismatch_vram_gpu_cpu_stutter_and_fallback() {
        let mut c0 = mk_copy(0, 120.0, 50.0, CaptureKind::GpuShared);
        c0.fps_1pct_low = 60.0; // triggers stutter check too
        let c1 = mk_copy(1, 50.0, 45.0, CaptureKind::DwmFallback);
        let copies = vec![c0, c1];
        let sys = SystemPerf {
            logical_cores: 8,
            cpu_pct: 95.0,
            gpu_pct: Some(98.0),
            gpu_name: "Test GPU".into(),
            gpu_temp_c: Some(72.0),
            gpu_power_w: None,
            ram_used_mib: 8000,
            ram_total_mib: 16384,
            vram_used_mib: 7500,
            vram_budget_mib: 8000,
            target_hz: 120,
            cpu_history: Vec::new(),
            gpu_history: Vec::new(),
        };
        let diag = DiagContext {
            vram_budget_on: true,
            cpu_balance_on: true,
            priority_boost_on: false,
            render_scale: 100,
        };
        let issues = diagnose_issues(&copies, &sys, diag);
        assert!(
            issues.iter().any(|i| i.title.contains("Uneven framerates")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|i| i.title.contains("High GPU memory")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|i| i.title.contains("GPU bottleneck")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|i| i.title.contains("High CPU load")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|i| i.title.contains("Frame pacing stutter")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|i| i.title.contains("Window fallback")),
            "{issues:?}"
        );
    }

    #[test]
    fn healthy_copies_report_zero_issues() {
        let copies = vec![
            mk_copy(0, 60.0, 22.0, CaptureKind::GpuShared),
            mk_copy(1, 59.0, 24.0, CaptureKind::GpuShared),
        ];
        let sys = SystemPerf {
            logical_cores: 16,
            cpu_pct: 48.0,
            gpu_pct: Some(68.0),
            gpu_name: "Test GPU".into(),
            gpu_temp_c: Some(60.0),
            gpu_power_w: None,
            ram_used_mib: 6000,
            ram_total_mib: 32768,
            vram_used_mib: 4200,
            vram_budget_mib: 12000,
            target_hz: 60,
            cpu_history: Vec::new(),
            gpu_history: Vec::new(),
        };
        assert!(diagnose_issues(&copies, &sys, DiagContext::default()).is_empty());
    }

    #[test]
    fn parses_linux_proc_and_drm_fdinfo_metrics() {
        assert_eq!(
            linux::parse_proc_meminfo("MemTotal:       16384000 kB\nMemAvailable:    8192000 kB\n"),
            (8000, 16000)
        );
        assert_eq!(
            linux::parse_proc_stat_system(
                "cpu  100 20 80 800 50 10 5 0 0 0\ncpu0 50 10 40 400 25 5 2 0\n"
            ),
            Some((850, 1065))
        );
        assert_eq!(
            linux::parse_proc_stat_pgid_and_ticks(
                "123 (My Game) R 1 99 3 4 5 6 7 8 9 10 250 150 0 0"
            ),
            Some((99, 400))
        );
        assert_eq!(
            linux::parse_proc_status_rss_mib("Name:\tgame\nThreads:\t32\nVmRSS:\t  524288 kB\n"),
            (512, 32)
        );

        let amd = "pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t42\ndrm-memory-vram:\t1536 MiB\ndrm-engine-gfx:\t987654321 ns\n";
        let parsed = linux::parse_drm_fdinfo(amd).expect("amdgpu fdinfo parsed");
        assert_eq!(parsed.client_id, Some(42));
        assert_eq!(parsed.vram_bytes, 1536 * 1024 * 1024);
        assert_eq!(parsed.engine_ns, 987_654_321);

        let xe = "drm-driver:\txe\ndrm-client-id:\t7\ndrm-resident-local0:\t204800 KiB\ndrm-engine-render:\t50000 us\n";
        let parsed_xe = linux::parse_drm_fdinfo(xe).expect("intel xe fdinfo parsed");
        assert_eq!(parsed_xe.vram_bytes, 204800 * 1024);
        assert_eq!(parsed_xe.engine_ns, 50_000_000);

        // Steam Deck APU (1 GiB carve-out + 7 GiB GTT) reports unified GPU memory.
        let mib = 1024 * 1024u64;
        assert_eq!(
            linux::effective_amdgpu_vram_mib(
                978 * mib,
                1024 * mib,
                Some(1800 * mib),
                Some(7168 * mib)
            ),
            (2778, 8192, true)
        );
        // Discrete GPU (8 GiB VRAM + 16 GiB GTT) keeps dedicated VRAM only.
        assert_eq!(
            linux::effective_amdgpu_vram_mib(
                6000 * mib,
                8192 * mib,
                Some(2000 * mib),
                Some(16384 * mib)
            ),
            (6000, 8192, false)
        );

        // Topology-aware physical-core partitioning keeps SMT siblings together per player.
        assert_eq!(linux::parse_cpu_list("0,4"), vec![0, 4]);
        assert_eq!(linux::parse_cpu_list("0-1, 4-5"), vec![0, 1, 4, 5]);
        let strided_4c8t = vec![vec![0, 4], vec![1, 5], vec![2, 6], vec![3, 7]];
        assert_eq!(
            linux::partition_physical_cores(&strided_4c8t, 2),
            vec![vec![0, 1, 4, 5], vec![2, 3, 6, 7]]
        );
        assert_eq!(
            linux::partition_physical_cores(&strided_4c8t, 4),
            vec![vec![0, 4], vec![1, 5], vec![2, 6], vec![3, 7]]
        );
        let adjacent_4c8t = vec![vec![0, 1], vec![2, 3], vec![4, 5], vec![6, 7]];
        assert_eq!(
            linux::partition_physical_cores(&adjacent_4c8t, 2),
            vec![vec![0, 1, 2, 3], vec![4, 5, 6, 7]]
        );

        // GPU % smoothing ignores 0% inter-frame idle gaps when DRM fdinfo shows active load,
        // and dampens 0% <-> 100% instantaneous sysfs spikes.
        let mut ema = None;
        for sys in [100.0, 0.0, 100.0, 0.0, 100.0] {
            ema = linux::smooth_linux_gpu_pct(ema, Some(sys), Some(60.0));
            let v = ema.expect("smoothed value");
            assert!(
                (60.0..=70.0).contains(&v),
                "expected steady ~60-68% GPU, got {v}"
            );
        }
        let s1 = linux::smooth_linux_gpu_pct(Some(80.0), Some(0.0), None).unwrap();
        assert!(
            (50.0..=55.0).contains(&s1),
            "sysfs-only EMA should damp 80->0 jump, got {s1}"
        );
    }

    #[test]
    fn capture_classification_keeps_loading_panes_starting_and_flags_real_dwm_fallback() {
        assert_eq!(
            classify_capture(false, false, false, false, false),
            CaptureKind::Starting
        );
        assert_eq!(
            classify_capture(false, false, false, true, false),
            CaptureKind::GpuShared
        );
        assert_eq!(
            classify_capture(false, false, true, false, false),
            CaptureKind::DwmFallback
        );
        assert_eq!(
            classify_capture(false, false, true, true, false),
            CaptureKind::DwmFallback
        );
        assert_eq!(
            classify_capture(false, true, true, true, false),
            CaptureKind::GpuShared
        );
        assert_eq!(
            classify_capture(false, true, false, true, true),
            CaptureKind::PixelCopy
        );
        assert_eq!(
            classify_capture(true, true, true, true, false),
            CaptureKind::Starting
        );
    }

    #[test]
    fn mixed_refresh_monitors_suppress_false_positive_uneven_fps_but_flag_real_drops() {
        let sys = SystemPerf {
            logical_cores: 16,
            cpu_pct: 40.0,
            gpu_pct: Some(60.0),
            gpu_name: String::new(),
            gpu_temp_c: None,
            gpu_power_w: None,
            ram_used_mib: 6000,
            ram_total_mib: 32768,
            vram_used_mib: 4200,
            vram_budget_mib: 12000,
            target_hz: 90,
            cpu_history: Vec::new(),
            gpu_history: Vec::new(),
        };
        let mut p1 = mk_copy(0, 90.0, 22.0, CaptureKind::GpuShared);
        p1.monitor = 0;
        p1.monitor_hz = 90;
        let mut p2 = mk_copy(1, 60.0, 24.0, CaptureKind::GpuShared);
        p2.monitor = 1;
        p2.monitor_hz = 60;
        assert!(
            diagnose_issues(&[p1.clone(), p2.clone()], &sys, DiagContext::default()).is_empty()
        );

        let mut p1_half = p1.clone();
        p1_half.fps = 45.0;
        p1_half.fps_1pct_low = 42.0;
        let mut p2_half = p2.clone();
        p2_half.fps = 30.0;
        p2_half.fps_1pct_low = 28.0;
        assert!(diagnose_issues(&[p1_half, p2_half], &sys, DiagContext::default()).is_empty());

        let mut p2_slow = p2;
        p2_slow.fps = 35.0;
        p2_slow.fps_1pct_low = 32.0;
        let issues = diagnose_issues(&[p1, p2_slow], &sys, DiagContext::default());
        assert!(
            issues.iter().any(|i| i.title.contains("Uneven framerates")),
            "{issues:?}"
        );
    }

    #[test]
    fn gpu_bottleneck_on_4k_pane_suggests_33_percent_and_steps_down_cleanly() {
        let mut c0 = mk_copy(0, 28.0, 30.0, CaptureKind::PixelCopy);
        c0.viewport = (3840, 2160);
        c0.render_scale = 100;
        let c1 = mk_copy(1, 58.0, 25.0, CaptureKind::PixelCopy);
        let sys = SystemPerf {
            logical_cores: 8,
            cpu_pct: 50.0,
            gpu_pct: Some(99.0),
            gpu_name: "Test APU".into(),
            gpu_temp_c: None,
            gpu_power_w: None,
            ram_used_mib: 6000,
            ram_total_mib: 16384,
            vram_used_mib: 2000,
            vram_budget_mib: 8000,
            target_hz: 60,
            cpu_history: Vec::new(),
            gpu_history: Vec::new(),
        };
        let diag = DiagContext {
            vram_budget_on: true,
            cpu_balance_on: true,
            priority_boost_on: true,
            render_scale: 100,
        };
        let issues = diagnose_issues(&[c0.clone(), c1.clone()], &sys, diag);
        let gpu_issue = issues
            .iter()
            .find(|i| i.title.contains("GPU bottleneck"))
            .expect("gpu issue");
        assert_eq!(gpu_issue.fix, Some(PerfFix::SetRenderScale(33)));

        // Already at 33%: falls back to half-refresh rather than suggesting a lower scale.
        let diag33 = DiagContext {
            render_scale: 33,
            ..diag
        };
        let issues33 = diagnose_issues(&[c0, c1], &sys, diag33);
        let gpu_issue33 = issues33
            .iter()
            .find(|i| i.title.contains("GPU bottleneck"))
            .expect("gpu issue at 33%");
        assert_eq!(gpu_issue33.fix, Some(PerfFix::SetHalfRefresh));
    }

    #[test]
    fn issue_tracker_debounces_spikes_and_holds_active_notices() {
        let mk = |kind: IssueKind, title: &str| PerfIssue {
            kind,
            severity: IssueSeverity::Warning,
            title: title.into(),
            detail: String::new(),
            fix: None,
        };
        let mut tracker = IssueTracker::default();

        // Single transient spike must not surface.
        assert!(
            tracker
                .update(vec![mk(IssueKind::GpuBottleneck, "GPU 96%")])
                .is_empty()
        );
        assert!(tracker.update(vec![]).is_empty());

        // Two consecutive samples surface the notice.
        assert!(
            tracker
                .update(vec![mk(IssueKind::GpuBottleneck, "GPU 96%")])
                .is_empty()
        );
        let active = tracker.update(vec![mk(IssueKind::GpuBottleneck, "GPU 98%")]);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].kind, IssueKind::GpuBottleneck);
        assert_eq!(active[0].title, "GPU 98%");

        // Brief dips below threshold keep the notice steady until ISSUE_HIDE_STREAK clear samples.
        for _ in 0..(ISSUE_HIDE_STREAK - 1) {
            assert_eq!(tracker.update(vec![]).len(), 1);
        }
        // Re-occurring resets the clear streak.
        let renewed = tracker.update(vec![mk(IssueKind::GpuBottleneck, "GPU 99%")]);
        assert_eq!(renewed.len(), 1);
        assert_eq!(renewed[0].title, "GPU 99%");

        // Sustained clear removes it cleanly.
        for _ in 0..(ISSUE_HIDE_STREAK - 1) {
            assert_eq!(tracker.update(vec![]).len(), 1);
        }
        assert!(tracker.update(vec![]).is_empty());
    }

    #[test]
    fn auto_fair_pacer_engages_on_sustained_gpu_starvation_and_steps_back_up() {
        let mut pacer = AutoFairPacer::default();
        let t0 = Instant::now();

        let mut p1 = mk_copy(0, 20.0, 25.0, CaptureKind::PixelCopy);
        p1.monitor_hz = 90;
        let mut p2 = mk_copy(1, 47.0, 25.0, CaptureKind::PixelCopy);
        p2.monitor_hz = 60;

        // Transient spikes (< 5 s) must not engage.
        assert_eq!(
            pacer.update(&[p1.clone(), p2.clone()], Some(100.0), t0),
            None
        );
        assert_eq!(
            pacer.update(
                &[p1.clone(), p2.clone()],
                Some(100.0),
                t0 + Duration::from_secs(4)
            ),
            None
        );
        // Sustained 5 s starvation engages 30 FPS fair-share lock.
        let ch = pacer
            .update(
                &[p1.clone(), p2.clone()],
                Some(100.0),
                t0 + Duration::from_secs(5),
            )
            .expect("engaged");
        assert_eq!(ch.cap, Some(30));
        assert_eq!(pacer.active_cap, Some(30));

        // Already at floor (30 FPS): continued pressure does not spam changes.
        assert_eq!(
            pacer.update(
                &[p1.clone(), p2.clone()],
                Some(96.0),
                t0 + Duration::from_secs(20)
            ),
            None
        );

        // Sustained GPU headroom at 30/30 FPS steps back up 30 -> 45 -> 60 -> None.
        let mut t = t0 + Duration::from_secs(21);
        let p1_30 = mk_copy(0, 30.0, 20.0, CaptureKind::PixelCopy);
        let p2_30 = mk_copy(1, 30.0, 20.0, CaptureKind::PixelCopy);
        assert_eq!(
            pacer.update(&[p1_30.clone(), p2_30.clone()], Some(65.0), t),
            None
        );
        assert_eq!(
            pacer.update(
                &[p1_30.clone(), p2_30.clone()],
                Some(65.0),
                t + Duration::from_secs(7)
            ),
            None
        );
        t += Duration::from_secs(8);
        assert_eq!(
            pacer.update(&[p1_30, p2_30], Some(65.0), t),
            Some(AutoPaceChange {
                cap: Some(45),
                reason: "headroom"
            })
        );

        // Cooldown holds steady for 8 s, then 8 s of headroom at 45/45 steps up to 60.
        let p1_45 = mk_copy(0, 45.0, 20.0, CaptureKind::PixelCopy);
        let p2_45 = mk_copy(1, 45.0, 20.0, CaptureKind::PixelCopy);
        assert_eq!(
            pacer.update(
                &[p1_45.clone(), p2_45.clone()],
                Some(60.0),
                t + Duration::from_secs(5)
            ),
            None
        );
        t += Duration::from_secs(9);
        assert_eq!(
            pacer.update(&[p1_45.clone(), p2_45.clone()], Some(60.0), t),
            None
        );
        t += Duration::from_secs(8);
        assert_eq!(
            pacer.update(&[p1_45, p2_45], Some(60.0), t),
            Some(AutoPaceChange {
                cap: Some(60),
                reason: "headroom"
            })
        );

        // Sustained headroom at 60/60 releases back to None (uncapped Display).
        let p1_60 = mk_copy(0, 60.0, 20.0, CaptureKind::PixelCopy);
        let p2_60 = mk_copy(1, 60.0, 20.0, CaptureKind::PixelCopy);
        t += Duration::from_secs(9);
        assert_eq!(
            pacer.update(&[p1_60.clone(), p2_60.clone()], Some(55.0), t),
            None
        );
        t += Duration::from_secs(8);
        assert_eq!(
            pacer.update(&[p1_60, p2_60], Some(55.0), t),
            Some(AutoPaceChange {
                cap: None,
                reason: "headroom"
            })
        );
        assert_eq!(pacer.active_cap, None);
    }

    #[test]
    fn auto_fair_pacer_catches_mixed_refresh_gpu_stutter_and_ignores_healthy_refresh() {
        let mut pacer = AutoFairPacer::default();
        let t0 = Instant::now();

        // Healthy mixed-refresh (90 FPS on 90 Hz + 60 FPS on 60 Hz) never trips even at high GPU.
        let mut p1 = mk_copy(0, 89.0, 20.0, CaptureKind::PixelCopy);
        p1.monitor_hz = 90;
        let mut p2 = mk_copy(1, 60.0, 20.0, CaptureKind::PixelCopy);
        p2.monitor_hz = 60;
        assert_eq!(
            pacer.update(&[p1.clone(), p2.clone()], Some(96.0), t0),
            None
        );
        assert_eq!(
            pacer.update(&[p1, p2], Some(96.0), t0 + Duration::from_secs(6)),
            None
        );
        assert_eq!(pacer.active_cap, None);

        // Bottlenecked mixed-refresh with real 1%-low + MAD jitter stutter (44 FPS / 25 low /
        // 6.0 ms jitter @ 90 Hz vs 35 FPS @ 60 Hz, 99% GPU) locks 30 FPS after 5 s.
        let mut b1 = mk_copy(0, 44.0, 35.0, CaptureKind::PixelCopy);
        b1.monitor_hz = 90;
        b1.fps_1pct_low = 25.0;
        b1.pacing_jitter_ms = 6.0;
        let mut b2 = mk_copy(1, 35.0, 35.0, CaptureKind::PixelCopy);
        b2.monitor_hz = 60;
        assert_eq!(
            pacer.update(
                &[b1.clone(), b2.clone()],
                Some(99.0),
                t0 + Duration::from_secs(10)
            ),
            None
        );
        let ch = pacer
            .update(&[b1, b2], Some(99.0), t0 + Duration::from_secs(15))
            .expect("stutter engaged");
        assert_eq!(
            ch,
            AutoPaceChange {
                cap: Some(30),
                reason: "starvation+stutter"
            }
        );

        // Reset and test moderate bottleneck (58 vs 48 FPS -> locks 45 FPS), then solo release.
        pacer.reset();
        let mut s1 = mk_copy(0, 58.0, 25.0, CaptureKind::PixelCopy);
        s1.monitor_hz = 90;
        let mut s2 = mk_copy(1, 48.0, 25.0, CaptureKind::PixelCopy);
        s2.monitor_hz = 60;
        assert_eq!(
            pacer.update(
                &[s1.clone(), s2.clone()],
                Some(97.0),
                t0 + Duration::from_secs(20)
            ),
            None
        );
        assert_eq!(
            pacer.update(
                &[s1.clone(), s2.clone()],
                Some(97.0),
                t0 + Duration::from_secs(25)
            ),
            Some(AutoPaceChange {
                cap: Some(45),
                reason: "starvation"
            })
        );

        // Once locked at 45 FPS and both copies hold 45/45 FPS, isolated 1-2 frame GC hitches
        // (low 1% low = 28 FPS, low MAD jitter = 0.9 ms) and high GPU alone must NOT drop to 30 FPS.
        let mut h1 = mk_copy(0, 45.0, 25.0, CaptureKind::PixelCopy);
        h1.monitor_hz = 90;
        h1.fps_1pct_low = 28.0;
        h1.pacing_jitter_ms = 0.9;
        let mut h2 = mk_copy(1, 45.0, 25.0, CaptureKind::PixelCopy);
        h2.monitor_hz = 60;
        h2.fps_1pct_low = 30.0;
        h2.pacing_jitter_ms = 0.8;
        assert_eq!(
            pacer.update(
                &[h1.clone(), h2.clone()],
                Some(98.0),
                t0 + Duration::from_secs(34)
            ),
            None
        );
        assert_eq!(
            pacer.update(&[h1, h2], Some(98.0), t0 + Duration::from_secs(41)),
            None
        );
        assert_eq!(pacer.active_cap, Some(45));

        // P2 exits -> immediately releases back to uncapped solo play.
        s2.gone = true;
        assert_eq!(
            pacer.update(&[s1, s2], Some(97.0), t0 + Duration::from_secs(42)),
            Some(AutoPaceChange {
                cap: None,
                reason: "solo"
            })
        );
        assert_eq!(pacer.active_cap, None);
    }

    #[test]
    fn auto_fair_pacer_settles_after_pause_and_tries_60_before_45() {
        let mut pacer = AutoFairPacer::default();
        let t0 = Instant::now();

        let mut c1 = mk_copy(0, 58.0, 30.0, CaptureKind::PixelCopy);
        c1.monitor_hz = 90;
        c1.fps_1pct_low = 28.0;
        c1.pacing_jitter_ms = 5.5;
        let mut c2 = mk_copy(1, 68.0, 30.0, CaptureKind::PixelCopy);
        c2.monitor_hz = 60;
        c2.fps_1pct_low = 35.0;
        c2.pacing_jitter_ms = 5.0;

        // Pause when closing menu holds off for AUTO_PACE_SETTLE (5 s) before counting.
        pacer.pause_until_settled(t0);
        assert_eq!(
            pacer.update(
                &[c1.clone(), c2.clone()],
                Some(99.0),
                t0 + Duration::from_secs(4)
            ),
            None
        );
        assert_eq!(
            pacer.update(
                &[c1.clone(), c2.clone()],
                Some(99.0),
                t0 + Duration::from_secs(5)
            ),
            None
        );
        assert_eq!(
            pacer.update(
                &[c1.clone(), c2.clone()],
                Some(99.0),
                t0 + Duration::from_secs(9)
            ),
            None
        );
        // After 5 s settle + 5 s hold, 58/68 FPS tries 60 FPS first (never skipping to 45 FPS).
        let ch = pacer
            .update(&[c1, c2], Some(99.0), t0 + Duration::from_secs(10))
            .expect("engaged at 60");
        assert_eq!(
            ch,
            AutoPaceChange {
                cap: Some(60),
                reason: "stutter"
            }
        );

        // Once settled at 60/60 FPS, isolated GC hitches with low MAD jitter hold steady at 60 FPS.
        let mut g1 = mk_copy(0, 60.0, 25.0, CaptureKind::PixelCopy);
        g1.monitor_hz = 90;
        g1.fps_1pct_low = 23.0;
        g1.pacing_jitter_ms = 0.9;
        let mut g2 = mk_copy(1, 60.0, 25.0, CaptureKind::PixelCopy);
        g2.monitor_hz = 60;
        g2.fps_1pct_low = 32.0;
        g2.pacing_jitter_ms = 0.8;
        assert_eq!(
            pacer.update(
                &[g1.clone(), g2.clone()],
                Some(98.0),
                t0 + Duration::from_secs(19)
            ),
            None
        );
        assert_eq!(
            pacer.update(&[g1, g2], Some(98.0), t0 + Duration::from_secs(26)),
            None
        );
        assert_eq!(pacer.active_cap, Some(60));
    }

    #[test]
    fn perf_monitor_system_only_skips_per_process_stats_and_preserves_fps() {
        let mut mon = PerfMonitor::default();
        let pid = std::process::id();
        let mut inst = PerfInstanceInput {
            name: "Player 1".into(),
            pid,
            launch_pid: pid,
            generation: 1,
            seq: 100,
            ring_perf: Some(peerparty_protocol::frame_ring::RingPerfSummary {
                avg_ms: 16.6,
                p99_ms: 18.0,
                max_ms: 19.0,
                jitter_ms: 0.4,
            }),
            has_surface: true,
            api: "D3D11".into(),
            viewport: (1280, 720),
            gpu_live: true,
            monitor: 0,
            render_scale: 100,
            ..Default::default()
        };

        let s1 = mon.sample_unthrottled(
            &[inst.clone()],
            60,
            &[60],
            DiagContext::default(),
            SampleMode::SystemOnly,
        );
        assert_eq!(s1.copies.len(), 1);
        assert_eq!(s1.copies[0].ram_mib, 0);
        assert_eq!(s1.copies[0].threads, 0);
        assert_eq!(s1.copies[0].gpu_pct, None);
        assert_eq!(s1.copies[0].vram_mib, None);
        assert!(s1.issues.is_empty());

        std::thread::sleep(Duration::from_millis(60));
        inst.seq = 104;
        let s2 = mon.sample_unthrottled(
            &[inst.clone()],
            60,
            &[60],
            DiagContext::default(),
            SampleMode::SystemOnly,
        );
        assert!(
            s2.copies[0].fps > 1.0,
            "SystemOnly still computes FPS from ring seq"
        );
        assert_eq!(s2.copies[0].cpu_pct, 0.0);
        assert_eq!(s2.copies[0].ram_mib, 0);
        assert_eq!(s2.copies[0].threads, 0);

        // Upgrading from SystemOnly to Full within SAMPLE_INTERVAL is not throttled
        // and preserves the prior FPS reading instead of dipping to 0.0 on short dt.
        let s3 = mon.sample_with_mode(&[inst], 60, &[60], DiagContext::default(), SampleMode::Full);
        assert_eq!(s3.copies.len(), 1);
        assert!(
            s3.copies[0].fps > 1.0,
            "rapid SystemOnly -> Full upgrade must preserve FPS instead of dropping to 0"
        );
        // No bogus CPU spike from transitioning SystemOnly (None) -> Full (Some).
        assert_eq!(s3.copies[0].cpu_pct, 0.0);
        assert_eq!(mon.last_mode, SampleMode::Full);
    }

    #[test]
    fn background_perf_monitor_offloads_samples_skips_redundant_builds_and_shuts_down() {
        let mut bg = BackgroundPerfMonitor::new();
        assert!(!bg.has_worker(), "worker thread is lazily spawned");
        assert_eq!(bg.snapshot_with_gen().0, 0);

        let t0 = Instant::now();
        let mut builds = 0usize;
        let pid = std::process::id();
        let make_req = |mode: SampleMode| PerfSampleRequest {
            instances: vec![PerfInstanceInput {
                name: "Player 1".into(),
                pid,
                launch_pid: pid,
                generation: 1,
                seq: 10,
                has_surface: true,
                api: "Vulkan".into(),
                viewport: (1280, 720),
                gpu_live: true,
                render_scale: 100,
                ..Default::default()
            }],
            target_hz: 60,
            monitor_hz: vec![60],
            diag: DiagContext::default(),
            mode,
        };

        let _ = bg.request_sample_if_due_at(1, SampleMode::SystemOnly, t0, || {
            builds += 1;
            make_req(SampleMode::SystemOnly)
        });
        assert_eq!(builds, 1);
        assert!(bg.has_worker());

        // Within SAMPLE_INTERVAL with same count & mode: build_request must NOT be called.
        let _ = bg.request_sample_if_due_at(
            1,
            SampleMode::SystemOnly,
            t0 + Duration::from_millis(100),
            || {
                builds += 1;
                make_req(SampleMode::SystemOnly)
            },
        );
        assert_eq!(
            builds, 1,
            "non-due tick must skip building PerfSampleRequest"
        );

        // Upgrading from SystemOnly -> Full within SAMPLE_INTERVAL triggers a fresh submission.
        let _ = bg.request_sample_if_due_at(
            1,
            SampleMode::Full,
            t0 + Duration::from_millis(150),
            || {
                builds += 1;
                make_req(SampleMode::Full)
            },
        );
        assert_eq!(builds, 2, "upgrading to Full mode must trigger a sample");

        // Wait for background thread to publish at least one snapshot.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut published = None;
        while Instant::now() < deadline {
            let (gen_id, snap) = bg.snapshot_with_gen();
            if gen_id >= 1 {
                published = Some(snap);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let snap = published.expect("background worker should publish snapshot");
        assert_eq!(snap.copies.len(), 1);
        assert!(snap.system.logical_cores >= 1);

        // Drop must signal stop and join cleanly without hanging.
        let drop_start = Instant::now();
        drop(bg);
        assert!(
            drop_start.elapsed() < Duration::from_secs(2),
            "BackgroundPerfMonitor::drop should join promptly"
        );
    }

    #[test]
    fn suggested_lower_scale_handles_unset_zero_and_monitor_prunes_shrunk_instances() {
        let mut c0 = mk_copy(0, 30.0, 20.0, CaptureKind::GpuShared);
        c0.render_scale = 0;
        assert_eq!(suggested_lower_scale(&[c0], 0, 85), Some(85));

        let mut mon = PerfMonitor::default();
        let pid = std::process::id();
        let mk_inst = |name: &str| PerfInstanceInput {
            name: name.into(),
            pid,
            launch_pid: pid,
            generation: 1,
            seq: 10,
            has_surface: true,
            api: "Vulkan".into(),
            viewport: (1280, 720),
            gpu_live: true,
            render_scale: 100,
            ..Default::default()
        };
        let _ = mon.sample_unthrottled(
            &[mk_inst("P1"), mk_inst("P2")],
            60,
            &[60],
            DiagContext::default(),
            SampleMode::SystemOnly,
        );
        assert!(mon.prev.contains_key(&0) && mon.prev.contains_key(&1));

        let _ = mon.sample_unthrottled(
            &[mk_inst("P1")],
            60,
            &[60],
            DiagContext::default(),
            SampleMode::SystemOnly,
        );
        assert!(mon.prev.contains_key(&0));
        assert!(!mon.prev.contains_key(&1));
        assert!(!mon.fps_history.contains_key(&1));
        assert!(!mon.ft_history.contains_key(&1));
    }
}
