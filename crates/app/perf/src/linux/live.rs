//! Live Linux `/proc`, DRM `fdinfo`, CPU affinity, and thread priority controls.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;
use std::time::Instant;

use super::nvml::NvmlHandle;
use super::{
    CachedDrmSysfs, discover_drm_sysfs_in, enumerate_task_tids_in, parse_cpu_list,
    parse_drm_fdinfo, parse_proc_meminfo, parse_proc_stat_pgid_and_ticks, parse_proc_stat_system,
    parse_proc_status_rss_mib, partition_physical_cores, read_cached_drm_sysfs,
    smooth_linux_gpu_pct,
};
use crate::GpuSystemSample;

fn read_file_into(path: &str, buf: &mut String) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    buf.clear();
    f.read_to_string(buf).is_ok()
}

pub fn query_system_cpu_ticks() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    parse_proc_stat_system(&text)
}

pub fn query_system_ram_mib() -> (u32, u32) {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    parse_proc_meminfo(&text)
}

/// Collects all Linux PIDs belonging to each tracked process group (`launch_pid`), plus
/// their aggregated `(cpu_100ns, ram_mib, threads)`.
pub fn query_process_groups(launch_pids: &[u32]) -> HashMap<u32, (u64, u32, u32, Vec<u32>)> {
    let targets: HashSet<u32> = launch_pids.iter().copied().filter(|&p| p != 0).collect();
    let mut out: HashMap<u32, (u64, u32, u32, Vec<u32>)> = HashMap::new();
    if targets.is_empty() {
        return out;
    }
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    let mut path_buf = String::with_capacity(48);
    path_buf.push_str("/proc/");
    let base_len = path_buf.len();
    let mut text_buf = String::with_capacity(2048);
    for entry in rd.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        path_buf.truncate(base_len);
        let _ = write!(path_buf, "{pid}/stat");
        if !read_file_into(&path_buf, &mut text_buf) {
            continue;
        }
        let Some((pgid, ticks)) = parse_proc_stat_pgid_and_ticks(&text_buf) else {
            continue;
        };
        let owner = if targets.contains(&pid) {
            pid
        } else if targets.contains(&pgid) {
            pgid
        } else {
            continue;
        };
        path_buf.truncate(base_len);
        let _ = write!(path_buf, "{pid}/status");
        let (ram, threads) = if read_file_into(&path_buf, &mut text_buf) {
            parse_proc_status_rss_mib(&text_buf)
        } else {
            (0, 0)
        };
        let e = out.entry(owner).or_insert((0, 0, 0, Vec::new()));
        // 100 Hz USER_HZ -> 100 ns units (10 ms = 100_000 * 100ns).
        e.0 = e.0.saturating_add(ticks.saturating_mul(100_000));
        e.1 = e.1.saturating_add(ram);
        e.2 = e.2.saturating_add(threads);
        e.3.push(pid);
    }
    out
}

const DRM_SYSFS_REPROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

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

