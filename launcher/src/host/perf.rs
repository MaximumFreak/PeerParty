//! Live split-screen performance telemetry and diagnostic issue detector for the
//! unified shell's `Performance` tab.
//!
//! Sampling runs only while the `Performance` tab (or diagnostics) is open, throttled
//! to ~2 Hz so gameplay pays zero monitoring overhead. All Windows OS/DXGI calls load
//! strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`); Linux reads `/proc` and
//! `/sys/class/drm`.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use super::compositor::CompositorWindow;
use super::instance::InstanceConn;
use crate::t;

pub const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
pub const SAMPLE_SECS: f32 = 0.5;
const HISTORY_LEN: usize = 60;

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
    #[allow(dead_code)]
    pub pid: u32,
    pub gone: bool,
    pub fps: f32,
    pub frame_ms: f32,
    pub cpu_pct: f32,
    pub ram_mib: u32,
    pub threads: u32,
    pub capture: CaptureKind,
    pub api: String,
    pub viewport: (u32, u32),
    pub monitor: u8,
    /// Refresh rate (Hz) of the monitor hosting this copy.
    pub monitor_hz: u32,
    /// Recent FPS samples (up to 60 samples at ~2 Hz) for live sparkline visualization.
    pub fps_history: Vec<f32>,
}

/// Host system & GPU memory telemetry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemPerf {
    pub logical_cores: u32,
    pub ram_used_mib: u32,
    pub ram_total_mib: u32,
    pub vram_used_mib: u32,
    pub vram_budget_mib: u32,
    pub target_hz: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueSeverity {
    Info,
    Warning,
}

/// An actionable diagnostic callout shown at the top of the `Performance` tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerfIssue {
    pub severity: IssueSeverity,
    pub title: String,
    pub detail: String,
}

/// Complete telemetry snapshot rendered by the `Performance` tab.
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
    cpu_100ns: u64,
}

/// Stateful ~2 Hz sampler tracking deltas across ticks for smooth FPS and CPU readings.
#[derive(Default)]
pub struct PerfMonitor {
    last_at: Option<Instant>,
    prev: HashMap<usize, PrevSample>,
    history: HashMap<usize, VecDeque<f32>>,
    snapshot: PerfSnapshot,
}

impl PerfMonitor {
    #[allow(dead_code)]
    pub fn snapshot(&self) -> &PerfSnapshot {
        &self.snapshot
    }

