//! Linux / SteamOS native zero-overhead performance telemetry & live process controls.
//!
//! Uses only `/proc`, `/sys/class/drm`, `hwmon`, and (when present on NVIDIA Linux systems)
//! in-process `libnvidia-ml.so.1` via `dlopen` — never spawns subprocesses like `nvidia-smi`.
//!
//! Process-group aware: under Proton/Wine, `InstanceConn::launch_pid` is the Linux process
//! group leader (`cmd.process_group(0)`), so summing processes whose `pid == pgid` or
//! `pgid == launch_pid` captures the real game `.exe` CPU %, RAM, threads, and DRM `fdinfo`
//! VRAM + GPU engine % accurately on Steam Deck and desktop Linux.

#[cfg(unix)]
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Instant;

use super::GpuSystemSample;

// --- Pure parsers (compiled & unit-tested on both Windows and Linux!) -----------------

pub fn parse_proc_meminfo(text: &str) -> (u32, u32) {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    let total = (total_kb / 1024) as u32;
    let avail = (avail_kb / 1024) as u32;
    (total.saturating_sub(avail), total)
}

/// Parses aggregate system CPU line (`cpu  user nice system idle iowait irq softirq steal`)
/// from `/proc/stat`, returning `(idle_all, total)` ticks.
pub fn parse_proc_stat_system(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    if vals.len() < 4 {
        return None;
    }
    let idle = vals[3].saturating_add(vals.get(4).copied().unwrap_or(0));
    let total: u64 = vals.iter().copied().fold(0u64, u64::saturating_add);
    Some((idle, total))
}

/// Parses `/proc/<pid>/stat`, returning `(pgid, utime + stime)` ticks.
pub fn parse_proc_stat_pgid_and_ticks(stat: &str) -> Option<(u32, u64)> {
    let after_comm = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // After `(comm)`: 0=state, 1=ppid, 2=pgrp (5th field), ..., 11=utime (14th), 12=stime (15th).
    let pgid: u32 = fields.get(2)?.parse().ok()?;
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some((pgid, utime.saturating_add(stime)))
}

pub fn parse_proc_status_rss_mib(status: &str) -> (u32, u32) {
    let mut rss_kb = 0u64;
    let mut threads = 0u32;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("Threads:") {
            threads = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    ((rss_kb / 1024) as u32, threads)
}

/// Parsed DRM `fdinfo` counters from Linux kernel 5.19+ (`amdgpu`, `i915`, `xe`, `nouveau`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrmFdInfo {
    pub client_id: Option<u64>,
    pub vram_bytes: u64,
    pub engine_ns: u64,
}

/// Parses a `/proc/<pid>/fdinfo/<fd>` file for standardized DRM usage stats.
pub fn parse_drm_fdinfo(text: &str) -> Option<DrmFdInfo> {
    let mut is_drm = false;
    let mut info = DrmFdInfo::default();
    let mut resident_vram = 0u64;
    let mut memory_vram = 0u64;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key == "drm-driver" || key == "drm-pdev" {
            is_drm = true;
        } else if key == "drm-client-id" {
            is_drm = true;
            info.client_id = val.parse().ok();
        } else if key == "drm-memory-vram" {
            is_drm = true;
            memory_vram = memory_vram.max(parse_size_bytes(val));
        } else if key == "drm-resident-vram" || key == "drm-resident-local0" {
            is_drm = true;
            resident_vram = resident_vram.max(parse_size_bytes(val));
        } else if key == "drm-engine-gfx" || key == "drm-engine-render" || key == "drm-engine-rcs" {
            is_drm = true;
            info.engine_ns = info.engine_ns.max(parse_time_ns(val));
        }
    }
    if !is_drm {
        return None;
    }
    info.vram_bytes = if resident_vram > 0 {
        resident_vram
    } else {
        memory_vram
    };
    Some(info)
}

fn parse_size_bytes(s: &str) -> u64 {
    let mut parts = s.split_whitespace();
    let num: u64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    match parts.next().unwrap_or("") {
        "KiB" | "kB" | "KB" => num.saturating_mul(1024),
        "MiB" | "MB" => num.saturating_mul(1024 * 1024),
        "GiB" | "GB" => num.saturating_mul(1024 * 1024 * 1024),
        _ => num,
    }
}

fn parse_time_ns(s: &str) -> u64 {
    let mut parts = s.split_whitespace();
    let num: u64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    match parts.next().unwrap_or("ns") {
        "us" | "µs" => num.saturating_mul(1_000),
        "ms" => num.saturating_mul(1_000_000),
        "s" => num.saturating_mul(1_000_000_000),
        _ => num,
    }
}

// --- Live Linux implementation --------------------------------------------------------

#[cfg(unix)]
pub fn query_system_cpu_ticks() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    parse_proc_stat_system(&text)
}

#[cfg(unix)]
pub fn query_system_ram_mib() -> (u32, u32) {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    parse_proc_meminfo(&text)
}

