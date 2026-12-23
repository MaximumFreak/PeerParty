//! Windows native zero-DLL performance telemetry & live process controls.
//!
//! All Win32/WDDM/DXGI calls load strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`):
//! - System CPU % via `GetSystemTimes`
//! - System RAM via `GlobalMemoryStatusEx`
//! - Per-process CPU, RAM, and thread counts via `GetProcessTimes` / `K32GetProcessMemoryInfo` / Toolhelp
//! - System GPU %, Per-process GPU %, System VRAM, Per-process VRAM, GPU Name, and GPU Temp
//!   via WDDM `gdi32!D3DKMTQueryStatistics` + `dxgi!CreateDXGIFactory1` (exact Task Manager API,
//!   zero hooks, zero GPU stalls, works across D3D9/11/12/Vulkan/OpenGL)
//! - Live CPU core balancing (`SetProcessDefaultCpuSets`) and priority / EcoQoS boost
//!   (`SetPriorityClass` + `SetProcessInformation(ProcessPowerThrottling)`).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, GetProcessTimes, GetSystemTimes, NORMAL_PRIORITY_CLASS,
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_SET_LIMITED_INFORMATION, SetPriorityClass,
};

use super::GpuSystemSample;
use peerparty_gfx::gpu::system_proc_pub;

// --- D3DKMTQueryStatistics ABI (Windows SDK d3dkmthk.h, x64) --------------------------

const QS_ADAPTER: u32 = 0;
const QS_SEGMENT: u32 = 3;
const QS_PROCESS_SEGMENT: u32 = 4;
const QS_NODE: u32 = 5;
const QS_PROCESS_NODE: u32 = 6;
const QS_PROCESS_SEGMENT_GROUP: u32 = 9;
const QS_PHYSICAL_ADAPTER: u32 = 10;

const SEGMENT_GROUP_LOCAL: u32 = 0;
const MAX_TRACKED_NODES: u32 = 64;
const MAX_TRACKED_SEGMENTS: u32 = 64;

#[repr(C, align(8))]
struct D3dkmtQueryStatistics {
    ty: u32,
    luid_low: u32,
    luid_high: i32,
    _pad0: u32,
    h_process: u64,
    result: [u8; 0x308],
    query_id: u32,
    _pad1: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<D3dkmtQueryStatistics>() == 0x328);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::offset_of!(D3dkmtQueryStatistics, h_process) == 0x10);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::offset_of!(D3dkmtQueryStatistics, result) == 0x18);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::offset_of!(D3dkmtQueryStatistics, query_id) == 0x320);

impl D3dkmtQueryStatistics {
    fn new(ty: u32, luid: (u32, i32), h_process: HANDLE, query_id: u32) -> Self {
        Self {
            ty,
            luid_low: luid.0,
            luid_high: luid.1,
            _pad0: 0,
            h_process: h_process as usize as u64,
            result: [0u8; 0x308],
            query_id,
            _pad1: 0,
        }
    }

    fn u32_at(&self, off: usize) -> u32 {
        u32::from_le_bytes(std::array::from_fn(|i| self.result[off + i]))
    }

    fn u64_at(&self, off: usize) -> u64 {
        u64::from_le_bytes(std::array::from_fn(|i| self.result[off + i]))
    }

    fn i64_at(&self, off: usize) -> i64 {
        i64::from_le_bytes(std::array::from_fn(|i| self.result[off + i]))
    }
}

type D3dkmtQueryStatsFn = unsafe extern "system" fn(*mut D3dkmtQueryStatistics) -> i32;

/// Cached WDDM adapter metadata + delta state for ~2 Hz System & Per-Process GPU telemetry.
#[derive(Default)]
pub struct PlatformGpuSampler {
    initialized: bool,
    query_fn: Option<D3dkmtQueryStatsFn>,
    luid: (u32, i32),
    gpu_name: String,
    dedicated_vram_mib: u32,
    node_count: u32,
    dedicated_segments: Vec<u32>,
    last_at: Option<Instant>,
    prev_sys_nodes: Vec<u64>,
    prev_proc_nodes: HashMap<u32, (Instant, Vec<u64>)>,
    /// Cached per-PID GPU % and dedicated VRAM (MiB) from the most recent sample.
    proc_gpu_pct: HashMap<u32, f32>,
    proc_vram_mib: HashMap<u32, u32>,
    /// PIDs for which we already logged a per-process D3DKMT query error (avoid spamming logs).
    logged_proc_err: HashSet<u32>,
}