    /// Refreshes the snapshot if `SAMPLE_INTERVAL` has elapsed (or if never sampled yet).
    pub fn sample(&mut self, instances: &[InstanceConn], compositor: Option<&CompositorWindow>, target_hz: u32, monitor_hz: &[u32]) -> &PerfSnapshot {
        let now = Instant::now();
        if self.last_at.is_some_and(|t| now.saturating_duration_since(t) < SAMPLE_INTERVAL) && self.snapshot.copies.len() == instances.len() {
            return &self.snapshot;
        }
        self.last_at = Some(now);
        let logical_cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let (ram_used_mib, ram_total_mib) = query_system_ram_mib();
        let (vram_used_mib, vram_budget_mib) = query_vram_mib();
        let system = SystemPerf {
            logical_cores,
            ram_used_mib,
            ram_total_mib,
            vram_used_mib,
            vram_budget_mib,
            target_hz: target_hz.max(30),
        };

        let mut copies = Vec::with_capacity(instances.len());
        let mut proc_threads = query_thread_counts();
        for (i, inst) in instances.iter().enumerate() {
            let name = inst
                .spec
                .identity_override
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Player {}", i + 1));
            let pid = inst.pid;
            let pub_frame = inst.ring.as_ref().and_then(|r| r.header().published());
            let (generation, seq) = pub_frame.map_or((0, 0), |p| (p.generation, p.seq));
            let (cpu_100ns, ram_mib, status_threads) = if inst.gone || pid == 0 { (0, 0, 0) } else { query_process_cpu_ram_threads(pid) };
            let threads = if inst.gone || pid == 0 {
                0
            } else if status_threads > 0 {
                status_threads
            } else {
                proc_threads.remove(&pid).unwrap_or(0)
            };

            let mut fps = 0.0f32;
            let mut cpu_pct = 0.0f32;
            if let Some(prev) = self.prev.get(&i).copied()
                && prev.pid == pid
            {
                let dt = now.saturating_duration_since(prev.at).as_secs_f32();
                if dt >= 0.05 {
                    if generation != 0 && generation == prev.generation {
                        let dp = seq.wrapping_sub(prev.seq) & 0xff_ffff;
                        if dp < 0x80_0000 {
                            fps = (dp as f32 / dt).clamp(0.0, 999.0);
                        }
                    }
                    let dcpu = cpu_100ns.saturating_sub(prev.cpu_100ns) as f64;
                    // 100ns units -> seconds = dcpu / 1e7; normalize by total logical cores.
                    let pct = (dcpu / 10_000_000.0) / (f64::from(dt) * f64::from(logical_cores.max(1))) * 100.0;
                    cpu_pct = (pct as f32).clamp(0.0, 100.0);
                }
            }
            let prev_pid = self.prev.get(&i).map(|p| p.pid);
            if !inst.gone && pid != 0 {
                self.prev.insert(i, PrevSample { pid, at: now, generation, seq, cpu_100ns });
                let hist = self.history.entry(i).or_default();
                if prev_pid.is_some_and(|p| p != pid) {
                    hist.clear();
                }
                if fps >= 0.5 || !hist.is_empty() {
                    if hist.len() >= HISTORY_LEN {
                        hist.pop_front();
                    }
                    hist.push_back(fps);
                }
            } else {
                self.prev.remove(&i);
                self.history.remove(&i);
            }
            let fps_history = self.history.get(&i).map(|h| h.iter().copied().collect()).unwrap_or_default();

            let capture = classify_capture(
                inst.gone,
                compositor.is_some_and(|c| c.is_gpu_live(i)),
                compositor.is_some_and(|c| c.is_dwm_fallback(i)),
                inst.surface.is_some(),
                cfg!(unix),
            );
            let api = inst
                .surface
                .as_ref()
                .map(|s| s.api.clone())
                .or_else(|| inst.viewport.as_ref().map(|v| v.api.clone()))
                .unwrap_or_default();
            let viewport = inst
                .surface
                .as_ref()
                .map(|s| (s.width, s.height))
                .or_else(|| inst.viewport.as_ref().map(|v| (v.width, v.height)))
                .unwrap_or((0, 0));
            let monitor = compositor.map_or(0, |c| c.pane_monitor(i) as u8);
            let copy_hz = monitor_hz.get(usize::from(monitor)).copied().unwrap_or(target_hz).max(30);
            copies.push(CopyPerf {
                index: i,
                name,
                pid,
                gone: inst.gone,
                fps,
                frame_ms: if fps >= 0.5 { 1000.0 / fps } else { 0.0 },
                cpu_pct,
                ram_mib,
                threads,
                capture,
                api,
                viewport,
                monitor,
                monitor_hz: copy_hz,
                fps_history,
            });
        }

        let issues = diagnose_issues(&copies, &system);
        self.snapshot = PerfSnapshot { copies, system, issues };
        &self.snapshot
    }
}

/// Classifies a copy's active capture path without falsely flagging loading panes as
/// `DwmFallback` just because their window/viewport exists.
fn classify_capture(gone: bool, gpu_live: bool, dwm_fallback: bool, has_surface: bool, is_unix: bool) -> CaptureKind {
    if gone {
        CaptureKind::Starting
    } else if gpu_live {
        if is_unix { CaptureKind::PixelCopy } else { CaptureKind::GpuShared }
    } else if dwm_fallback {
        CaptureKind::DwmFallback
    } else if has_surface {
        CaptureKind::GpuShared
    } else {
        CaptureKind::Starting
    }
}