/// Collects all Linux PIDs belonging to each tracked process group (`launch_pid`), plus
/// their aggregated `(cpu_100ns, ram_mib, threads)`.
#[cfg(unix)]
pub fn query_process_groups(launch_pids: &[u32]) -> HashMap<u32, (u64, u32, u32, Vec<u32>)> {
    let targets: HashSet<u32> = launch_pids.iter().copied().filter(|&p| p != 0).collect();
    let mut out: HashMap<u32, (u64, u32, u32, Vec<u32>)> = HashMap::new();
    if targets.is_empty() {
        return out;
    }
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in rd.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((pgid, ticks)) = parse_proc_stat_pgid_and_ticks(&stat) else {
            continue;
        };
        let owner = if targets.contains(&pid) {
            pid
        } else if targets.contains(&pgid) {
            pgid
        } else {
            continue;
        };
        let (ram, threads) = std::fs::read_to_string(entry.path().join("status"))
            .ok()
            .map(|s| parse_proc_status_rss_mib(&s))
            .unwrap_or((0, 0));
        let e = out.entry(owner).or_insert((0, 0, 0, Vec::new()));
        // 100 Hz USER_HZ -> 100 ns units (10 ms = 100_000 * 100ns).
        e.0 = e.0.saturating_add(ticks.saturating_mul(100_000));
        e.1 = e.1.saturating_add(ram);
        e.2 = e.2.saturating_add(threads);
        e.3.push(pid);
    }
    out
}

#[cfg(unix)]
const DRM_SYSFS_REPROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(unix)]
#[derive(Default)]
pub struct PlatformGpuSampler {
    prev_engine_ns: HashMap<u32, (Instant, u64)>,
    proc_gpu_pct: HashMap<u32, f32>,
    proc_vram_mib: HashMap<u32, u32>,
    gpu_pct_ema: Option<f32>,
    drm_sysfs: Option<CachedDrmSysfs>,
    drm_sysfs_probed: bool,
    drm_sysfs_reprobe_at: Option<Instant>,
    nvml: Option<NvmlHandle>,
    nvml_tried: bool,
}

#[cfg(unix)]
impl PlatformGpuSampler {
    pub fn sample_groups(
        &mut self,
        groups: &HashMap<u32, (u64, u32, u32, Vec<u32>)>,
        now: Instant,
        mode: super::SampleMode,
    ) -> GpuSystemSample {
        self.proc_gpu_pct.clear();
        self.proc_vram_mib.clear();
        if mode == super::SampleMode::Full {
            self.prev_engine_ns.retain(|k, _| groups.contains_key(k));
        } else {
            self.prev_engine_ns.clear();
        }

        if !self.drm_sysfs_probed {
            self.drm_sysfs_probed = true;
            self.drm_sysfs = discover_drm_sysfs_in(Path::new("/sys/class/drm"));
        }
        let (mut out, stale) = self.drm_sysfs.as_ref().map_or_else(
            || (GpuSystemSample::default(), false),
            read_cached_drm_sysfs,
        );
        if stale
            && self
                .drm_sysfs_reprobe_at
                .is_none_or(|t| now.saturating_duration_since(t) >= DRM_SYSFS_REPROBE_INTERVAL)
        {
            self.drm_sysfs_reprobe_at = Some(now);
            self.drm_sysfs = discover_drm_sysfs_in(Path::new("/sys/class/drm"));
            if let Some(paths) = self.drm_sysfs.as_ref() {
                out = read_cached_drm_sysfs(paths).0;
            }
        }

        // Try optional NVML on NVIDIA Linux systems when sysfs DRM didn't supply VRAM/busy%.
        if out.vram_budget_mib == 0 || out.gpu_pct.is_none() {
            if !self.nvml_tried {
                self.nvml_tried = true;
                self.nvml = NvmlHandle::open();
            }
            if let Some(nvml) = &self.nvml {
                nvml.fill_system(&mut out);
            }
        }

        // Per-group DRM fdinfo VRAM + GPU engine % (works on Steam Deck / AMD / Intel / Nouveau).
        // Skipped in `SampleMode::SystemOnly` so handheld auto-pacing never walks `/proc/<pid>/fd`.
        let fd_sum = if mode == super::SampleMode::Full {
            let mut sum_group_gpu = 0.0f32;
            let mut any_group_gpu = false;
            let nvml_procs = self.nvml.as_ref().map(|n| n.query_process_vram());

            for (&launch_pid, (_, _, _, member_pids)) in groups {
                let (fd_vram, fd_engine_ns) = query_group_drm_fdinfo(member_pids);
                let mut vram_mib = if fd_vram > 0 {
                    Some((fd_vram / (1024 * 1024)) as u32)
                } else {
                    None
                };
                if vram_mib.is_none()
                    && let Some(nv_map) = &nvml_procs
                {
                    let nv_bytes: u64 = member_pids
                        .iter()
                        .filter_map(|p| nv_map.get(p))
                        .copied()
                        .sum();
                    if nv_bytes > 0 {
                        vram_mib = Some((nv_bytes / (1024 * 1024)) as u32);
                    }
                }
                if let Some(v) = vram_mib {
                    self.proc_vram_mib.insert(launch_pid, v);
                }

                if fd_engine_ns > 0 {
                    if let Some((prev_at, prev_ns)) = self.prev_engine_ns.get(&launch_pid).copied()
                    {
                        let dt_ns = now.saturating_duration_since(prev_at).as_nanos() as f64;
                        if dt_ns >= 50_000_000.0 {
                            let d_ns = fd_engine_ns.saturating_sub(prev_ns) as f64;
                            let pct = ((d_ns / dt_ns) * 100.0) as f32;
                            let clamped = pct.clamp(0.0, 100.0);
                            self.proc_gpu_pct.insert(launch_pid, clamped);
                            sum_group_gpu += clamped;
                            any_group_gpu = true;
                        }
                    }
                    self.prev_engine_ns.insert(launch_pid, (now, fd_engine_ns));
                }
            }
            any_group_gpu.then_some(sum_group_gpu.clamp(0.0, 100.0))
        } else {
            None
        };

        // Combine kernel time-integrated DRM fdinfo engine % with an EMA over sysfs
        // `gpu_busy_percent` so frame-paced workloads (e.g. 30/45 FPS on Steam Deck) report
        // steady GPU utilization instead of bouncing 0% <-> 100% on instantaneous samples.
        self.gpu_pct_ema = smooth_linux_gpu_pct(self.gpu_pct_ema, out.gpu_pct, fd_sum);
        out.gpu_pct = self.gpu_pct_ema;
        out
    }