impl PlatformGpuSampler {
    fn ensure_init(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        let Some((luid, name, dedicated_mib)) = query_primary_adapter_desc() else {
            peerparty_rt::logging::shell_note(
                "perf: DXGI adapter discovery returned no hardware GPU; GPU telemetry unavailable",
            );
            return;
        };
        self.luid = luid;
        self.gpu_name = name;
        self.dedicated_vram_mib = dedicated_mib;
        #[cfg(target_pointer_width = "64")]
        if let Some(p) = system_proc_pub("gdi32.dll", c"D3DKMTQueryStatistics") {
            // SAFETY: `D3DKMTQueryStatistics` in gdi32.dll matches `D3dkmtQueryStatsFn` on x64.
            let f: D3dkmtQueryStatsFn = unsafe { std::mem::transmute(p) };
            let mut qs = D3dkmtQueryStatistics::new(QS_ADAPTER, luid, std::ptr::null_mut(), 0);
            // SAFETY: `qs` is a valid, 8-byte-aligned `D3dkmtQueryStatistics` struct.
            let st = unsafe { f(&mut qs) };
            if st >= 0 {
                let nb_segments = qs.u32_at(0).min(MAX_TRACKED_SEGMENTS);
                let node_count = qs.u32_at(4).min(MAX_TRACKED_NODES);
                let mut dedicated_segments = Vec::new();
                for seg in 0..nb_segments {
                    let mut sq =
                        D3dkmtQueryStatistics::new(QS_SEGMENT, luid, std::ptr::null_mut(), seg);
                    // SAFETY: `sq` is a valid initialized `D3dkmtQueryStatistics` struct.
                    let seg_st = unsafe { f(&mut sq) };
                    if seg_st >= 0 {
                        // `Aperture` is at offset 0x28: 0 = dedicated local VRAM, non-zero = shared aperture.
                        let aperture = sq.u32_at(0x28);
                        if aperture == 0 {
                            dedicated_segments.push(seg);
                        }
                    }
                }
                peerparty_rt::logging::shell_note(&format!(
                    "perf: WDDM GPU telemetry ready (adapter=\"{}\", vram={} MiB, luid=({:#x},{:#x}), nodes={}, dedicated_segs={})",
                    self.gpu_name,
                    self.dedicated_vram_mib,
                    luid.0,
                    luid.1,
                    node_count,
                    dedicated_segments.len()
                ));
                self.query_fn = Some(f);
                self.node_count = node_count;
                self.dedicated_segments = dedicated_segments;
            } else {
                peerparty_rt::logging::shell_note(&format!(
                    "perf: D3DKMTQueryStatistics(QS_ADAPTER) failed with NTSTATUS={:#010x} for \"{}\" luid=({:#x},{:#x})",
                    st as u32, self.gpu_name, luid.0, luid.1
                ));
            }
        }
    }

