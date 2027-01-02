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

mod dxgi;
mod gpu;
#[cfg(test)]
mod tests;
mod tuning;

pub use gpu::PlatformGpuSampler;
pub use tuning::{
    apply_cpu_balance_live, apply_priority_boost_live, disable_background_throttling,
};

use std::collections::HashMap;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, GetSystemTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use peerparty_gfx::gpu::system_proc_pub;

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

pub fn query_process_cpu_ram(pid: u32) -> (Option<u64>, u32) {
    // SAFETY: `OpenProcess` takes plain integer flags and returns NULL on failure.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return (None, 0);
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
        Some(k.saturating_add(u))
    } else {
        None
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
    static GET_MEM: OnceLock<Option<GetMem>> = OnceLock::new();
    let mut ram_mib = 0u32;
    if let Some(f) = *GET_MEM.get_or_init(|| {
        system_proc_pub("kernel32.dll", c"K32GetProcessMemoryInfo").map(|p| {
            // SAFETY: `K32GetProcessMemoryInfo` in kernel32.dll matches the `GetMem` ABI.
            unsafe { std::mem::transmute::<_, GetMem>(p) }
        })
    }) {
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
    (cpu, ram_mib)
}

pub fn query_thread_counts(pids: &[u32]) -> HashMap<u32, u32> {
    let mut map = HashMap::new();
    if pids.is_empty() {
        return map;
    }
    let target_count = pids
        .iter()
        .enumerate()
        .filter(|&(i, &p)| p != 0 && !pids.get(..i).is_some_and(|prev| prev.contains(&p)))
        .count();
    if target_count == 0 {
        return map;
    }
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
            if pe.th32ProcessID != 0 && pids.contains(&pe.th32ProcessID) {
                map.insert(pe.th32ProcessID, pe.cntThreads);
                if map.len() >= target_count {
                    break;
                }
            }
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