/// Evaluates live metrics and produces concise, actionable callouts when copies have
/// mismatched framerates, GPU VRAM pressure, CPU contention, or fallback capture.
pub fn diagnose_issues(copies: &[CopyPerf], system: &SystemPerf) -> Vec<PerfIssue> {
    let mut issues = Vec::new();

    // 1. Mismatched framerates between active copies (commonly caused by different
    // in-game VSync, FPS cap, or graphics presets per player save). On mixed-refresh
    // multi-monitor setups (e.g. 90 Hz handheld + 60 Hz TV with VSync), normalize each
    // copy against its hosting monitor's refresh rate so VSync-locked copies do not
    // raise a false-positive warning.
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
                let (r_max, r_min) = if r_hi >= r_lo { (r_hi, r_lo) } else { (r_lo, r_hi) };
                if r_min >= r_max * 0.80 {
                    continue;
                }
                if worst.is_none_or(|(_, _, d)| diff > d) {
                    worst = Some((hi, lo, diff));
                }
            }
        }
        if let Some((max_c, min_c, _)) = worst {
            issues.push(PerfIssue {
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
            });
        }
    }

    // 2. GPU VRAM pressure.
    if system.vram_budget_mib > 0 && system.vram_used_mib.saturating_mul(100) >= system.vram_budget_mib.saturating_mul(88) {
        let pct = ((u64::from(system.vram_used_mib) * 100) / u64::from(system.vram_budget_mib)).min(100);
        issues.push(PerfIssue {
            severity: IssueSeverity::Warning,
            title: t!("perf.issue_vram_title", pct = pct),
            detail: t!("perf.issue_vram_detail", used = system.vram_used_mib, budget = system.vram_budget_mib),
        });
    }

    // 3. Aggregate CPU contention.
    let total_cpu: f32 = copies.iter().filter(|c| !c.gone).map(|c| c.cpu_pct).sum();
    let total_threads: u32 = copies.iter().filter(|c| !c.gone).map(|c| c.threads).sum();
    if total_cpu >= 90.0 {
        issues.push(PerfIssue {
            severity: IssueSeverity::Warning,
            title: t!("perf.issue_cpu_title", pct = format!("{total_cpu:.0}")),
            detail: t!("perf.issue_cpu_detail", threads = total_threads, cores = system.logical_cores),
        });
    }

    // 4. Fallback capture path (Windows DWM thumbnail instead of GPU shared texture).
    let dwm_copies: Vec<String> = copies
        .iter()
        .filter(|c| !c.gone && c.capture == CaptureKind::DwmFallback)
        .map(|c| format!("P{}", c.index + 1))
        .collect();
    if !dwm_copies.is_empty() {
        issues.push(PerfIssue {
            severity: IssueSeverity::Info,
            title: t!("perf.issue_dwm_title", players = dwm_copies.join(", ")),
            detail: t!("perf.issue_dwm_detail").to_string(),
        });
    }

    issues
}

// --- Platform telemetry queries --------------------------------------------------------

#[cfg(windows)]
fn query_system_ram_mib() -> (u32, u32) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut st: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    st.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut st) } == 0 {
        return (0, 0);
    }
    let total = (st.ullTotalPhys / (1024 * 1024)) as u32;
    let avail = (st.ullAvailPhys / (1024 * 1024)) as u32;
    (total.saturating_sub(avail), total)
}

#[cfg(windows)]
fn query_process_cpu_ram(pid: u32) -> (u64, u32) {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return (0, 0);
    }
    let mut create: FILETIME = unsafe { std::mem::zeroed() };
    let mut exit: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    let cpu = if unsafe { GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user) } != 0 {
        let k = (u64::from(kernel.dwHighDateTime) << 32) | u64::from(kernel.dwLowDateTime);
        let u = (u64::from(user.dwHighDateTime) << 32) | u64::from(user.dwLowDateTime);
        k.saturating_add(u)
    } else {
        0
    };
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    type GetMem = unsafe extern "system" fn(windows_sys::Win32::Foundation::HANDLE, *mut ProcessMemoryCounters, u32) -> i32;
    let mut ram_mib = 0u32;
    if let Some(p) = super::gpu::system_proc_pub("kernel32.dll", c"K32GetProcessMemoryInfo") {
        let f: GetMem = unsafe { std::mem::transmute(p) };
        let mut mc: ProcessMemoryCounters = unsafe { std::mem::zeroed() };
        mc.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        if unsafe { f(h, &mut mc, mc.cb) } != 0 {
            ram_mib = (mc.working_set_size / (1024 * 1024)) as u32;
        }
    }
    unsafe { CloseHandle(h) };
    (cpu, ram_mib)
}

#[cfg(windows)]
fn query_thread_counts() -> HashMap<u32, u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    let mut map = HashMap::new();
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return map;
    }
    let mut pe: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    if unsafe { Process32FirstW(snap, &mut pe) } != 0 {
        loop {
            map.insert(pe.th32ProcessID, pe.cntThreads);
            if unsafe { Process32NextW(snap, &mut pe) } == 0 {
                break;
            }
        }
    }
    unsafe { CloseHandle(snap) };
    map
}

#[cfg(windows)]
fn query_process_cpu_ram_threads(pid: u32) -> (u64, u32, u32) {
    let (cpu, ram) = query_process_cpu_ram(pid);
    (cpu, ram, 0)
}