    pub fn process_gpu_pct(&self, launch_pid: u32) -> Option<f32> {
        self.proc_gpu_pct.get(&launch_pid).copied()
    }

    pub fn process_vram_mib(&self, launch_pid: u32) -> Option<u32> {
        self.proc_vram_mib.get(&launch_pid).copied()
    }
}

/// Smooths Linux GPU utilization by combining kernel time-integrated `drm-engine` fdinfo
/// (`fdinfo_sum`, summed over the full sample window) with an EMA over instantaneous sysfs
/// `gpu_busy_percent` (`sysfs_busy`), eliminating 0% <-> 100% inter-frame flicker when
/// games are frame-paced.
pub fn smooth_linux_gpu_pct(
    prev_ema: Option<f32>,
    sysfs_busy: Option<f32>,
    fdinfo_sum: Option<f32>,
) -> Option<f32> {
    let target = match (
        fdinfo_sum.map(|v| v.clamp(0.0, 100.0)),
        sysfs_busy.map(|v| v.clamp(0.0, 100.0)),
    ) {
        (Some(fd), Some(sys)) if fd >= 1.0 => {
            if sys < 1.0 {
                // Instantaneous 0% inter-frame idle gap while DRM clients actively rendered.
                fd
            } else {
                (fd * 0.80 + sys * 0.20).max(fd).clamp(0.0, 100.0)
            }
        }
        (Some(fd), None) => fd,
        (_, Some(sys)) => sys,
        (None, None) => return prev_ema,
    };
    let smoothed = match prev_ema {
        Some(prev) => prev * 0.65 + target * 0.35,
        None => target,
    };
    Some(smoothed.clamp(0.0, 100.0))
}

/// Computes effective `(used_mib, total_mib, unified_apu)` for AMDGPU / Linux DRM devices.
/// On unified-memory APUs (e.g. Steam Deck's 1 GiB BIOS VRAM carve-out + 6-8 GiB GTT pool),
/// combines `vram + gtt` when `vram_total <= 2 GiB` and `gtt_total > vram_total` so live
/// telemetry reflects true shared GPU headroom instead of false-alarming at 95% carve-out.
pub fn effective_amdgpu_vram_mib(
    vram_used: u64,
    vram_total: u64,
    gtt_used: Option<u64>,
    gtt_total: Option<u64>,
) -> (u32, u32, bool) {
    const TWO_GIB: u64 = 2 * 1024 * 1024 * 1024;
    if vram_total > 0
        && vram_total <= TWO_GIB
        && let Some(gt) = gtt_total
        && gt > vram_total
    {
        let gu = gtt_used.unwrap_or(0);
        let used = (vram_used.saturating_add(gu) / (1024 * 1024)) as u32;
        let total = (vram_total.saturating_add(gt) / (1024 * 1024)) as u32;
        return (used.min(total), total, true);
    }
    (
        (vram_used / (1024 * 1024)) as u32,
        (vram_total / (1024 * 1024)) as u32,
        false,
    )
}

/// Cached `/sys/class/drm/cardN/device` and `hwmon` paths discovered once per sampler
/// so 2 Hz telemetry reads sysfs attributes directly without re-enumerating directories.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CachedDrmSysfs {
    vram_used: Option<PathBuf>,
    vram_total: Option<PathBuf>,
    gtt_used: Option<PathBuf>,
    gtt_total: Option<PathBuf>,
    gpu_busy: Option<PathBuf>,
    temp_input: Option<PathBuf>,
    power_input: Option<PathBuf>,
    gpu_name: Option<String>,
}

fn discover_drm_sysfs_in(drm_root: &Path) -> Option<CachedDrmSysfs> {
    let rd = std::fs::read_dir(drm_root).ok()?;
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let fname = entry.file_name();
        let Some(name_s) = fname.to_str() else {
            continue;
        };
        if !name_s.starts_with("card") || name_s.contains('-') {
            continue;
        }
        let dev = entry.path().join("device");
        let probe_u64 = |name: &str| {
            let p = dev.join(name);
            std::fs::read_to_string(&p)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|_| p)
        };
        let probe_f32 = |name: &str| {
            let p = dev.join(name);
            std::fs::read_to_string(&p)
                .ok()
                .and_then(|s| s.trim().parse::<f32>().ok())
                .map(|_| p)
        };
        let vram_used = probe_u64("mem_info_vram_used");
        let vram_total = probe_u64("mem_info_vram_total");
        let gtt_used = probe_u64("mem_info_gtt_used");
        let gtt_total = probe_u64("mem_info_gtt_total");
        let gpu_busy = probe_f32("gpu_busy_percent");
        if vram_total.is_none() && gpu_busy.is_none() {
            continue;
        }
        let (temp_input, power_input) = discover_drm_hwmon(&dev.join("hwmon"));
        let gpu_name = read_drm_gpu_name(&dev);
        return Some(CachedDrmSysfs {
            vram_used,
            vram_total,
            gtt_used,
            gtt_total,
            gpu_busy,
            temp_input,
            power_input,
            gpu_name,
        });
    }
    None
}

