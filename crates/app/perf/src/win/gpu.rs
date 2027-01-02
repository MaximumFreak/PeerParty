//! WDDM `D3DKMTQueryStatistics` system and per-process GPU telemetry sampler.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};

use super::dxgi::{query_dxgi_vram_fallback, query_primary_adapter_desc};
use crate::GpuSystemSample;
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
        let bytes = self
            .result
            .get(off..off + 4)
            .and_then(|s| s.try_into().ok())
            .unwrap_or([0; 4]);
        u32::from_le_bytes(bytes)
    }

    fn u64_at(&self, off: usize) -> u64 {
        let bytes = self
            .result
            .get(off..off + 8)
            .and_then(|s| s.try_into().ok())
            .unwrap_or([0; 8]);
        u64::from_le_bytes(bytes)
    }

    fn i64_at(&self, off: usize) -> i64 {
        let bytes = self
            .result
            .get(off..off + 8)
            .and_then(|s| s.try_into().ok())
            .unwrap_or([0; 8]);
        i64::from_le_bytes(bytes)
    }
}

type D3dkmtQueryStatsFn = unsafe extern "system" fn(*mut D3dkmtQueryStatistics) -> i32;

/// Cached WDDM adapter metadata + delta state for ~2 Hz System & Per-Process GPU telemetry.
pub struct PlatformGpuSampler {
    initialized: bool,
    query_fn: Option<D3dkmtQueryStatsFn>,
    luid: (u32, i32),
    gpu_name: String,
    dedicated_vram_mib: u32,
    node_count: u32,
    dedicated_segments: Vec<u32>,
    last_at: Option<Instant>,
    prev_sys_nodes: [u64; MAX_TRACKED_NODES as usize],
    prev_proc_nodes: HashMap<u32, (Instant, [u64; MAX_TRACKED_NODES as usize])>,
    /// Cached per-PID GPU % and dedicated VRAM (MiB) from the most recent sample.
    proc_gpu_pct: HashMap<u32, f32>,
    proc_vram_mib: HashMap<u32, u32>,
    /// Cached `PROCESS_QUERY_INFORMATION` handles keyed by PID (stored as `usize` to keep `Send`).
    proc_handles: HashMap<u32, usize>,
    /// PIDs for which we already logged a per-process D3DKMT query error (avoid spamming logs).
    logged_proc_err: HashSet<u32>,
}

impl Default for PlatformGpuSampler {
    fn default() -> Self {
        Self {
            initialized: false,
            query_fn: None,
            luid: (0, 0),
            gpu_name: String::new(),
            dedicated_vram_mib: 0,
            node_count: 0,
            dedicated_segments: Vec::new(),
            last_at: None,
            prev_sys_nodes: [0u64; MAX_TRACKED_NODES as usize],
            prev_proc_nodes: HashMap::new(),
            proc_gpu_pct: HashMap::new(),
            proc_vram_mib: HashMap::new(),
            proc_handles: HashMap::new(),
            logged_proc_err: HashSet::new(),
        }
    }
}

impl Drop for PlatformGpuSampler {
    fn drop(&mut self) {
        for (_, raw) in self.proc_handles.drain() {
            // SAFETY: every cached entry is a live owned handle returned by `OpenProcess`.
            unsafe { CloseHandle(raw as HANDLE) };
        }
    }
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
        self.proc_handles.retain(|pid, raw| {
            if pids.contains(pid) {
                true
            } else {
                // SAFETY: `raw` is a live owned handle returned by `OpenProcess`.
                unsafe { CloseHandle(*raw as HANDLE) };
                false
            }
        });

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
        let n_nodes = (self.node_count as usize).min(MAX_TRACKED_NODES as usize);
        if n_nodes > 0 {
            let mut cur_nodes = [0u64; MAX_TRACKED_NODES as usize];
            if let Some(cur_slice) = cur_nodes.get_mut(..n_nodes) {
                let mut nq =
                    D3dkmtQueryStatistics::new(QS_NODE, self.luid, std::ptr::null_mut(), 0);
                for (node, slot) in cur_slice.iter_mut().enumerate() {
                    nq.query_id = node as u32;
                    // SAFETY: `nq` is a valid initialized `D3dkmtQueryStatistics` struct.
                    let st = unsafe { query(&mut nq) };
                    if st >= 0 {
                        *slot = nq.i64_at(0).max(0) as u64;
                    }
                }
                if let Some(prev_at) = self.last_at
                    && let Some(prev_slice) = self.prev_sys_nodes.get(..n_nodes)
                {
                    let dt_100ns = now.saturating_duration_since(prev_at).as_nanos() as f64 / 100.0;
                    if dt_100ns >= 500_000.0 {
                        let mut max_pct = 0.0f64;
                        for (cur, prev) in cur_slice.iter().zip(prev_slice.iter()) {
                            let d = cur.saturating_sub(*prev) as f64;
                            let pct = (d / dt_100ns) * 100.0;
                            if pct > max_pct {
                                max_pct = pct;
                            }
                        }
                        out.gpu_pct = Some((max_pct as f32).clamp(0.0, 100.0));
                    }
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
            let h = if let Some(&raw) = self.proc_handles.get(&pid) {
                raw as HANDLE
            } else {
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
                self.proc_handles.insert(pid, h as usize);
                h
            };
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
                let mut psq = D3dkmtQueryStatistics::new(QS_PROCESS_SEGMENT, self.luid, h, 0);
                for &seg in &self.dedicated_segments {
                    psq.query_id = seg;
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
            let mut any_node_ok = false;
            if n_nodes > 0 {
                let mut p_nodes = [0u64; MAX_TRACKED_NODES as usize];
                let mut first_node_err = 0i32;
                if let Some(p_slice) = p_nodes.get_mut(..n_nodes) {
                    let mut pnq = D3dkmtQueryStatistics::new(QS_PROCESS_NODE, self.luid, h, 0);
                    for (node, slot) in p_slice.iter_mut().enumerate() {
                        pnq.query_id = node as u32;
                        // SAFETY: `pnq` is valid and `h` is a live process handle.
                        let st = unsafe { query(&mut pnq) };
                        if st >= 0 {
                            any_node_ok = true;
                            *slot = pnq.i64_at(0).max(0) as u64;
                        } else if first_node_err == 0 {
                            first_node_err = st;
                        }
                    }
                    if any_node_ok
                        && let Some((prev_at, prev_nodes)) = self.prev_proc_nodes.get(&pid)
                        && let Some(prev_slice) = prev_nodes.get(..n_nodes)
                    {
                        let dt_100ns =
                            now.saturating_duration_since(*prev_at).as_nanos() as f64 / 100.0;
                        if dt_100ns >= 500_000.0 {
                            let mut max_pct = 0.0f64;
                            for (cur, prev) in p_slice.iter().zip(prev_slice.iter()) {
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
                }
                if any_node_ok {
                    self.prev_proc_nodes.insert(pid, (now, p_nodes));
                } else if self.logged_proc_err.insert(pid) {
                    peerparty_rt::logging::shell_note(&format!(
                        "perf: D3DKMTQueryStatistics per-process query failed for pid {pid} (seg_group={:#010x}, node={:#010x})",
                        sg_st as u32, first_node_err as u32
                    ));
                }
            }
            if !vram_ok
                && !any_node_ok
                && let Some(raw) = self.proc_handles.remove(&pid)
            {
                // SAFETY: `raw` is a live owned handle removed from `self.proc_handles`.
                unsafe { CloseHandle(raw as HANDLE) };
            }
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