#[cfg(windows)]
fn query_vram_mib() -> (u32, u32) {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid(u32, u16, u16, [u8; 8]);
    #[repr(C)]
    struct VideoMemoryInfo {
        budget: u64,
        current_usage: u64,
        available_for_reservation: u64,
        current_reservation: u64,
    }
    const IID_IDXGIFACTORY1: Guid = Guid(0x770aae78, 0xf26f, 0x4dba, [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87]);
    const IID_IDXGIADAPTER3: Guid = Guid(0x645967a4, 0x1392, 0x4310, [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd]);

    type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let Some(p) = super::gpu::system_proc_pub("dxgi.dll", c"CreateDXGIFactory1") else { return (0, 0) };
    let create: CreateFactory1 = unsafe { std::mem::transmute(p) };
    let mut factory = 0usize;
    if unsafe { create(&IID_IDXGIFACTORY1, &mut factory) } < 0 || factory == 0 {
        return (0, 0);
    }
    let release = |obj: usize| {
        if obj != 0 {
            let vt = unsafe { *(obj as *const *const usize) };
            let f: unsafe extern "system" fn(usize) -> u32 = unsafe { std::mem::transmute(*vt.add(2)) };
            unsafe { f(obj) };
        }
    };
    let mut adapter = 0usize;
    let vt_f = unsafe { *(factory as *const *const usize) };
    let enum_adapters1: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 = unsafe { std::mem::transmute(*vt_f.add(12)) };
    let mut out = (0u32, 0u32);
    if unsafe { enum_adapters1(factory, 0, &mut adapter) } >= 0 && adapter != 0 {
        let mut a3 = 0usize;
        let vt_a = unsafe { *(adapter as *const *const usize) };
        let qi: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 = unsafe { std::mem::transmute(*vt_a) };
        if unsafe { qi(adapter, &IID_IDXGIADAPTER3, &mut a3) } >= 0 && a3 != 0 {
            let mut info: VideoMemoryInfo = unsafe { std::mem::zeroed() };
            let vt_a3 = unsafe { *(a3 as *const *const usize) };
            // IDXGIAdapter3::QueryVideoMemoryInfo is slot 14; segment 0 = DXGI_MEMORY_SEGMENT_GROUP_LOCAL.
            let qvmi: unsafe extern "system" fn(usize, u32, u32, *mut VideoMemoryInfo) -> i32 = unsafe { std::mem::transmute(*vt_a3.add(14)) };
            if unsafe { qvmi(a3, 0, 0, &mut info) } >= 0 {
                out = ((info.current_usage / (1024 * 1024)) as u32, (info.budget / (1024 * 1024)) as u32);
            }
            release(a3);
        }
        release(adapter);
    }
    release(factory);
    out
}

#[cfg(unix)]
fn query_system_ram_mib() -> (u32, u32) {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else { return (0, 0) };
    parse_proc_meminfo(&text)
}

#[cfg(unix)]
fn query_process_cpu_ram_threads(pid: u32) -> (u64, u32, u32) {
    let cpu = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| parse_proc_stat_ticks(&s))
        .map(|ticks| ticks.saturating_mul(100_000)) // 100Hz USER_HZ -> 100ns units
        .unwrap_or(0);
    // Read /proc/{pid}/status once to extract both VmRSS and Threads.
    let (ram, threads) = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .map(|s| parse_proc_status_rss_mib(&s))
        .unwrap_or((0, 0));
    (cpu, ram, threads)
}

#[cfg(unix)]
fn query_thread_counts() -> HashMap<u32, u32> {
    HashMap::new()
}

#[cfg(unix)]
fn query_vram_mib() -> (u32, u32) {
    let Ok(rd) = std::fs::read_dir("/sys/class/drm") else { return (0, 0) };
    for entry in rd.flatten() {
        let dev = entry.path().join("device");
        let used = std::fs::read_to_string(dev.join("mem_info_vram_used")).ok().and_then(|s| s.trim().parse::<u64>().ok());
        let total = std::fs::read_to_string(dev.join("mem_info_vram_total")).ok().and_then(|s| s.trim().parse::<u64>().ok());
        if let (Some(u), Some(t)) = (used, total)
            && t > 0
        {
            return ((u / (1024 * 1024)) as u32, (t / (1024 * 1024)) as u32);
        }
    }
    (0, 0)
}

#[cfg_attr(windows, allow(dead_code))]
fn parse_proc_meminfo(text: &str) -> (u32, u32) {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    let total = (total_kb / 1024) as u32;
    let avail = (avail_kb / 1024) as u32;
    (total.saturating_sub(avail), total)
}

#[cfg_attr(windows, allow(dead_code))]
fn parse_proc_stat_ticks(stat: &str) -> Option<u64> {
    let after_comm = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // After `(comm)`, field index 11 is utime (14th field) and 12 is stime (15th field).
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime.saturating_add(stime))
}