fn discover_drm_hwmon(hwmon_dir: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(hwmon_dir) else {
        return (None, None);
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let mut temp_path = None;
    let mut power_path = None;
    for entry in entries {
        let p = entry.path();
        if temp_path.is_none() {
            let cand = p.join("temp1_input");
            if std::fs::read_to_string(&cand)
                .ok()
                .and_then(|s| s.trim().parse::<i64>().ok())
                .is_some()
            {
                temp_path = Some(cand);
            }
        }
        if power_path.is_none() {
            for attr in ["power1_average", "power1_input"] {
                let cand = p.join(attr);
                if std::fs::read_to_string(&cand)
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .is_some()
                {
                    power_path = Some(cand);
                    break;
                }
            }
        }
    }
    (temp_path, power_path)
}

fn read_cached_drm_sysfs(paths: &CachedDrmSysfs) -> (GpuSystemSample, bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static APU_LOGGED: AtomicBool = AtomicBool::new(false);

    let mut stale = false;
    let mut read_str = |opt: &Option<PathBuf>| -> Option<String> {
        let p = opt.as_ref()?;
        match std::fs::read_to_string(p) {
            Ok(s) => Some(s),
            Err(err) => {
                if err.kind() == std::io::ErrorKind::NotFound {
                    stale = true;
                }
                None
            }
        }
    };
    let mut out = GpuSystemSample::default();
    let used = read_str(&paths.vram_used).and_then(|s| s.trim().parse::<u64>().ok());
    let total = read_str(&paths.vram_total).and_then(|s| s.trim().parse::<u64>().ok());
    let gtt_used = read_str(&paths.gtt_used).and_then(|s| s.trim().parse::<u64>().ok());
    let gtt_total = read_str(&paths.gtt_total).and_then(|s| s.trim().parse::<u64>().ok());
    if let (Some(u), Some(t)) = (used, total)
        && t > 0
    {
        let (eff_u, eff_t, unified) = effective_amdgpu_vram_mib(u, t, gtt_used, gtt_total);
        out.vram_used_mib = eff_u;
        out.vram_budget_mib = eff_t;
        if unified && !APU_LOGGED.swap(true, Ordering::AcqRel) {
            peerparty_launcher_rt::logging::shell_note(&format!(
                "perf: AMD APU unified GPU memory detected (vram={}/{} MiB + gtt={}/{} MiB -> {eff_u}/{eff_t} MiB)",
                u / (1024 * 1024),
                t / (1024 * 1024),
                gtt_used.unwrap_or(0) / (1024 * 1024),
                gtt_total.unwrap_or(0) / (1024 * 1024),
            ));
        }
    }
    if let Some(b) = read_str(&paths.gpu_busy).and_then(|s| s.trim().parse::<f32>().ok()) {
        out.gpu_pct = Some(b.clamp(0.0, 100.0));
    }
    if let Some(mc) = read_str(&paths.temp_input).and_then(|s| s.trim().parse::<i64>().ok())
        && (10_000..=130_000).contains(&mc)
    {
        out.gpu_temp_c = Some(mc as f32 / 1000.0);
    }
    if let Some(uw) = read_str(&paths.power_input).and_then(|s| s.trim().parse::<u64>().ok())
        && uw > 0
    {
        out.gpu_power_w = Some(uw as f32 / 1_000_000.0);
    }
    if let Some(n) = paths.gpu_name.as_ref() {
        out.gpu_name = n.clone();
    }
    (out, stale)
}

fn read_drm_gpu_name(dev: &Path) -> Option<String> {
    if let Ok(s) = std::fs::read_to_string(dev.join("product_name")) {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    let vendor = std::fs::read_to_string(dev.join("vendor"))
        .ok()
        .unwrap_or_default();
    let v = vendor.trim().to_ascii_lowercase();
    let label = match v.as_str() {
        "0x1002" => "AMD GPU",
        "0x10de" => "NVIDIA GPU",
        "0x8086" => "Intel GPU",
        _ => return None,
    };
    Some(label.to_string())
}

#[cfg(unix)]
fn query_group_drm_fdinfo(pids: &[u32]) -> (u64, u64) {
    let mut seen_clients: HashSet<u64> = HashSet::new();
    let mut total_vram = 0u64;
    let mut total_engine_ns = 0u64;
    for &pid in pids {
        let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        let fdinfo_dir = std::path::PathBuf::from(format!("/proc/{pid}/fdinfo"));
        for entry in rd.flatten() {
            // Only DRM render/card nodes emit `drm-*` fdinfo; filtering via symlink target
            // skips hundreds of pipes, sockets, DLLs, and eventfds per Wine/Proton process.
            let Ok(target) = std::fs::read_link(entry.path()) else {
                continue;
            };
            if !target.to_str().is_some_and(|s| s.starts_with("/dev/dri/")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(fdinfo_dir.join(entry.file_name())) else {
                continue;
            };
            let Some(info) = parse_drm_fdinfo(&text) else {
                continue;
            };
            if let Some(cid) = info.client_id
                && !seen_clients.insert(cid)
            {
                continue;
            }
            total_vram = total_vram.saturating_add(info.vram_bytes);
            total_engine_ns = total_engine_ns.saturating_add(info.engine_ns);
        }
    }
    (total_vram, total_engine_ns)
}

/// Parses a Linux sysfs CPU list (e.g. `"0,4"`, `"0-1"`, `"0-3,8-11"`) into sorted,
/// deduplicated logical CPU indices.
pub fn parse_cpu_list(spec: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in spec.trim().split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                let (start, end) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                for cpu in start..=end.min(start.saturating_add(1024)) {
                    out.push(cpu);
                }
            }
        } else if let Ok(cpu) = p.parse::<usize>() {
            out.push(cpu);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Partitions physical-core SMT sibling groups fairly across `count` split-screen copies
/// so no two copies share SMT siblings of the same physical core when `groups.len() >= count`.
///
/// On a 4C/8T handheld (e.g. `[[0,1],[2,3],[4,5],[6,7]]` or `[[0,4],[1,5],[2,6],[3,7]]`),
/// 2 players receive 2 dedicated physical cores (4 logical CPUs) each with zero cross-copy
/// SMT contention.
pub fn partition_physical_cores(groups: &[Vec<usize>], count: usize) -> Vec<Vec<usize>> {
    if count == 0 {
        return Vec::new();
    }
    if count == 1 || groups.is_empty() {
        let mut all: Vec<usize> = groups.iter().flat_map(|g| g.iter().copied()).collect();
        all.sort_unstable();
        all.dedup();
        return vec![all; count];
    }
    if groups.len() >= count {
        let base = groups.len() / count;
        let rem = groups.len() % count;
        let mut out = Vec::with_capacity(count);
        let mut cursor = 0usize;
        for slot in 0..count {
            let take = base + usize::from(slot < rem);
            let mut cpus: Vec<usize> = groups[cursor..cursor + take]
                .iter()
                .flat_map(|g| g.iter().copied())
                .collect();
            cpus.sort_unstable();
            cpus.dedup();
            out.push(cpus);
            cursor += take;
        }
        return out;
    }
    let mut all: Vec<usize> = groups.iter().flat_map(|g| g.iter().copied()).collect();
    all.sort_unstable();
    all.dedup();
    if all.len() >= count * 2 {
        let per = all.len() / count;
        let mut out = Vec::with_capacity(count);
        for slot in 0..count {
            let start = slot * per;
            let end = if slot + 1 == count {
                all.len()
            } else {
                start + per
            };
            out.push(all[start..end].to_vec());
        }
        return out;
    }
    vec![all; count]
}

#[cfg(unix)]
fn read_linux_physical_core_groups(total_cpus: usize) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for cpu in 0..total_cpus {
        let path = format!("/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list");
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .map(|s| parse_cpu_list(&s))
            .unwrap_or_default();
        let group = if parsed.is_empty() { vec![cpu] } else { parsed };
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    groups.sort_by_key(|g| g.first().copied().unwrap_or(usize::MAX));
    groups
}

#[cfg(unix)]
fn cpu_set_from_list(cpus: &[usize]) -> libc::cpu_set_t {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    unsafe { libc::CPU_ZERO(&mut set) };
    for &cpu in cpus {
        if cpu < libc::CPU_SETSIZE as usize {
            unsafe { libc::CPU_SET(cpu, &mut set) };
        }
    }
    set
}

/// Computes the topology-aware physical-core CPU partition for copy `slot` of `count`.
/// Returns `(assigned_cpus, physical_core_count)` when partitioning applies (`total_cpus >= 4`).
#[cfg(unix)]
pub fn slot_cpu_partition(slot: usize, count: usize) -> Option<(Vec<usize>, usize)> {
    let total_cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
    if total_cpus < 4 || count < 2 || slot >= count {
        return None;
    }
    let groups = read_linux_physical_core_groups(total_cpus);
    let partitions = partition_physical_cores(&groups, count);
    let cpus = partitions.get(slot)?.clone();
    if cpus.is_empty() {
        return None;
    }
    let phys_cores = groups
        .iter()
        .filter(|g| g.iter().any(|c| cpus.contains(c)))
        .count();
    Some((cpus, phys_cores))
}

/// Formats a logical CPU list as Proton's `PROTON_CPU_TOPOLOGY` / `WINE_CPU_TOPOLOGY`
/// value (`"<count>:<c0>,<c1>,..."`).
#[cfg(unix)]
pub fn format_proton_cpu_topology(cpus: &[usize]) -> Option<String> {
    if cpus.is_empty() {
        return None;
    }
    let list = cpus
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    Some(format!("{}:{list}", cpus.len()))
}

/// Applies topology-aware physical-core CPU affinity to `pid` for copy `slot` of `count`
/// at launch time. Returns `(assigned_cpus, physical_core_count)` when applied.
#[cfg(unix)]
pub fn apply_cpu_affinity_pid(pid: u32, slot: usize, count: usize) -> Option<(Vec<usize>, usize)> {
    let (cpus, phys_cores) = slot_cpu_partition(slot, count)?;
    let set = cpu_set_from_list(&cpus);
    let rc = unsafe {
        libc::sched_setaffinity(
            pid as libc::pid_t,
            std::mem::size_of::<libc::cpu_set_t>(),
            &set,
        )
    };
    if rc != 0 {
        return None;
    }
    Some((cpus, phys_cores))
}

/// Enumerates all numeric Linux thread IDs (TIDs) under `<proc_root>/<pid>/task`,
/// falling back to `[pid]` when the task directory is unreadable or empty.
fn enumerate_task_tids_in(proc_root: &Path, pid: u32) -> Vec<u32> {
    let task_dir = proc_root.join(pid.to_string()).join("task");
    let Ok(entries) = std::fs::read_dir(task_dir) else {
        return vec![pid];
    };
    let mut tids: Vec<u32> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&tid| tid != 0)
        .collect();
    if tids.is_empty() {
        vec![pid]
    } else {
        tids.sort_unstable();
        tids
    }
}

/// Enumerates all numeric Linux thread IDs (TIDs) under `/proc/<pid>/task`,
/// falling back to `[pid]` if unreadable.
#[cfg(unix)]
fn enumerate_task_tids(pid: u32) -> Vec<u32> {
    enumerate_task_tids_in(Path::new("/proc"), pid)
}

/// Applies or resets topology-aware Linux `sched_setaffinity` live across every thread
/// (`/proc/<pid>/task`) in each copy's process group.
#[cfg(unix)]
pub fn apply_cpu_balance_live(launch_pids: &[u32], enable: bool) -> usize {
    let total_cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    let active: Vec<u32> = launch_pids.iter().copied().filter(|&p| p != 0).collect();
    if active.is_empty() {
        return 0;
    }
    let groups = query_process_groups(&active);
    let mut applied = 0usize;
    let count = active.len();
    let partitions = if enable && count >= 2 && total_cpus >= 4 {
        let phys_groups = read_linux_physical_core_groups(total_cpus);
        Some(partition_physical_cores(&phys_groups, count))
    } else {
        None
    };
    let all_cpus: Vec<usize> = (0..total_cpus).collect();
    for (slot, launch_pid) in active.into_iter().enumerate() {
        let Some((_, _, _, member_pids)) = groups.get(&launch_pid) else {
            continue;
        };
        let cpus = partitions
            .as_ref()
            .and_then(|p| p.get(slot))
            .map(|v| v.as_slice())
            .unwrap_or(&all_cpus);
        let set = cpu_set_from_list(cpus);
        let mut ok_any = false;
        for &pid in member_pids {
            for tid in enumerate_task_tids(pid) {
                let rc = unsafe {
                    libc::sched_setaffinity(
                        tid as libc::pid_t,
                        std::mem::size_of::<libc::cpu_set_t>(),
                        &set,
                    )
                };
                if rc == 0 {
                    ok_any = true;
                }
            }
        }
        if ok_any {
            applied += 1;
        }
    }
    applied
}

/// Adjusts Linux thread niceness (`-5` when boosted, `0` when normal) across every thread
/// (`/proc/<pid>/task`) in each copy's process group if permitted.
#[cfg(unix)]
pub fn apply_priority_boost_live(launch_pids: &[u32], boost: bool) -> usize {
    let active: Vec<u32> = launch_pids.iter().copied().filter(|&p| p != 0).collect();
    if active.is_empty() {
        return 0;
    }
    let groups = query_process_groups(&active);
    let prio = if boost { -5 } else { 0 };
    let mut applied = 0usize;
    for launch_pid in active {
        let Some((_, _, _, member_pids)) = groups.get(&launch_pid) else {
            continue;
        };
        let mut ok_any = false;
        for &pid in member_pids {
            for tid in enumerate_task_tids(pid) {
                if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, prio) } == 0 {
                    ok_any = true;
                }
            }
        }
        if ok_any {
            applied += 1;
        }
    }
    applied
}