    /// Samples system-wide GPU utilization, VRAM, temperature, and per-PID GPU % + VRAM
    /// for all active `pids` in one batched 2 Hz pass.
    pub fn sample(&mut self, pids: &[u32], now: Instant) -> GpuSystemSample {
        self.ensure_init();
        self.proc_gpu_pct.clear();
        self.proc_vram_mib.clear();
        self.prev_proc_nodes.retain(|pid, _| pids.contains(pid));
        self.logged_proc_err.retain(|pid| pids.contains(pid));

        let mut out = GpuSystemSample {
            gpu_name: self.gpu_name.clone(),
            gpu_pct: None,
            gpu_temp_c: None,
            gpu_power_w: None,
            vram_used_mib: 0,
            vram_budget_mib: self.dedicated_vram_mib,
        };

        let Some(query) = self.query_fn else {
            let (used, budget) = query_dxgi_vram_fallback(self.luid);
            out.vram_used_mib = used;
            if budget > 0 {
                out.vram_budget_mib = budget;
            }
            return out;
        };

        // 1. System-wide dedicated VRAM across all processes.
        let mut sys_vram_used = 0u64;
        let mut sys_vram_limit = 0u64;
        for &seg in &self.dedicated_segments {
            let mut sq =
                D3dkmtQueryStatistics::new(QS_SEGMENT, self.luid, std::ptr::null_mut(), seg);
            // SAFETY: `sq` is a valid initialized `D3dkmtQueryStatistics` struct.
            let st = unsafe { query(&mut sq) };
            if st >= 0 {
                let commit_limit = sq.u64_at(0x00);
                let bytes_committed = sq.u64_at(0x08);
                let bytes_resident = sq.u64_at(0x10);
                sys_vram_limit = sys_vram_limit.saturating_add(commit_limit);
                // Prefer committed bytes (matches Task Manager "Dedicated GPU memory"), falling back to resident.
                sys_vram_used = sys_vram_used.saturating_add(bytes_committed.max(bytes_resident));
            }
        }
        if sys_vram_limit > 0 {
            out.vram_used_mib = (sys_vram_used / (1024 * 1024)) as u32;
            let limit_mib = (sys_vram_limit / (1024 * 1024)) as u32;
            out.vram_budget_mib = if self.dedicated_vram_mib > 0 {
                self.dedicated_vram_mib
            } else {
                limit_mib
            };
        } else {
            let (used, budget) = query_dxgi_vram_fallback(self.luid);
            out.vram_used_mib = used;
            if budget > 0 {
                out.vram_budget_mib = budget;
            }
        }

        // 2. System-wide GPU % (max engine node utilization across all nodes, Task Manager formula).
        let n_nodes = self.node_count as usize;
        if n_nodes > 0 {
            let mut cur_nodes = vec![0u64; n_nodes];
            for (node, slot) in cur_nodes.iter_mut().enumerate() {
                let mut nq = D3dkmtQueryStatistics::new(
                    QS_NODE,
                    self.luid,
                    std::ptr::null_mut(),
                    node as u32,
                );
                // SAFETY: `nq` is a valid initialized `D3dkmtQueryStatistics` struct.
                let st = unsafe { query(&mut nq) };
                if st >= 0 {
                    *slot = nq.i64_at(0).max(0) as u64;
                }
            }
            if let Some(prev_at) = self.last_at
                && self.prev_sys_nodes.len() == n_nodes
            {
                let dt_100ns = now.saturating_duration_since(prev_at).as_nanos() as f64 / 100.0;
                if dt_100ns >= 500_000.0 {
                    let mut max_pct = 0.0f64;
                    for (cur, prev) in cur_nodes.iter().zip(self.prev_sys_nodes.iter()) {
                        let d = cur.saturating_sub(*prev) as f64;
                        let pct = (d / dt_100ns) * 100.0;
                        if pct > max_pct {
                            max_pct = pct;
                        }
                    }
                    out.gpu_pct = Some((max_pct as f32).clamp(0.0, 100.0));
                }
            }
            self.prev_sys_nodes = cur_nodes;
        }
        self.last_at = Some(now);

        // 3. GPU Temperature (deci-Celsius) via WDDM 2.4+ PHYSICAL_ADAPTER query.
        let mut pq =
            D3dkmtQueryStatistics::new(QS_PHYSICAL_ADAPTER, self.luid, std::ptr::null_mut(), 0);
        // SAFETY: `pq` is a valid initialized `D3dkmtQueryStatistics` struct.
        let pq_st = unsafe { query(&mut pq) };
        if pq_st >= 0 {
            // `D3DKMT_ADAPTER_PERFDATA::Temperature` sits at offset 0x38 (deci-Celsius, 1 = 0.1°C).
            let raw_temp = pq.u32_at(0x38);
            if (100..=1300).contains(&raw_temp) {
                out.gpu_temp_c = Some(raw_temp as f32 * 0.1);
            }
        }

        // 4. Per-process GPU % & Dedicated VRAM (MiB) for each running game copy.
        for &pid in pids {
            if pid == 0 {
                continue;
            }
            // `dxgkrnl!DxgkQueryStatistics` requires `PROCESS_QUERY_INFORMATION` (0x0400);
            // passing `PROCESS_QUERY_LIMITED_INFORMATION` (0x1000) returns `STATUS_INVALID_PARAMETER` (0xC000000D).
            // SAFETY: `OpenProcess` takes plain integer flags and returns NULL on failure.
            let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
            if h.is_null() {
                if self.logged_proc_err.insert(pid) {
                    peerparty_rt::logging::shell_note(&format!(
                        "perf: OpenProcess(PROCESS_QUERY_INFORMATION) failed for pid {pid} (err={})",
                        std::io::Error::last_os_error()
                    ));
                }
                continue;
            }
            // 4a. Per-process dedicated local VRAM via WDDM 2.1 PROCESS_SEGMENT_GROUP (fallback: PROCESS_SEGMENT sum).
            let mut sgq = D3dkmtQueryStatistics::new(
                QS_PROCESS_SEGMENT_GROUP,
                self.luid,
                h,
                SEGMENT_GROUP_LOCAL,
            );
            // SAFETY: `sgq` is valid and `h` is a live process handle from `OpenProcess`.
            let sg_st = unsafe { query(&mut sgq) };
            let mut vram_ok = sg_st >= 0;
            let mut vram_bytes = if vram_ok { sgq.u64_at(0x10) } else { 0 };
            if (!vram_ok || vram_bytes == 0) && !self.dedicated_segments.is_empty() {
                let mut seg_sum = 0u64;
                let mut any_seg_ok = false;
                for &seg in &self.dedicated_segments {
                    let mut psq = D3dkmtQueryStatistics::new(QS_PROCESS_SEGMENT, self.luid, h, seg);
                    // SAFETY: `psq` is valid and `h` is a live process handle.
                    let ps_st = unsafe { query(&mut psq) };
                    if ps_st >= 0 {
                        any_seg_ok = true;
                        seg_sum = seg_sum.saturating_add(psq.u64_at(0x00));
                    }
                }
                if any_seg_ok {
                    vram_ok = true;
                    vram_bytes = vram_bytes.max(seg_sum);
                }
            }
            if vram_ok {
                self.proc_vram_mib
                    .insert(pid, (vram_bytes / (1024 * 1024)) as u32);
            }

            // 4b. Per-process GPU % across engine nodes.
            if n_nodes > 0 {
                let mut p_nodes = vec![0u64; n_nodes];
                let mut any_node_ok = false;
                let mut first_node_err = 0i32;
                for (node, slot) in p_nodes.iter_mut().enumerate() {
                    let mut pnq =
                        D3dkmtQueryStatistics::new(QS_PROCESS_NODE, self.luid, h, node as u32);
                    // SAFETY: `pnq` is valid and `h` is a live process handle.
                    let st = unsafe { query(&mut pnq) };
                    if st >= 0 {
                        any_node_ok = true;
                        *slot = pnq.i64_at(0).max(0) as u64;
                    } else if first_node_err == 0 {
                        first_node_err = st;
                    }
                }
                if any_node_ok {
                    if let Some((prev_at, prev_nodes)) = self.prev_proc_nodes.get(&pid)
                        && prev_nodes.len() == n_nodes
                    {
                        let dt_100ns =
                            now.saturating_duration_since(*prev_at).as_nanos() as f64 / 100.0;
                        if dt_100ns >= 500_000.0 {
                            let mut max_pct = 0.0f64;
                            for (cur, prev) in p_nodes.iter().zip(prev_nodes.iter()) {
                                let d = cur.saturating_sub(*prev) as f64;
                                let pct = (d / dt_100ns) * 100.0;
                                if pct > max_pct {
                                    max_pct = pct;
                                }
                            }
                            self.proc_gpu_pct
                                .insert(pid, (max_pct as f32).clamp(0.0, 100.0));
                        }
                    }
                    self.prev_proc_nodes.insert(pid, (now, p_nodes));
                } else if self.logged_proc_err.insert(pid) {
                    peerparty_rt::logging::shell_note(&format!(
                        "perf: D3DKMTQueryStatistics per-process query failed for pid {pid} (seg_group={:#010x}, node={:#010x})",
                        sg_st as u32, first_node_err as u32
                    ));
                }
            }
            // SAFETY: `h` is a valid owned handle returned by `OpenProcess` above.
            unsafe { CloseHandle(h) };
        }

        out
    }