#[cfg_attr(windows, allow(dead_code))]
fn parse_proc_status_rss_mib(status: &str) -> (u32, u32) {
    let mut rss_kb = 0u64;
    let mut threads = 0u32;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("Threads:") {
            threads = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    ((rss_kb / 1024) as u32, threads)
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
            cpu_pct,
            ram_mib: 1024,
            threads: 24,
            capture,
            api: "d3d11".into(),
            viewport: (960, 1080),
            monitor: 0,
            monitor_hz: 60,
            fps_history: Vec::new(),
        }
    }

    #[test]
    fn diagnoses_framerate_mismatch_vram_pressure_cpu_and_fallback() {
        let copies = vec![
            mk_copy(0, 120.0, 50.0, CaptureKind::GpuShared),
            mk_copy(1, 60.0, 45.0, CaptureKind::DwmFallback),
        ];
        let sys = SystemPerf { logical_cores: 8, ram_used_mib: 8000, ram_total_mib: 16384, vram_used_mib: 7500, vram_budget_mib: 8000, target_hz: 120 };
        let issues = diagnose_issues(&copies, &sys);
        assert!(issues.iter().any(|i| i.title.contains("Uneven framerates")), "{issues:?}");
        assert!(issues.iter().any(|i| i.title.contains("High GPU memory")), "{issues:?}");
        assert!(issues.iter().any(|i| i.title.contains("High CPU load")), "{issues:?}");
        assert!(issues.iter().any(|i| i.title.contains("Window fallback")), "{issues:?}");
    }

    #[test]
    fn healthy_copies_report_zero_issues() {
        let copies = vec![
            mk_copy(0, 60.0, 22.0, CaptureKind::GpuShared),
            mk_copy(1, 59.0, 24.0, CaptureKind::GpuShared),
        ];
        let sys = SystemPerf { logical_cores: 16, ram_used_mib: 6000, ram_total_mib: 32768, vram_used_mib: 4200, vram_budget_mib: 12000, target_hz: 60 };
        assert!(diagnose_issues(&copies, &sys).is_empty());
    }

    #[test]
    fn parses_linux_proc_metrics() {
        assert_eq!(parse_proc_meminfo("MemTotal:       16384000 kB\nMemAvailable:    8192000 kB\n"), (8000, 16000));
        assert_eq!(parse_proc_stat_ticks("123 (My Game) R 1 2 3 4 5 6 7 8 9 10 250 150 0 0"), Some(400));
        assert_eq!(parse_proc_status_rss_mib("Name:\tgame\nThreads:\t32\nVmRSS:\t  524288 kB\n"), (512, 32));
    }

    #[test]
    fn capture_classification_keeps_loading_panes_starting_and_flags_real_dwm_fallback() {
        assert_eq!(classify_capture(false, false, false, false, false), CaptureKind::Starting);
        assert_eq!(classify_capture(false, false, false, true, false), CaptureKind::GpuShared);
        assert_eq!(classify_capture(false, false, true, false, false), CaptureKind::DwmFallback);
        assert_eq!(classify_capture(false, false, true, true, false), CaptureKind::DwmFallback);
        assert_eq!(classify_capture(false, true, true, true, false), CaptureKind::GpuShared);
        assert_eq!(classify_capture(false, true, false, true, true), CaptureKind::PixelCopy);
        assert_eq!(classify_capture(true, true, true, true, false), CaptureKind::Starting);
    }

    #[test]
    fn mixed_refresh_monitors_suppress_false_positive_uneven_fps_but_flag_real_drops() {
        let sys = SystemPerf { logical_cores: 16, ram_used_mib: 6000, ram_total_mib: 32768, vram_used_mib: 4200, vram_budget_mib: 12000, target_hz: 90 };
        let mut p1 = mk_copy(0, 90.0, 22.0, CaptureKind::GpuShared);
        p1.monitor = 0;
        p1.monitor_hz = 90;
        let mut p2 = mk_copy(1, 60.0, 24.0, CaptureKind::GpuShared);
        p2.monitor = 1;
        p2.monitor_hz = 60;
        // 90 Hz handheld + 60 Hz TV both hitting VSync: no false positive.
        assert!(diagnose_issues(&[p1.clone(), p2.clone()], &sys).is_empty());

        // Half-rate VSync on both monitors (45 FPS on 90 Hz, 30 FPS on 60 Hz): no false positive.
        let mut p1_half = p1.clone();
        p1_half.fps = 45.0;
        let mut p2_half = p2.clone();
        p2_half.fps = 30.0;
        assert!(diagnose_issues(&[p1_half, p2_half], &sys).is_empty());

        // Real drop on the 60 Hz TV (35 FPS while 90 Hz handheld holds 90 FPS): must still warn.
        let mut p2_slow = p2;
        p2_slow.fps = 35.0;
        let issues = diagnose_issues(&[p1, p2_slow], &sys);
        assert!(issues.iter().any(|i| i.title.contains("Uneven framerates")), "{issues:?}");
    }
}