// --- Optional in-process NVIDIA NVML loader on Linux ----------------------------------

#[cfg(unix)]
struct NvmlHandle {
    lib: *mut libc::c_void,
    dev: *mut libc::c_void,
    get_name: Option<unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_char, u32) -> i32>,
    get_util: Option<unsafe extern "C" fn(*mut libc::c_void, *mut NvmlUtilization) -> i32>,
    get_mem: Option<unsafe extern "C" fn(*mut libc::c_void, *mut NvmlMemory) -> i32>,
    get_temp: Option<unsafe extern "C" fn(*mut libc::c_void, u32, *mut u32) -> i32>,
    get_power: Option<unsafe extern "C" fn(*mut libc::c_void, *mut u32) -> i32>,
    get_gfx_procs:
        Option<unsafe extern "C" fn(*mut libc::c_void, *mut u32, *mut NvmlProcessInfo) -> i32>,
    shutdown: Option<unsafe extern "C" fn() -> i32>,
}

#[cfg(unix)]
#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[cfg(unix)]
#[repr(C)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[cfg(unix)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmlProcessInfo {
    pid: u32,
    used_gpu_memory: u64,
    gpu_instance_id: u32,
    compute_instance_id: u32,
}

#[cfg(unix)]
impl NvmlHandle {
    fn open() -> Option<Self> {
        let lib = unsafe {
            libc::dlopen(
                c"libnvidia-ml.so.1".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            )
        };
        if lib.is_null() {
            return None;
        }
        let sym = |name: &std::ffi::CStr| -> Option<*mut libc::c_void> {
            let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
            (!p.is_null()).then_some(p)
        };
        let init_p = match sym(c"nvmlInit_v2").or_else(|| sym(c"nvmlInit")) {
            Some(p) => p,
            None => {
                unsafe { libc::dlclose(lib) };
                return None;
            }
        };
        let init: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(init_p) };
        if unsafe { init() } != 0 {
            unsafe { libc::dlclose(lib) };
            return None;
        }
        let shutdown_p = sym(c"nvmlShutdown");
        let close_nvml = |lib: *mut libc::c_void, sh: Option<*mut libc::c_void>| {
            if let Some(sh) = sh {
                let f: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(sh) };
                unsafe { f() };
            }
            unsafe { libc::dlclose(lib) };
        };
        let get_dev_p = match sym(c"nvmlDeviceGetHandleByIndex_v2")
            .or_else(|| sym(c"nvmlDeviceGetHandleByIndex"))
        {
            Some(p) => p,
            None => {
                close_nvml(lib, shutdown_p);
                return None;
            }
        };
        let get_dev: unsafe extern "C" fn(u32, *mut *mut libc::c_void) -> i32 =
            unsafe { std::mem::transmute(get_dev_p) };
        let mut dev = std::ptr::null_mut();
        if unsafe { get_dev(0, &mut dev) } != 0 || dev.is_null() {
            close_nvml(lib, shutdown_p);
            return None;
        }
        Some(Self {
            lib,
            dev,
            get_name: sym(c"nvmlDeviceGetName").map(|p| unsafe { std::mem::transmute(p) }),
            get_util: sym(c"nvmlDeviceGetUtilizationRates")
                .map(|p| unsafe { std::mem::transmute(p) }),
            get_mem: sym(c"nvmlDeviceGetMemoryInfo").map(|p| unsafe { std::mem::transmute(p) }),
            get_temp: sym(c"nvmlDeviceGetTemperature").map(|p| unsafe { std::mem::transmute(p) }),
            get_power: sym(c"nvmlDeviceGetPowerUsage").map(|p| unsafe { std::mem::transmute(p) }),
            get_gfx_procs: sym(c"nvmlDeviceGetGraphicsRunningProcesses_v3")
                .or_else(|| sym(c"nvmlDeviceGetGraphicsRunningProcesses_v2"))
                .map(|p| unsafe { std::mem::transmute(p) }),
            shutdown: shutdown_p.map(|p| unsafe { std::mem::transmute(p) }),
        })
    }

    fn fill_system(&self, out: &mut GpuSystemSample) {
        if out.gpu_name.is_empty()
            && let Some(f) = self.get_name
        {
            let mut buf = [0u8; 96];
            if unsafe { f(self.dev, buf.as_mut_ptr().cast(), buf.len() as u32) } == 0 {
                let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                out.gpu_name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
            }
        }
        if out.gpu_pct.is_none()
            && let Some(f) = self.get_util
        {
            let mut u = NvmlUtilization { gpu: 0, memory: 0 };
            if unsafe { f(self.dev, &mut u) } == 0 {
                out.gpu_pct = Some((u.gpu as f32).clamp(0.0, 100.0));
            }
        }
        if out.vram_budget_mib == 0
            && let Some(f) = self.get_mem
        {
            let mut m = NvmlMemory {
                total: 0,
                free: 0,
                used: 0,
            };
            if unsafe { f(self.dev, &mut m) } == 0 && m.total > 0 {
                out.vram_used_mib = (m.used / (1024 * 1024)) as u32;
                out.vram_budget_mib = (m.total / (1024 * 1024)) as u32;
            }
        }
        if out.gpu_temp_c.is_none()
            && let Some(f) = self.get_temp
        {
            let mut t = 0u32;
            if unsafe { f(self.dev, 0, &mut t) } == 0 && (10..=130).contains(&t) {
                out.gpu_temp_c = Some(t as f32);
            }
        }
        if out.gpu_power_w.is_none()
            && let Some(f) = self.get_power
        {
            let mut mw = 0u32;
            if unsafe { f(self.dev, &mut mw) } == 0 && mw > 0 {
                out.gpu_power_w = Some(mw as f32 / 1000.0);
            }
        }
    }

    fn query_process_vram(&self) -> HashMap<u32, u64> {
        let Some(f) = self.get_gfx_procs else {
            return HashMap::new();
        };
        collect_nvml_process_vram(|count, ptr| unsafe { f(self.dev, count, ptr) })
    }
}

