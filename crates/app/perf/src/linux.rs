//! Linux / SteamOS native zero-overhead performance telemetry & live process controls.
//!
//! Uses only `/proc`, `/sys/class/drm`, `hwmon`, and (when present on NVIDIA Linux systems)
//! in-process `libnvidia-ml.so.1` via `dlopen` — never spawns subprocesses like `nvidia-smi`.
//!
//! Process-group aware: under Proton/Wine, `InstanceConn::launch_pid` is the Linux process
//! group leader (`cmd.process_group(0)`), so summing processes whose `pid == pgid` or
//! `pgid == launch_pid` captures the real game `.exe` CPU %, RAM, threads, and DRM `fdinfo`
//! VRAM + GPU engine % accurately on Steam Deck and desktop Linux.

use std::path::{Path, PathBuf};

use super::GpuSystemSample;

#[cfg(unix)]
mod live;
#[cfg(unix)]
mod nvml;
#[cfg(test)]
mod tests;

#[cfg(unix)]
pub use live::{
    PlatformGpuSampler, apply_cpu_affinity_pid, apply_cpu_balance_live, apply_priority_boost_live,
    format_proton_cpu_topology, query_process_groups, query_system_cpu_ticks, query_system_ram_mib,
    slot_cpu_partition,
};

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
    let total = u32::try_from(total_kb / 1024).unwrap_or(u32::MAX);
    let avail = u32::try_from(avail_kb / 1024).unwrap_or(u32::MAX);
    (total.saturating_sub(avail), total)
}

/// Parses aggregate system CPU line (`cpu  user nice system idle iowait irq softirq steal`)
/// from `/proc/stat`, returning `(idle_all, total)` ticks.
pub fn parse_proc_stat_system(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let mut idle_base = None;
    let mut iowait = 0u64;
    let mut total = 0u64;
    for (idx, v) in line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .enumerate()
    {
        if idx == 3 {
            idle_base = Some(v);
        } else if idx == 4 {
            iowait = v;
        }
        total = total.saturating_add(v);
    }
    let idle = idle_base?.saturating_add(iowait);
    Some((idle, total))
}

/// Parses `/proc/<pid>/stat`, returning `(pgid, utime + stime)` ticks.
pub fn parse_proc_stat_pgid_and_ticks(stat: &str) -> Option<(u32, u64)> {
    let after_comm = stat.rsplit_once(')')?.1;
    let mut fields = after_comm.split_whitespace();
    // After `(comm)`: 0=state, 1=ppid, 2=pgrp (5th field), ..., 11=utime (14th), 12=stime (15th).
    let pgid: u32 = fields.nth(2)?.parse().ok()?;
    let utime: u64 = fields.nth(8)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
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
pub(super) struct CachedDrmSysfs {
    pub(super) vram_used: Option<PathBuf>,
    pub(super) vram_total: Option<PathBuf>,
    pub(super) gtt_used: Option<PathBuf>,
    pub(super) gtt_total: Option<PathBuf>,
    pub(super) gpu_busy: Option<PathBuf>,
    pub(super) temp_input: Option<PathBuf>,
    pub(super) power_input: Option<PathBuf>,
    pub(super) gpu_name: Option<String>,
}

pub(super) fn discover_drm_sysfs_in(drm_root: &Path) -> Option<CachedDrmSysfs> {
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

pub(super) fn read_cached_drm_sysfs(paths: &CachedDrmSysfs) -> (GpuSystemSample, bool) {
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
            peerparty_rt::logging::shell_note(&format!(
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
    let v = vendor.trim();
    let label = if v.eq_ignore_ascii_case("0x1002") {
        "AMD GPU"
    } else if v.eq_ignore_ascii_case("0x10de") {
        "NVIDIA GPU"
    } else if v.eq_ignore_ascii_case("0x8086") {
        "Intel GPU"
    } else {
        return None;
    };
    Some(label.to_string())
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
            let mut cpus: Vec<usize> = groups
                .get(cursor..cursor + take)
                .unwrap_or_default()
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
            out.push(all.get(start..end).unwrap_or_default().to_vec());
        }
        return out;
    }
    vec![all; count]
}

/// Enumerates all numeric Linux thread IDs (TIDs) under `<proc_root>/<pid>/task`,
/// falling back to `[pid]` when the task directory is unreadable or empty.
pub(super) fn enumerate_task_tids_in(proc_root: &Path, pid: u32) -> Vec<u32> {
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