    pub fn process_gpu_pct(&self, pid: u32) -> Option<f32> {
        self.proc_gpu_pct.get(&pid).copied()
    }

    pub fn process_vram_mib(&self, pid: u32) -> Option<u32> {
        self.proc_vram_mib.get(&pid).copied()
    }
}

/// Queries `(idle_100ns, total_100ns)` system CPU ticks via `GetSystemTimes`.
pub fn query_system_cpu_ticks() -> Option<(u64, u64)> {
    // SAFETY: `FILETIME` is a plain pair of `u32` integers for which zero is valid.
    let mut idle: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: `FILETIME` is a plain pair of `u32` integers for which zero is valid.
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: `FILETIME` is a plain pair of `u32` integers for which zero is valid.
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: All three `FILETIME` out-pointers are valid writable stack locals.
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    let ft = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    let i = ft(idle);
    let k = ft(kernel);
    let u = ft(user);
    // Win32 `kernel` includes `idle` time, so total = kernel + user.
    Some((i, k.saturating_add(u)))
}

pub fn query_system_ram_mib() -> (u32, u32) {
    // SAFETY: `MEMORYSTATUSEX` is a plain C struct for which zero-initialization is valid.
    let mut st: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    st.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `st` is valid with `dwLength` initialized to its exact byte size.
    let ok = unsafe { GlobalMemoryStatusEx(&mut st) };
    if ok == 0 {
        return (0, 0);
    }
    let total = (st.ullTotalPhys / (1024 * 1024)) as u32;
    let avail = (st.ullAvailPhys / (1024 * 1024)) as u32;
    (total.saturating_sub(avail), total)
}

pub fn query_process_cpu_ram_threads(pid: u32) -> (u64, u32, u32) {
    // SAFETY: `OpenProcess` takes plain integer flags and returns NULL on failure.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return (0, 0, 0);
    }
    // SAFETY: `FILETIME` is a plain pair of `u32` integers for which zero is valid.
    let mut create: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: `FILETIME` is a plain pair of `u32` integers for which zero is valid.
    let mut exit: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: `FILETIME` is a plain pair of `u32` integers for which zero is valid.
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: `FILETIME` is a plain pair of `u32` integers for which zero is valid.
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: `h` is a live process handle and all four `FILETIME` pointers are valid.
    let times_ok = unsafe { GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user) };
    let cpu = if times_ok != 0 {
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
    type GetMem = unsafe extern "system" fn(HANDLE, *mut ProcessMemoryCounters, u32) -> i32;
    let mut ram_mib = 0u32;
    if let Some(p) = system_proc_pub("kernel32.dll", c"K32GetProcessMemoryInfo") {
        // SAFETY: `K32GetProcessMemoryInfo` in kernel32.dll matches the `GetMem` ABI.
        let f: GetMem = unsafe { std::mem::transmute(p) };
        // SAFETY: `ProcessMemoryCounters` is a plain C struct for which zero is valid.
        let mut mc: ProcessMemoryCounters = unsafe { std::mem::zeroed() };
        mc.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        // SAFETY: `h` is live and `mc` has `cb` set to its exact byte size.
        let mem_ok = unsafe { f(h, &mut mc, mc.cb) };
        if mem_ok != 0 {
            ram_mib = (mc.working_set_size / (1024 * 1024)) as u32;
        }
    }
    // SAFETY: `h` is a valid owned handle returned by `OpenProcess` above.
    unsafe { CloseHandle(h) };
    (cpu, ram_mib, 0)
}