#[cfg(unix)]
const NVML_ERROR_INSUFFICIENT_SIZE: i32 = 7;
#[cfg(unix)]
const NVML_MAX_PROCESSES: usize = 512;

#[cfg(unix)]
fn collect_nvml_process_vram(
    mut query: impl FnMut(&mut u32, *mut NvmlProcessInfo) -> i32,
) -> HashMap<u32, u64> {
    let mut map = HashMap::new();
    let mut count = 64u32;
    let mut stack_buf = [NvmlProcessInfo::default(); 64];
    let rc = query(&mut count, stack_buf.as_mut_ptr());
    if rc == 0 {
        for info in &stack_buf[..(count as usize).min(stack_buf.len())] {
            if info.pid != 0 && info.used_gpu_memory != u64::MAX {
                map.insert(info.pid, info.used_gpu_memory);
            }
        }
        return map;
    }
    if rc == NVML_ERROR_INSUFFICIENT_SIZE && count as usize > stack_buf.len() {
        let cap = (count as usize).saturating_add(8).min(NVML_MAX_PROCESSES);
        let mut heap_buf = vec![NvmlProcessInfo::default(); cap];
        let mut retry_count = cap as u32;
        if query(&mut retry_count, heap_buf.as_mut_ptr()) == 0 {
            for info in &heap_buf[..(retry_count as usize).min(heap_buf.len())] {
                if info.pid != 0 && info.used_gpu_memory != u64::MAX {
                    map.insert(info.pid, info.used_gpu_memory);
                }
            }
        }
    }
    map
}