impl PlatformGpuSampler {
    pub fn sample_groups(
        &mut self,
        groups: &HashMap<u32, (u64, u32, u32, Vec<u32>)>,
        now: Instant,
        mode: crate::SampleMode,
    ) -> GpuSystemSample {
        self.proc_gpu_pct.clear();
        self.proc_vram_mib.clear();
        if mode == crate::SampleMode::Full {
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
        let fd_sum = if mode == crate::SampleMode::Full {
            let mut sum_group_gpu = 0.0f32;
            let mut any_group_gpu = false;
            let nvml_procs = self.nvml.as_ref().map(|n| {
                let targets: Vec<u32> = groups
                    .values()
                    .flat_map(|(_, _, _, member_pids)| member_pids.iter().copied())
                    .filter(|&p| p != 0)
                    .collect();
                n.query_process_vram(&targets)
            });

            for (&launch_pid, (_, _, _, member_pids)) in groups {
                let (fd_vram, fd_engine_ns) = query_group_drm_fdinfo(member_pids);
                let mut vram_mib = if fd_vram >= 1024 * 1024 {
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

fn query_group_drm_fdinfo(pids: &[u32]) -> (u64, u64) {
    let mut seen_clients: HashSet<u64> = HashSet::new();
    let mut total_vram = 0u64;
    let mut total_engine_ns = 0u64;
    let mut fd_path = String::with_capacity(64);
    let mut fdinfo_path = String::with_capacity(64);
    let mut text_buf = String::with_capacity(1024);
    for &pid in pids {
        fd_path.clear();
        let _ = write!(fd_path, "/proc/{pid}/fd/");
        let fd_base_len = fd_path.len();
        let Ok(rd) = std::fs::read_dir(&fd_path) else {
            continue;
        };
        fdinfo_path.clear();
        let _ = write!(fdinfo_path, "/proc/{pid}/fdinfo/");
        let fdinfo_base_len = fdinfo_path.len();
        for entry in rd.flatten() {
            let fname = entry.file_name();
            let Some(fd_name) = fname.to_str() else {
                continue;
            };
            // Only DRM render/card nodes emit `drm-*` fdinfo; filtering via symlink target
            // skips hundreds of pipes, sockets, DLLs, and eventfds per Wine/Proton process.
            fd_path.truncate(fd_base_len);
            fd_path.push_str(fd_name);
            let Ok(target) = std::fs::read_link(&fd_path) else {
                continue;
            };
            if !target.to_str().is_some_and(|s| s.starts_with("/dev/dri/")) {
                continue;
            }
            fdinfo_path.truncate(fdinfo_base_len);
            fdinfo_path.push_str(fd_name);
            if !read_file_into(&fdinfo_path, &mut text_buf) {
                continue;
            }
            let Some(info) = parse_drm_fdinfo(&text_buf) else {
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

fn read_linux_physical_core_groups(total_cpus: usize) -> &'static [Vec<usize>] {
    static CORE_GROUPS: std::sync::OnceLock<Vec<Vec<usize>>> = std::sync::OnceLock::new();
    CORE_GROUPS.get_or_init(|| {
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
    })
}

fn cpu_set_from_list(cpus: &[usize]) -> libc::cpu_set_t {
    // SAFETY: `libc::cpu_set_t` is a plain C bitset struct for which all-zero is valid.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: `set` is a valid, exclusively borrowed `libc::cpu_set_t`.
    unsafe { libc::CPU_ZERO(&mut set) };
    for &cpu in cpus {
        if cpu < libc::CPU_SETSIZE as usize {
            // SAFETY: `cpu` is bounds-checked against `CPU_SETSIZE` and `set` is valid.
            unsafe { libc::CPU_SET(cpu, &mut set) };
        }
    }
    set
}

/// Computes the topology-aware physical-core CPU partition for copy `slot` of `count`.
/// Returns `(assigned_cpus, physical_core_count)` when partitioning applies (`total_cpus >= 4`).
pub fn slot_cpu_partition(slot: usize, count: usize) -> Option<(Vec<usize>, usize)> {
    let total_cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
    if total_cpus < 4 || count < 2 || slot >= count {
        return None;
    }
    let groups = read_linux_physical_core_groups(total_cpus);
    let partitions = partition_physical_cores(groups, count);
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
pub fn format_proton_cpu_topology(cpus: &[usize]) -> Option<String> {
    use std::fmt::Write as _;

    if cpus.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(cpus.len().saturating_mul(4).saturating_add(8));
    let _ = write!(out, "{}:", cpus.len());
    for (i, cpu) in cpus.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{cpu}");
    }
    Some(out)
}

/// Applies topology-aware physical-core CPU affinity to `pid` for copy `slot` of `count`
/// at launch time. Returns `(assigned_cpus, physical_core_count)` when applied.
pub fn apply_cpu_affinity_pid(pid: u32, slot: usize, count: usize) -> Option<(Vec<usize>, usize)> {
    let (cpus, phys_cores) = slot_cpu_partition(slot, count)?;
    let set = cpu_set_from_list(&cpus);
    // SAFETY: `set` is an initialized `cpu_set_t` and its exact byte size is passed to libc.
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

/// Enumerates all numeric Linux thread IDs (TIDs) under `/proc/<pid>/task`,
/// falling back to `[pid]` if unreadable.
pub(super) fn enumerate_task_tids(pid: u32) -> Vec<u32> {
    enumerate_task_tids_in(Path::new("/proc"), pid)
}

/// Applies or resets topology-aware Linux `sched_setaffinity` live across every thread
/// (`/proc/<pid>/task`) in each copy's process group.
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
        Some(partition_physical_cores(phys_groups, count))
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
                // SAFETY: `set` is an initialized `cpu_set_t` and its exact byte size is passed to libc.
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
                // SAFETY: `setpriority` takes plain integer arguments with no pointer aliasing.
                let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, prio) };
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