pub fn query_thread_counts() -> HashMap<u32, u32> {
    let mut map = HashMap::new();
    // SAFETY: `CreateToolhelp32Snapshot` takes plain flags and returns INVALID_HANDLE_VALUE/NULL on error.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return map;
    }
    // SAFETY: `PROCESSENTRY32W` is a plain C struct for which zero-initialization is valid.
    let mut pe: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: `snap` is a valid snapshot handle and `pe.dwSize` is initialized.
    let first_ok = unsafe { Process32FirstW(snap, &mut pe) };
    if first_ok != 0 {
        loop {
            map.insert(pe.th32ProcessID, pe.cntThreads);
            // SAFETY: `snap` is a valid snapshot handle and `pe.dwSize` is initialized.
            let next_ok = unsafe { Process32NextW(snap, &mut pe) };
            if next_ok == 0 {
                break;
            }
        }
    }
    // SAFETY: `snap` is a valid owned handle returned by `CreateToolhelp32Snapshot`.
    unsafe { CloseHandle(snap) };
    map
}

/// Applies or clears topology-aware preferred CPU Sets LIVE across running game copies.
pub fn apply_cpu_balance_live(pids: &[u32], enable: bool) -> usize {
    use peerparty_sys::win_cpu as cpu;
    let active: Vec<u32> = pids.iter().copied().filter(|&p| p != 0).collect();
    if active.is_empty() {
        return 0;
    }
    let parts = if enable && active.len() >= 2 {
        let sets = cpu::query_cpu_sets();
        cpu::partition_cpu_sets(&sets, active.len())
    } else {
        Vec::new()
    };
    let mut applied = 0usize;
    for (idx, pid) in active.into_iter().enumerate() {
        // SAFETY: `OpenProcess` takes plain integer flags and returns NULL on failure.
        let h = unsafe { OpenProcess(PROCESS_SET_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            continue;
        }
        let ok = if enable {
            parts
                .get(idx)
                .is_some_and(|ids| cpu::apply_cpu_sets(h, ids))
        } else {
            cpu::clear_cpu_sets(h)
        };
        if ok {
            applied += 1;
        }
        // SAFETY: `h` is a valid owned handle returned by `OpenProcess` above.
        unsafe { CloseHandle(h) };
    }
    applied
}

const PROCESS_POWER_THROTTLING_INFO_CLASS: u32 = 4;
const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 0x4;
const BACKGROUND_THROTTLING_OPT_OUT_MASK: u32 =
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PowerThrottlingState {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

const fn power_throttling_opt_out_state() -> PowerThrottlingState {
    PowerThrottlingState {
        version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: BACKGROUND_THROTTLING_OPT_OUT_MASK,
        state_mask: 0,
    }
}

const fn power_throttling_exec_speed_opt_out_state() -> PowerThrottlingState {
    PowerThrottlingState {
        version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        state_mask: 0,
    }
}

const fn priority_boost_throttling_state(boost: bool) -> Option<PowerThrottlingState> {
    if boost {
        Some(power_throttling_opt_out_state())
    } else {
        None
    }
}

/// Opts a process handle out of Windows 11 EcoQoS execution-speed (`0x1`) and
/// timer-resolution (`0x4`) background throttling via
/// `SetProcessInformation(ProcessPowerThrottling)` with `ControlMask = 0x1 | 0x4`,
/// `StateMask = 0`. Falls back to `ControlMask = 0x1` on older Windows builds that
/// do not recognize `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION`.
pub fn disable_background_throttling(handle: HANDLE) -> bool {
    if handle.is_null() {
        return false;
    }
    type SetProcInfoFn =
        unsafe extern "system" fn(HANDLE, u32, *const PowerThrottlingState, u32) -> i32;
    let Some(f) = system_proc_pub("kernel32.dll", c"SetProcessInformation") else {
        return false;
    };
    // SAFETY: `SetProcessInformation` in kernel32.dll matches the `SetProcInfoFn` ABI.
    let set_info: SetProcInfoFn = unsafe { std::mem::transmute(f) };
    let size = std::mem::size_of::<PowerThrottlingState>() as u32;
    let full = power_throttling_opt_out_state();
    // SAFETY: `handle` is non-null and `full` is a valid `PowerThrottlingState` of size `size`.
    let ok = unsafe { set_info(handle, PROCESS_POWER_THROTTLING_INFO_CLASS, &full, size) };
    if ok != 0 {
        return true;
    }
    let fallback = power_throttling_exec_speed_opt_out_state();
    // SAFETY: `handle` is non-null and `fallback` is a valid `PowerThrottlingState` of size `size`.
    let fb_ok = unsafe { set_info(handle, PROCESS_POWER_THROTTLING_INFO_CLASS, &fallback, size) };
    fb_ok != 0
}

/// Raises or restores process priority (`ABOVE_NORMAL_PRIORITY_CLASS` vs `NORMAL_PRIORITY_CLASS`)
/// on all running split-screen copies. When enabling boost, also opts out of Windows 11 EcoQoS
/// execution-speed and timer-resolution throttling; when disabling boost, leaves the background
/// throttling opt-out intact so occluded split-screen windows are never re-throttled.
pub fn apply_priority_boost_live(pids: &[u32], boost: bool) -> usize {
    let mut applied = 0usize;
    let class = if boost {
        ABOVE_NORMAL_PRIORITY_CLASS
    } else {
        NORMAL_PRIORITY_CLASS
    };
    for &pid in pids {
        if pid == 0 {
            continue;
        }
        // SAFETY: `OpenProcess` takes plain integer flags and returns NULL on failure.
        let h = unsafe {
            OpenProcess(
                PROCESS_SET_INFORMATION | PROCESS_SET_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if h.is_null() {
            continue;
        }
        // SAFETY: `h` is a valid process handle opened with `PROCESS_SET_INFORMATION`.
        let prio_ok = unsafe { SetPriorityClass(h, class) };
        if prio_ok != 0 {
            applied += 1;
        }
        if priority_boost_throttling_state(boost).is_some() {
            let _ = disable_background_throttling(h);
        }
        // SAFETY: `h` is a valid owned handle returned by `OpenProcess` above.
        unsafe { CloseHandle(h) };
    }
    applied
}

#[repr(C)]
struct DxgiAdapterDesc1 {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    sub_sys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid_low: u32,
    luid_high: i32,
    flags: u32,
}

const IID_IDXGIFACTORY1: peerparty_rt::os::windows::Guid = peerparty_rt::os::windows::Guid(
    0x770aae78,
    0xf26f,
    0x4dba,
    [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
);

/// Returns `true` when candidate `(cand_is_sw, cand_vram_mib)` should replace `best`.
/// Always prefers a hardware adapter over a software adapter (even a 0-MiB iGPU over WARP),
/// and breaks ties within the same class by highest dedicated VRAM.
fn should_replace_adapter(best: Option<(bool, u32)>, cand_is_sw: bool, cand_vram_mib: u32) -> bool {
    match best {
        None => true,
        Some((best_is_sw, best_vram_mib)) => match (best_is_sw, cand_is_sw) {
            (true, false) => true,
            (false, true) => false,
            _ => cand_vram_mib > best_vram_mib,
        },
    }
}

fn query_primary_adapter_desc() -> Option<((u32, i32), String, u32)> {
    use peerparty_rt::os::windows::{Guid, com_release as release};
    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;

    type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let p = system_proc_pub("dxgi.dll", c"CreateDXGIFactory1")?;
    // SAFETY: `CreateDXGIFactory1` in dxgi.dll matches `CreateFactory1`.
    let create: CreateFactory1 = unsafe { std::mem::transmute(p) };
    let mut factory = 0usize;
    // SAFETY: `IID_IDXGIFACTORY1` is a valid static GUID and `factory` is a writable out-pointer.
    let hr = unsafe { create(&IID_IDXGIFACTORY1, &mut factory) };
    if hr < 0 || factory == 0 {
        return None;
    }
    // SAFETY: `factory` is a live `IDXGIFactory1` COM object whose first field is its vtable pointer.
    let vt_f = unsafe { *(factory as *const *const usize) };
    // SAFETY: `IDXGIFactory1::EnumAdapters1` is vtable slot 12.
    let enum_adapters1: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt_f.add(12)) };
    let mut best: Option<(((u32, i32), String, u32), bool)> = None;
    for idx in 0..8u32 {
        let mut adapter = 0usize;
        // SAFETY: `factory` is live and `adapter` is a writable out-pointer.
        let enum_hr = unsafe { enum_adapters1(factory, idx, &mut adapter) };
        if enum_hr < 0 || adapter == 0 {
            break;
        }
        // SAFETY: `adapter` is a live `IDXGIAdapter1` COM object with a valid vtable pointer.
        let vt_a = unsafe { *(adapter as *const *const usize) };
        // SAFETY: `IDXGIAdapter1::GetDesc1` is vtable slot 10.
        let get_desc1: unsafe extern "system" fn(usize, *mut DxgiAdapterDesc1) -> i32 =
            unsafe { std::mem::transmute(*vt_a.add(10)) };
        // SAFETY: `DxgiAdapterDesc1` is a plain C struct for which zero-initialization is valid.
        let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
        // SAFETY: `adapter` is live and `desc` is a valid writable `DxgiAdapterDesc1`.
        let desc_hr = unsafe { get_desc1(adapter, &mut desc) };
        if desc_hr >= 0 {
            let is_sw = desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE != 0;
            let end = desc
                .description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.description.len());
            let name = String::from_utf16_lossy(&desc.description[..end])
                .trim()
                .to_string();
            let vram_mib = (desc.dedicated_video_memory / (1024 * 1024)) as u32;
            let cand = ((desc.luid_low, desc.luid_high), name, vram_mib);
            if should_replace_adapter(best.as_ref().map(|(b, sw)| (*sw, b.2)), is_sw, vram_mib) {
                best = Some((cand, is_sw));
            }
        }
        // SAFETY: `adapter` is a non-null owned `IDXGIAdapter1` returned by `EnumAdapters1` above.
        unsafe { release(adapter) };
    }
    // SAFETY: `factory` is a non-null owned `IDXGIFactory1` returned by `CreateDXGIFactory1` above.
    unsafe { release(factory) };
    best.map(|(b, _)| b)
}

fn query_adapter_vram(adapter: usize) -> (u32, u32) {
    use peerparty_rt::os::windows::{Guid, com_release as release};
    #[repr(C)]
    struct VideoMemoryInfo {
        budget: u64,
        current_usage: u64,
        available_for_reservation: u64,
        current_reservation: u64,
    }
    const IID_IDXGIADAPTER3: Guid = Guid(
        0x645967a4,
        0x1392,
        0x4310,
        [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
    );
    let mut out = (0u32, 0u32);
    let mut a3 = 0usize;
    // SAFETY: `adapter` is a live COM object pointer passed by the caller.
    let vt_a = unsafe { *(adapter as *const *const usize) };
    // SAFETY: `IUnknown::QueryInterface` is vtable slot 0.
    let qi: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt_a) };
    // SAFETY: `adapter` is live, `IID_IDXGIADAPTER3` is valid, and `a3` is writable.
    let qi_hr = unsafe { qi(adapter, &IID_IDXGIADAPTER3, &mut a3) };
    if qi_hr >= 0 && a3 != 0 {
        // SAFETY: `VideoMemoryInfo` is a plain C struct of `u64` fields for which zero is valid.
        let mut info: VideoMemoryInfo = unsafe { std::mem::zeroed() };
        // SAFETY: `a3` is a live `IDXGIAdapter3` COM object with a valid vtable pointer.
        let vt_a3 = unsafe { *(a3 as *const *const usize) };
        // SAFETY: `IDXGIAdapter3::QueryVideoMemoryInfo` is vtable slot 14.
        let qvmi: unsafe extern "system" fn(usize, u32, u32, *mut VideoMemoryInfo) -> i32 =
            unsafe { std::mem::transmute(*vt_a3.add(14)) };
        // SAFETY: `a3` is live and `info` is a valid writable `VideoMemoryInfo`.
        let q_hr = unsafe { qvmi(a3, 0, 0, &mut info) };
        if q_hr >= 0 {
            out = (
                (info.current_usage / (1024 * 1024)) as u32,
                (info.budget / (1024 * 1024)) as u32,
            );
        }
        // SAFETY: `a3` is a non-null owned `IDXGIAdapter3` returned by `QueryInterface` above.
        unsafe { release(a3) };
    }
    out
}

fn query_dxgi_vram_fallback(target_luid: (u32, i32)) -> (u32, u32) {
    use peerparty_rt::os::windows::{Guid, com_release as release};

    type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let Some(p) = system_proc_pub("dxgi.dll", c"CreateDXGIFactory1") else {
        return (0, 0);
    };
    // SAFETY: `CreateDXGIFactory1` in dxgi.dll matches `CreateFactory1`.
    let create: CreateFactory1 = unsafe { std::mem::transmute(p) };
    let mut factory = 0usize;
    // SAFETY: `IID_IDXGIFACTORY1` is a valid static GUID and `factory` is a writable out-pointer.
    let hr = unsafe { create(&IID_IDXGIFACTORY1, &mut factory) };
    if hr < 0 || factory == 0 {
        return (0, 0);
    }
    // SAFETY: `factory` is a live `IDXGIFactory1` COM object with a valid vtable pointer.
    let vt_f = unsafe { *(factory as *const *const usize) };
    // SAFETY: `IDXGIFactory1::EnumAdapters1` is vtable slot 12.
    let enum_adapters1: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt_f.add(12)) };
    let mut fallback = None;
    let mut out = (0u32, 0u32);
    for idx in 0..8u32 {
        let mut adapter = 0usize;
        // SAFETY: `factory` is live and `adapter` is a writable out-pointer.
        let enum_hr = unsafe { enum_adapters1(factory, idx, &mut adapter) };
        if enum_hr < 0 || adapter == 0 {
            break;
        }
        if target_luid == (0, 0) {
            out = query_adapter_vram(adapter);
            // SAFETY: `adapter` is a non-null owned `IDXGIAdapter1` returned by `EnumAdapters1` above.
            unsafe { release(adapter) };
            break;
        }
        // SAFETY: `adapter` is a live `IDXGIAdapter1` COM object with a valid vtable pointer.
        let vt_a = unsafe { *(adapter as *const *const usize) };
        // SAFETY: `IDXGIAdapter1::GetDesc1` is vtable slot 10.
        let get_desc1: unsafe extern "system" fn(usize, *mut DxgiAdapterDesc1) -> i32 =
            unsafe { std::mem::transmute(*vt_a.add(10)) };
        // SAFETY: `DxgiAdapterDesc1` is a plain C struct for which zero-initialization is valid.
        let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
        // SAFETY: `adapter` is live and `desc` is a valid writable `DxgiAdapterDesc1`.
        let desc_hr = unsafe { get_desc1(adapter, &mut desc) };
        if desc_hr >= 0 && (desc.luid_low, desc.luid_high) == target_luid {
            out = query_adapter_vram(adapter);
            // SAFETY: `adapter` is a non-null owned `IDXGIAdapter1` returned by `EnumAdapters1` above.
            unsafe { release(adapter) };
            fallback = None;
            break;
        }
        if idx == 0 {
            fallback = Some(query_adapter_vram(adapter));
        }
        // SAFETY: `adapter` is a non-null owned `IDXGIAdapter1` returned by `EnumAdapters1` above.
        unsafe { release(adapter) };
    }
    // SAFETY: `factory` is a non-null owned `IDXGIFactory1` returned by `CreateDXGIFactory1` above.
    unsafe { release(factory) };
    fallback.unwrap_or(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_throttling_masks_opt_out_of_ecoqos_and_timer_resolution() {
        let full = power_throttling_opt_out_state();
        assert_eq!(std::mem::size_of::<PowerThrottlingState>(), 12);
        assert_eq!(full.version, 1);
        assert_eq!(full.control_mask, 0x1 | 0x4);
        assert_eq!(full.state_mask, 0);

        let fallback = power_throttling_exec_speed_opt_out_state();
        assert_eq!(fallback.version, 1);
        assert_eq!(fallback.control_mask, 0x1);
        assert_eq!(fallback.state_mask, 0);

        // Enabling priority boost applies the full opt-out mask; disabling priority boost
        // must return None so occluded split-screen panes are never re-throttled.
        assert_eq!(priority_boost_throttling_state(true), Some(full));
        assert_eq!(priority_boost_throttling_state(false), None);

        // Null handle is safely rejected without calling Win32.
        assert!(!disable_background_throttling(std::ptr::null_mut()));

        // Calling on the current process handle succeeds on Windows 10/11.
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle that requires no closing.
        let cur = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
        assert!(disable_background_throttling(cur));
    }

    #[test]
    fn adapter_selection_prefers_hardware_over_software_even_at_zero_vram() {
        assert!(should_replace_adapter(None, true, 0));
        // Hardware iGPU reporting 0 MiB dedicated VRAM must replace a software adapter.
        assert!(should_replace_adapter(Some((true, 0)), false, 0));
        // Software adapter must never replace a hardware adapter.
        assert!(!should_replace_adapter(Some((false, 0)), true, 4096));
        // Among hardware adapters, highest dedicated VRAM wins.
        assert!(should_replace_adapter(Some((false, 512)), false, 8192));
        assert!(!should_replace_adapter(Some((false, 8192)), false, 512));
    }

    #[test]
    fn windows_system_cpu_and_d3dkmt_gpu_queries_succeed() {
        let c1 = query_system_cpu_ticks();
        assert!(c1.is_some(), "GetSystemTimes succeeded");
        let (ram_used, ram_total) = query_system_ram_mib();
        assert!(ram_total > 0 && ram_used <= ram_total);

        let mut sampler = PlatformGpuSampler::default();
        let pid = std::process::id();
        let t0 = Instant::now();
        let s1 = sampler.sample(&[pid], t0);
        std::thread::sleep(std::time::Duration::from_millis(80));
        let s2 = sampler.sample(&[pid], Instant::now());
        // On any Windows desktop/runner with a GPU adapter (even WARP/basic), sampling never panics.
        if !s1.gpu_name.is_empty() {
            assert_eq!(s1.gpu_name, s2.gpu_name);
        }
        if let Some(pct) = s2.gpu_pct {
            assert!((0.0..=100.0).contains(&pct), "gpu_pct out of range: {pct}");
        }
        // A nonexistent PID must never emit a deceptive fake 0% GPU or 0 MiB VRAM reading.
        assert_eq!(sampler.process_gpu_pct(u32::MAX), None);
        assert_eq!(sampler.process_vram_mib(u32::MAX), None);
        // Opening our own process with PROCESS_QUERY_INFORMATION must succeed (required by D3DKMT).
        // SAFETY: `OpenProcess` takes plain integer flags and returns NULL on failure.
        let self_h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
        assert!(
            !self_h.is_null(),
            "OpenProcess(PROCESS_QUERY_INFORMATION) succeeded for current process"
        );
        // SAFETY: `self_h` is a valid owned handle returned by `OpenProcess` above.
        unsafe { CloseHandle(self_h) };
    }
}