#[cfg(unix)]
impl Drop for NvmlHandle {
    fn drop(&mut self) {
        if let Some(sh) = self.shutdown {
            unsafe { sh() };
        }
        unsafe { libc::dlclose(self.lib) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_task_tids_reads_numeric_entries_and_falls_back_to_pid() {
        let uniq = format!(
            "peerparty-tids-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let root = std::env::temp_dir().join(uniq);

        // Unreadable/missing `/proc/<pid>/task` falls back to `[pid]`.
        assert_eq!(enumerate_task_tids_in(&root, 4242), vec![4242]);

        // Empty task directory also falls back to `[pid]`.
        let empty_task = root.join("5000").join("task");
        std::fs::create_dir_all(&empty_task).expect("create empty task dir");
        assert_eq!(enumerate_task_tids_in(&root, 5000), vec![5000]);

        // Numeric TIDs are returned sorted; non-numeric and zero entries are ignored.
        let task_dir = root.join("1234").join("task");
        for name in ["1234", "1240", "1236", "0", "not-a-tid"] {
            std::fs::create_dir_all(task_dir.join(name)).expect("create tid entry");
        }
        assert_eq!(enumerate_task_tids_in(&root, 1234), vec![1234, 1236, 1240]);

        #[cfg(target_os = "linux")]
        {
            let self_pid = std::process::id();
            let live_tids = enumerate_task_tids(self_pid);
            assert!(
                live_tids.contains(&self_pid),
                "live /proc/{self_pid}/task should include main thread TID"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cached_drm_sysfs_discovers_once_and_reads_cached_paths() {
        let uniq = format!(
            "peerparty-sysfs-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let root = std::env::temp_dir().join(uniq);
        let dev = root.join("card0").join("device");
        let hwmon = dev.join("hwmon").join("hwmon0");
        std::fs::create_dir_all(&hwmon).expect("create fake sysfs tree");
        // Connector entry should be skipped during card discovery.
        std::fs::create_dir_all(root.join("card0-DP-1")).expect("create connector dir");

        let mib = 1024u64 * 1024;
        std::fs::write(dev.join("mem_info_vram_used"), (2048 * mib).to_string()).unwrap();
        std::fs::write(dev.join("mem_info_vram_total"), (8192 * mib).to_string()).unwrap();
        std::fs::write(dev.join("gpu_busy_percent"), "42\n").unwrap();
        std::fs::write(dev.join("product_name"), "Mock Radeon RX\n").unwrap();
        std::fs::write(hwmon.join("temp1_input"), "63500\n").unwrap();
        std::fs::write(hwmon.join("power1_average"), "14500000\n").unwrap();

        let cached = discover_drm_sysfs_in(&root).expect("discover card0");
        assert_eq!(cached.gpu_name.as_deref(), Some("Mock Radeon RX"));
        assert!(cached.gpu_busy.is_some());
        assert!(cached.temp_input.is_some());
        assert!(cached.power_input.is_some());

        let (s1, stale1) = read_cached_drm_sysfs(&cached);
        assert!(!stale1);
        assert_eq!(s1.gpu_name, "Mock Radeon RX");
        assert_eq!(s1.vram_used_mib, 2048);
        assert_eq!(s1.vram_budget_mib, 8192);
        assert_eq!(s1.gpu_pct, Some(42.0));
        assert_eq!(s1.gpu_temp_c, Some(63.5));
        assert_eq!(s1.gpu_power_w, Some(14.5));

        // Subsequent reads pick up updated values directly via cached paths.
        std::fs::write(dev.join("gpu_busy_percent"), "77\n").unwrap();
        std::fs::write(hwmon.join("temp1_input"), "71000\n").unwrap();
        let (s2, stale2) = read_cached_drm_sysfs(&cached);
        assert!(!stale2);
        assert_eq!(s2.gpu_pct, Some(77.0));
        assert_eq!(s2.gpu_temp_c, Some(71.0));

        // Renumbering hwmon0 -> hwmon1 flags the cache stale so re-discovery picks up hwmon1.
        std::fs::remove_dir_all(&hwmon).unwrap();
        let hwmon1 = dev.join("hwmon").join("hwmon1");
        std::fs::create_dir_all(&hwmon1).unwrap();
        std::fs::write(hwmon1.join("temp1_input"), "68000\n").unwrap();
        std::fs::write(hwmon1.join("power1_average"), "18000000\n").unwrap();
        let (_, stale3) = read_cached_drm_sysfs(&cached);
        assert!(stale3, "vanished hwmon path must mark cache stale");
        let rediscovered = discover_drm_sysfs_in(&root).expect("rediscover card0");
        let (s4, stale4) = read_cached_drm_sysfs(&rediscovered);
        assert!(!stale4);
        assert_eq!(s4.gpu_temp_c, Some(68.0));
        assert_eq!(s4.gpu_power_w, Some(18.0));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn collect_nvml_process_vram_retries_on_insufficient_size() {
        let mut calls = 0usize;
        let map = collect_nvml_process_vram(|count, ptr| {
            calls += 1;
            if calls == 1 {
                assert_eq!(*count, 64);
                *count = 80;
                return NVML_ERROR_INSUFFICIENT_SIZE;
            }
            assert!(*count >= 80);
            unsafe {
                let slice = std::slice::from_raw_parts_mut(ptr, 80);
                for (i, slot) in slice.iter_mut().enumerate() {
                    slot.pid = (i as u32) + 1;
                    slot.used_gpu_memory = ((i as u64) + 1) * 1024;
                }
                // Sentinel entries must be ignored.
                slice[0].pid = 0;
                slice[1].used_gpu_memory = u64::MAX;
            }
            *count = 80;
            0
        });
        assert_eq!(calls, 2);
        assert_eq!(map.len(), 78);
        assert!(!map.contains_key(&0));
        assert!(!map.contains_key(&2));
        assert_eq!(map.get(&3), Some(&3072));
        assert_eq!(map.get(&80), Some(&(80 * 1024)));
    }

    #[cfg(unix)]
    #[test]
    fn format_proton_cpu_topology_formats_expected_syntax() {
        assert_eq!(format_proton_cpu_topology(&[]), None);
        assert_eq!(format_proton_cpu_topology(&[0]), Some("1:0".into()));
        assert_eq!(
            format_proton_cpu_topology(&[0, 1, 4, 5]),
            Some("4:0,1,4,5".into())
        );
    }
}
