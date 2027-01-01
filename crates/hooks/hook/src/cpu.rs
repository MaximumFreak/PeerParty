//! Logical processor count scaling for split-screen copies (`PEERPARTY_CPU_CORES`).
//!
//! When N copies of a modern engine run on one PC, each queries the logical CPU count and
//! spawns a full worker-thread pool, causing N×cores busy-spinning threads to thrash L3
//! caches and spinlocks. Reporting a fair share (`max(cores / N, 4)`) from `GetSystemInfo`,
//! `GetNativeSystemInfo`, `GetActiveProcessorCount`, `GetLogicalProcessorInformation`, and
//! `GetLogicalProcessorInformationEx` keeps thread pools right-sized while Windows CPU Sets
//! (set by the launcher) still allow spillover onto idle cores.
//!
//! Opt-in: stays completely uninstalled unless `PEERPARTY_CPU_CORES` asks for a cap lower
//! than the machine's logical processor count.

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::log;
use crate::sys::detour::{Armed, DetourSlot};
use crate::sys::win::{LastErrorGuard, proc_addr, wide};

/// Win32 `SYSTEM_INFO` (exact ABI layout on both x86 and x64).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SystemInfo {
    pub arch: u16,
    pub reserved: u16,
    pub page_size: u32,
    pub min_app_addr: *mut c_void,
    pub max_app_addr: *mut c_void,
    pub active_processor_mask: usize,
    pub number_of_processors: u32,
    pub processor_type: u32,
    pub allocation_granularity: u32,
    pub processor_level: u16,
    pub processor_revision: u16,
}

type GetSystemInfoFn = unsafe extern "system" fn(*mut SystemInfo);
type GetActiveProcessorCountFn = unsafe extern "system" fn(u16) -> u32;
type GetLogicalProcessorInformationFn =
    unsafe extern "system" fn(*mut SystemLogicalProcessorInformation, *mut u32) -> i32;
type GetLogicalProcessorInformationExFn = unsafe extern "system" fn(u32, *mut u8, *mut u32) -> i32;

const ALL_PROCESSOR_GROUPS: u16 = 0xFFFF;

pub const RELATION_PROCESSOR_CORE: u32 = 0;
pub const RELATION_NUMA_NODE: u32 = 1;
pub const RELATION_CACHE: u32 = 2;
pub const RELATION_PROCESSOR_PACKAGE: u32 = 3;
pub const RELATION_GROUP: u32 = 4;
pub const RELATION_PROCESSOR_DIE: u32 = 5;
pub const RELATION_NUMA_NODE_EX: u32 = 6;
pub const RELATION_PROCESSOR_MODULE: u32 = 7;

/// Win32 `SYSTEM_LOGICAL_PROCESSOR_INFORMATION` (24 bytes on x86, 32 bytes on x64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemLogicalProcessorInformation {
    pub processor_mask: usize,
    pub relationship: u32,
    pub reserved: [u64; 2],
}

/// Win32 `GROUP_AFFINITY` (12 bytes on x86, 16 bytes on x64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GroupAffinity {
    pub mask: usize,
    pub group: u16,
    pub reserved: [u16; 3],
}

/// Win32 `PROCESSOR_GROUP_INFO` (44 bytes on x86, 48 bytes on x64).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessorGroupInfo {
    pub maximum_processor_count: u8,
    pub active_processor_count: u8,
    pub reserved: [u8; 38],
    pub active_processor_mask: usize,
}

impl Default for ProcessorGroupInfo {
    fn default() -> Self {
        Self {
            maximum_processor_count: 0,
            active_processor_count: 0,
            reserved: [0; 38],
            active_processor_mask: 0,
        }
    }
}

const USIZE_SIZE: usize = std::mem::size_of::<usize>();
const GROUP_AFFINITY_SIZE: usize = std::mem::size_of::<GroupAffinity>();
const PROCESSOR_GROUP_INFO_SIZE: usize = std::mem::size_of::<ProcessorGroupInfo>();
const EX_HEADER_SIZE: usize = 8;

/// Consolidated runtime state for logical CPU count clamping hooks.
///
/// Lock discipline: completely lock-free (`Atomic*` + `DetourSlot` detours) so kernel
/// info queries never block or re-enter a mutex.
struct CpuState {
    cap: AtomicU32,
    logged: AtomicBool,
    get_system_info: DetourSlot<GetSystemInfoFn>,
    get_native_system_info: DetourSlot<GetSystemInfoFn>,
    get_active_processor_count: DetourSlot<GetActiveProcessorCountFn>,
    get_logical_processor_information: DetourSlot<GetLogicalProcessorInformationFn>,
    get_logical_processor_information_ex: DetourSlot<GetLogicalProcessorInformationExFn>,
}

impl CpuState {
    const fn new() -> Self {
        Self {
            cap: AtomicU32::new(0),
            logged: AtomicBool::new(false),
            get_system_info: DetourSlot::new(),
            get_native_system_info: DetourSlot::new(),
            get_active_processor_count: DetourSlot::new(),
            get_logical_processor_information: DetourSlot::new(),
            get_logical_processor_information_ex: DetourSlot::new(),
        }
    }
}

static STATE: CpuState = CpuState::new();

/// Arms CPU core-count hooks if `PEERPARTY_CPU_CORES` requests a cap smaller than the
/// machine's logical processor count.
pub fn init_from_env() {
    let Some(cap) = crate::config::HookConfig::global()
        .split
        .cpu_cores
        .filter(|&c| c >= 1)
    else {
        return;
    };
    let mut real_info = SystemInfo::default();
    let get_sys_info = resolve_kernel(c"GetSystemInfo");
    if let Some(addr) = get_sys_info {
        // SAFETY: `addr` was resolved from `GetSystemInfo` in kernelbase/kernel32,
        // which matches `GetSystemInfoFn`'s ABI signature.
        let f: GetSystemInfoFn = unsafe { std::mem::transmute(addr) };
        // SAFETY: `real_info` is a valid, aligned stack `SystemInfo` out-pointer.
        unsafe { f(&mut real_info) };
    }
    if real_info.number_of_processors <= cap {
        return;
    }
    STATE.cap.store(cap, Ordering::Release);
    let mut hooked = 0usize;
    if let Some(addr) = get_sys_info
        // SAFETY: `addr` is the resolved `GetSystemInfo` export matching `GetSystemInfoFn`.
        && unsafe {
            STATE.get_system_info.try_arm_at(
                addr,
                get_system_info_hook as GetSystemInfoFn,
                "cpu",
                "GetSystemInfo",
                true,
            )
        } == Armed::Hooked
    {
        hooked += 1;
    }
    if let Some(addr) = resolve_kernel(c"GetNativeSystemInfo")
        // SAFETY: `addr` is the resolved `GetNativeSystemInfo` export matching `GetSystemInfoFn`.
        && unsafe {
            STATE.get_native_system_info.try_arm_at(
                addr,
                get_native_system_info_hook as GetSystemInfoFn,
                "cpu",
                "GetNativeSystemInfo",
                true,
            )
        } == Armed::Hooked
    {
        hooked += 1;
    }
    if let Some(addr) = resolve_kernel(c"GetActiveProcessorCount")
        // SAFETY: `addr` is the resolved `GetActiveProcessorCount` export matching `GetActiveProcessorCountFn`.
        && unsafe {
            STATE.get_active_processor_count.try_arm_at(
                addr,
                get_active_processor_count_hook as GetActiveProcessorCountFn,
                "cpu",
                "GetActiveProcessorCount",
                true,
            )
        } == Armed::Hooked
    {
        hooked += 1;
    }
    if let Some(addr) = resolve_kernel(c"GetLogicalProcessorInformation")
        // SAFETY: `addr` is the resolved `GetLogicalProcessorInformation` export matching `GetLogicalProcessorInformationFn`.
        && unsafe {
            STATE.get_logical_processor_information.try_arm_at(
                addr,
                get_logical_processor_information_hook as GetLogicalProcessorInformationFn,
                "cpu",
                "GetLogicalProcessorInformation",
                true,
            )
        } == Armed::Hooked
    {
        hooked += 1;
    }
    if let Some(addr) = resolve_kernel(c"GetLogicalProcessorInformationEx")
        // SAFETY: `addr` is the resolved `GetLogicalProcessorInformationEx` export matching `GetLogicalProcessorInformationExFn`.
        && unsafe {
            STATE.get_logical_processor_information_ex.try_arm_at(
                addr,
                get_logical_processor_information_ex_hook as GetLogicalProcessorInformationExFn,
                "cpu",
                "GetLogicalProcessorInformationEx",
                true,
            )
        } == Armed::Hooked
    {
        hooked += 1;
    }
    if hooked > 0 {
        log!(
            "cpu: reporting {cap} of {} logical cores to this split-screen copy ({hooked} hooks)",
            real_info.number_of_processors
        );
    }
}

fn resolve_kernel(name: &CStr) -> Option<usize> {
    for dll in ["kernelbase.dll", "kernel32.dll"] {
        // SAFETY: `wide(dll)` is NUL-terminated UTF-16 living for the duration of the call.
        let m = unsafe { GetModuleHandleW(wide(dll).as_ptr()) };
        if !m.is_null()
            && let Some(addr) = proc_addr(m, name)
        {
            return Some(addr);
        }
    }
    None
}

/// Keeps at most `cap` set bits of `mask` (lowest set bits first).
pub fn clamp_mask(mask: usize, cap: u32) -> usize {
    if cap == 0 || mask.count_ones() <= cap {
        return mask;
    }
    let mut out = 0usize;
    let mut rem = mask;
    let mut kept = 0u32;
    while rem != 0 && kept < cap {
        let lsb = rem.isolate_lowest_one();
        out |= lsb;
        rem ^= lsb;
        kept += 1;
    }
    out
}

/// Clamps `info.number_of_processors` and `info.active_processor_mask` to `cap`.
pub fn clamp_system_info(info: &mut SystemInfo, cap: u32) {
    if cap == 0 || info.number_of_processors <= cap {
        return;
    }
    info.number_of_processors = cap;
    info.active_processor_mask = clamp_mask(info.active_processor_mask, cap);
}

/// Clamps `GetActiveProcessorCount` for group 0 or `ALL_PROCESSOR_GROUPS`.
pub fn clamp_processor_count(group: u16, count: u32, cap: u32) -> u32 {
    if cap == 0 || count == 0 || (group != 0 && group != ALL_PROCESSOR_GROUPS) {
        return count;
    }
    count.min(cap)
}

fn read_u16(buf: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_ne_bytes(bytes))
}

fn write_u16(buf: &mut [u8], off: usize, val: u16) {
    if let Some(dst) = buf.get_mut(off..off + 2) {
        dst.copy_from_slice(&val.to_ne_bytes());
    }
}

fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_ne_bytes(bytes))
}

fn read_usize(buf: &[u8], off: usize) -> Option<usize> {
    let bytes: [u8; USIZE_SIZE] = buf.get(off..off + USIZE_SIZE)?.try_into().ok()?;
    Some(usize::from_ne_bytes(bytes))
}

fn write_usize(buf: &mut [u8], off: usize, val: usize) {
    if let Some(dst) = buf.get_mut(off..off + USIZE_SIZE) {
        dst.copy_from_slice(&val.to_ne_bytes());
    }
}

/// Filters and clamps `GetLogicalProcessorInformation` entries in-place to at most `cap`
/// logical processors (preferring whole physical cores / SMT sibling pairs first).
/// Returns the number of retained entries.
pub fn clamp_logical_processor_info(
    entries: &mut [SystemLogicalProcessorInformation],
    cap: u32,
) -> usize {
    if cap == 0 || entries.is_empty() {
        return entries.len();
    }
    let mut core_union = 0usize;
    let mut has_core_entries = false;
    for entry in entries.iter() {
        if entry.relationship == RELATION_PROCESSOR_CORE {
            has_core_entries = true;
            core_union |= entry.processor_mask;
        }
    }
    let allowed_mask = if has_core_entries {
        if core_union.count_ones() <= cap {
            return entries.len();
        }
        let mut allowed = 0usize;
        let mut remaining = cap;
        for entry in entries.iter() {
            if entry.relationship != RELATION_PROCESSOR_CORE || remaining == 0 {
                continue;
            }
            let fresh = entry.processor_mask & !allowed;
            if fresh == 0 {
                continue;
            }
            let bits = fresh.count_ones();
            if bits <= remaining {
                allowed |= fresh;
                remaining -= bits;
            } else {
                allowed |= clamp_mask(fresh, remaining);
                remaining = 0;
            }
        }
        allowed
    } else {
        let mut all_mask = 0usize;
        for entry in entries.iter() {
            if matches!(
                entry.relationship,
                RELATION_NUMA_NODE | RELATION_CACHE | RELATION_PROCESSOR_PACKAGE
            ) {
                all_mask |= entry.processor_mask;
            }
        }
        if all_mask.count_ones() <= cap {
            return entries.len();
        }
        clamp_mask(all_mask, cap)
    };

    let mut write_idx = 0usize;
    for read_idx in 0..entries.len() {
        let Some(mut entry) = entries.get(read_idx).copied() else {
            continue;
        };
        let keep = match entry.relationship {
            RELATION_PROCESSOR_CORE
            | RELATION_NUMA_NODE
            | RELATION_CACHE
            | RELATION_PROCESSOR_PACKAGE => {
                entry.processor_mask &= allowed_mask;
                entry.processor_mask != 0
            }
            _ => true,
        };
        if keep && let Some(slot) = entries.get_mut(write_idx) {
            *slot = entry;
            write_idx += 1;
        }
    }
    write_idx
}

/// Returns `(group_count_offset, array_offset, group_count, has_explicit_count)` for an
/// Ex record whose payload ends in a `GROUP_AFFINITY` array.
fn affinity_array_bounds(rel: u32, rec: &[u8]) -> Option<(usize, usize, usize, bool)> {
    match rel {
        RELATION_PROCESSOR_CORE
        | RELATION_PROCESSOR_PACKAGE
        | RELATION_PROCESSOR_DIE
        | RELATION_PROCESSOR_MODULE => {
            if rec.len() < 32 {
                return None;
            }
            let raw_count = read_u16(rec, 30)? as usize;
            let max_groups = (rec.len() - 32) / GROUP_AFFINITY_SIZE;
            Some((30, 32, raw_count.min(max_groups), true))
        }
        RELATION_NUMA_NODE | RELATION_NUMA_NODE_EX => {
            if rec.len() < 32 {
                return None;
            }
            let raw_count = read_u16(rec, 30)? as usize;
            let effective = if raw_count == 0 { 1 } else { raw_count };
            let max_groups = (rec.len() - 32) / GROUP_AFFINITY_SIZE;
            Some((30, 32, effective.min(max_groups), raw_count != 0))
        }
        RELATION_CACHE => {
            if rec.len() < 40 {
                return None;
            }
            let raw_count = read_u16(rec, 38)? as usize;
            let effective = if raw_count == 0 { 1 } else { raw_count };
            let max_groups = (rec.len() - 40) / GROUP_AFFINITY_SIZE;
            Some((38, 40, effective.min(max_groups), raw_count != 0))
        }
        _ => None,
    }
}

/// Filters and clamps variable-length `GetLogicalProcessorInformationEx` records in-place
/// to at most `cap` logical processors, compacting retained records to the front of `buf`.
/// Returns the compacted byte length.
pub fn clamp_logical_processor_info_ex(buf: &mut [u8], cap: u32) -> usize {
    if cap == 0 || buf.len() < EX_HEADER_SIZE {
        return buf.len();
    }

    let mut has_core_records = false;
    let mut core_g0_union = 0usize;
    let mut core_other_bits = 0u32;
    let mut other_g0_union = 0usize;
    let mut other_has_non_g0 = false;

    let mut off = 0usize;
    while off + EX_HEADER_SIZE <= buf.len() {
        let Some(rel) = read_u32(buf, off) else {
            break;
        };
        let Some(size_u32) = read_u32(buf, off + 4) else {
            break;
        };
        let size = size_u32 as usize;
        if size < EX_HEADER_SIZE || off.checked_add(size).is_none_or(|end| end > buf.len()) {
            break;
        }
        let Some(rec) = buf.get(off..off + size) else {
            break;
        };
        if let Some((_, arr_off, count, _)) = affinity_array_bounds(rel, rec) {
            if rel == RELATION_PROCESSOR_CORE {
                has_core_records = true;
            }
            for i in 0..count {
                let ga_off = arr_off + i * GROUP_AFFINITY_SIZE;
                let Some(mask) = read_usize(rec, ga_off) else {
                    break;
                };
                let Some(group) = read_u16(rec, ga_off + USIZE_SIZE) else {
                    break;
                };
                if rel == RELATION_PROCESSOR_CORE {
                    if group == 0 {
                        core_g0_union |= mask;
                    } else {
                        core_other_bits = core_other_bits.saturating_add(mask.count_ones());
                    }
                } else if group == 0 {
                    other_g0_union |= mask;
                } else if mask != 0 {
                    other_has_non_g0 = true;
                }
            }
        }
        off += size;
    }

    let (allowed_g0, drop_other_groups, skip_affinity_clamp) = if has_core_records {
        let total_cores = core_g0_union.count_ones().saturating_add(core_other_bits);
        if total_cores <= cap {
            return buf.len();
        }
        let mut allowed = 0usize;
        let mut remaining = cap;
        let mut scan = 0usize;
        while scan + EX_HEADER_SIZE <= buf.len() && remaining > 0 {
            let Some(rel) = read_u32(buf, scan) else {
                break;
            };
            let Some(size_u32) = read_u32(buf, scan + 4) else {
                break;
            };
            let size = size_u32 as usize;
            if size < EX_HEADER_SIZE || scan.checked_add(size).is_none_or(|end| end > buf.len()) {
                break;
            }
            if rel == RELATION_PROCESSOR_CORE {
                let Some(rec) = buf.get(scan..scan + size) else {
                    break;
                };
                if let Some((_, arr_off, count, _)) = affinity_array_bounds(rel, rec) {
                    for i in 0..count {
                        if remaining == 0 {
                            break;
                        }
                        let ga_off = arr_off + i * GROUP_AFFINITY_SIZE;
                        let Some(mask) = read_usize(rec, ga_off) else {
                            break;
                        };
                        let Some(group) = read_u16(rec, ga_off + USIZE_SIZE) else {
                            break;
                        };
                        if group != 0 {
                            continue;
                        }
                        let fresh = mask & !allowed;
                        if fresh == 0 {
                            continue;
                        }
                        let bits = fresh.count_ones();
                        if bits <= remaining {
                            allowed |= fresh;
                            remaining -= bits;
                        } else {
                            allowed |= clamp_mask(fresh, remaining);
                            remaining = 0;
                        }
                    }
                }
            }
            scan += size;
        }
        let drop_other = allowed.count_ones() >= cap;
        (Some(allowed), drop_other, false)
    } else if other_g0_union == 0 && !other_has_non_g0 {
        (None, false, false)
    } else if !other_has_non_g0 && other_g0_union.count_ones() <= cap {
        (None, false, true)
    } else {
        let allowed = clamp_mask(other_g0_union, cap);
        let drop_other = allowed.count_ones() >= cap;
        (Some(allowed), drop_other, false)
    };

    let mut remaining_other_core_bits = match allowed_g0 {
        Some(allowed) => cap.saturating_sub(allowed.count_ones()),
        None => 0,
    };

    let mut read_off = 0usize;
    let mut write_off = 0usize;
    while read_off + EX_HEADER_SIZE <= buf.len() {
        let Some(rel) = read_u32(buf, read_off) else {
            break;
        };
        let Some(size_u32) = read_u32(buf, read_off + 4) else {
            break;
        };
        let size = size_u32 as usize;
        if size < EX_HEADER_SIZE || read_off.checked_add(size).is_none_or(|end| end > buf.len()) {
            break;
        }

        let keep = {
            let Some(rec) = buf.get_mut(read_off..read_off + size) else {
                break;
            };
            if rel == RELATION_GROUP {
                clamp_group_relationship(rec, cap, allowed_g0);
                true
            } else if let Some((gc_off, arr_off, count, has_explicit_count)) =
                affinity_array_bounds(rel, rec)
            {
                if skip_affinity_clamp || count == 0 {
                    true
                } else if let Some(allowed) = allowed_g0 {
                    let mut kept = 0usize;
                    for i in 0..count {
                        let ga_off = arr_off + i * GROUP_AFFINITY_SIZE;
                        let Some(mask) = read_usize(rec, ga_off) else {
                            break;
                        };
                        let Some(group) = read_u16(rec, ga_off + USIZE_SIZE) else {
                            break;
                        };
                        let new_mask = if group == 0 {
                            mask & allowed
                        } else if drop_other_groups {
                            0
                        } else if rel == RELATION_PROCESSOR_CORE {
                            if remaining_other_core_bits == 0 {
                                0
                            } else {
                                let bits = mask.count_ones();
                                if bits <= remaining_other_core_bits {
                                    remaining_other_core_bits -= bits;
                                    mask
                                } else {
                                    let clamped = clamp_mask(mask, remaining_other_core_bits);
                                    remaining_other_core_bits = 0;
                                    clamped
                                }
                            }
                        } else {
                            mask
                        };
                        if new_mask != 0 {
                            write_usize(rec, ga_off, new_mask);
                            if kept != i {
                                let dst_off = arr_off + kept * GROUP_AFFINITY_SIZE;
                                rec.copy_within(ga_off..ga_off + GROUP_AFFINITY_SIZE, dst_off);
                            }
                            kept += 1;
                        }
                    }
                    if kept == 0 {
                        false
                    } else {
                        if has_explicit_count {
                            write_u16(rec, gc_off, kept as u16);
                        }
                        true
                    }
                } else {
                    true
                }
            } else {
                true
            }
        };

        if keep {
            if write_off != read_off {
                buf.copy_within(read_off..read_off + size, write_off);
            }
            write_off += size;
        }
        read_off += size;
    }
    write_off
}

fn clamp_group_relationship(rec: &mut [u8], cap: u32, allowed_g0: Option<usize>) {
    if rec.len() < 32 {
        return;
    }
    let Some(max_groups) = read_u16(rec, 8) else {
        return;
    };
    let Some(active_groups) = read_u16(rec, 10) else {
        return;
    };
    let max_entries = (rec.len() - 32) / PROCESSOR_GROUP_INFO_SIZE;
    let count = (active_groups as usize).min(max_entries);
    if count == 0 {
        return;
    }
    let mut remaining = cap;
    let mut kept_groups = 0u16;
    for i in 0..count {
        if remaining == 0 {
            break;
        }
        let g_off = 32 + i * PROCESSOR_GROUP_INFO_SIZE;
        let (Some(&g_max), Some(&g_active)) = (rec.get(g_off), rec.get(g_off + 1)) else {
            break;
        };
        let Some(g_mask) = read_usize(rec, g_off + 40) else {
            break;
        };
        let g_count = (g_active as u32).max(g_mask.count_ones());
        if g_count > remaining {
            let new_mask = if i == 0 {
                match allowed_g0 {
                    Some(allowed) => {
                        let masked = g_mask & allowed;
                        if masked != 0 {
                            masked
                        } else {
                            clamp_mask(g_mask, remaining)
                        }
                    }
                    None => clamp_mask(g_mask, remaining),
                }
            } else {
                clamp_mask(g_mask, remaining)
            };
            let new_active = if new_mask != 0 {
                new_mask.count_ones().min(remaining)
            } else {
                (g_active as u32).min(remaining)
            }
            .min(u8::MAX as u32) as u8;
            let rem_u8 = remaining.min(u8::MAX as u32) as u8;
            let new_max = g_max.min(rem_u8).max(new_active);
            if let Some(slot) = rec.get_mut(g_off) {
                *slot = new_max;
            }
            if let Some(slot) = rec.get_mut(g_off + 1) {
                *slot = new_active;
            }
            write_usize(rec, g_off + 40, new_mask);
            remaining = remaining.saturating_sub(new_active as u32);
        } else {
            remaining = remaining.saturating_sub(g_count);
        }
        kept_groups = kept_groups.saturating_add(1);
    }
    if kept_groups > 0 && kept_groups < active_groups {
        write_u16(rec, 10, kept_groups);
        if max_groups > kept_groups {
            write_u16(rec, 8, kept_groups);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_system_info_hook(info: *mut SystemInfo) {
        let Some(detour) = STATE.get_system_info.get() else {
            return;
        };
        // SAFETY: Forwards caller-provided `info` pointer directly to the real `GetSystemInfo`.
        unsafe { detour.call(info) };
        let cap = STATE.cap.load(Ordering::Acquire);
        if !info.is_null() && cap > 0 {
            // SAFETY: `info` is non-null and was just populated by the real `GetSystemInfo`.
            let before = unsafe { (*info).number_of_processors };
            // SAFETY: `info` is non-null, valid for writes, and exclusively accessed by this call.
            clamp_system_info(unsafe { &mut *info }, cap);
            if before > cap && !STATE.logged.swap(true, Ordering::Relaxed) {
                let _err = LastErrorGuard::new();
                log!("cpu: clamped reported processor count {before} -> {cap}");
            }
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_native_system_info_hook(info: *mut SystemInfo) {
        let Some(detour) = STATE.get_native_system_info.get() else {
            return;
        };
        // SAFETY: Forwards caller-provided `info` pointer directly to the real `GetNativeSystemInfo`.
        unsafe { detour.call(info) };
        let cap = STATE.cap.load(Ordering::Acquire);
        if !info.is_null() && cap > 0 {
            // SAFETY: `info` is non-null, valid for writes, and was just populated by the real call.
            clamp_system_info(unsafe { &mut *info }, cap);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_active_processor_count_hook(group: u16) -> u32 {
        let Some(detour) = STATE.get_active_processor_count.get() else {
            return 0;
        };
        // SAFETY: Forwards scalar `group` argument to the real `GetActiveProcessorCount`.
        let real = unsafe { detour.call(group) };
        let cap = STATE.cap.load(Ordering::Acquire);
        clamp_processor_count(group, real, cap)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_logical_processor_information_hook(
        buf: *mut SystemLogicalProcessorInformation,
        return_length: *mut u32,
    ) -> i32 {
        let Some(detour) = STATE.get_logical_processor_information.get() else {
            return 0;
        };
        // SAFETY: Forwards caller-provided buffers directly to the real `GetLogicalProcessorInformation`.
        let ret = unsafe { detour.call(buf, return_length) };
        let cap = STATE.cap.load(Ordering::Acquire);
        if ret != 0 && !buf.is_null() && !return_length.is_null() && cap > 0 {
            // SAFETY: Real call succeeded with non-null `return_length` holding written byte count.
            let byte_len = unsafe { *return_length } as usize;
            let entry_size = std::mem::size_of::<SystemLogicalProcessorInformation>();
            let count = byte_len / entry_size;
            if count > 0 {
                // SAFETY: Real call succeeded and wrote `count` initialized entries into `buf`.
                let entries = unsafe { std::slice::from_raw_parts_mut(buf, count) };
                let kept = clamp_logical_processor_info(entries, cap);
                // SAFETY: `return_length` is non-null and writable per Win32 API contract.
                unsafe { *return_length = (kept * entry_size) as u32 };
            }
        }
        ret
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_logical_processor_information_ex_hook(
        relationship_type: u32,
        buf: *mut u8,
        return_length: *mut u32,
    ) -> i32 {
        let Some(detour) = STATE.get_logical_processor_information_ex.get() else {
            return 0;
        };
        // SAFETY: Forwards caller-provided buffers directly to the real `GetLogicalProcessorInformationEx`.
        let ret = unsafe { detour.call(relationship_type, buf, return_length) };
        let cap = STATE.cap.load(Ordering::Acquire);
        if ret != 0 && !buf.is_null() && !return_length.is_null() && cap > 0 {
            // SAFETY: Real call succeeded with non-null `return_length` holding written byte count.
            let byte_len = unsafe { *return_length } as usize;
            if byte_len >= EX_HEADER_SIZE {
                // SAFETY: Real call succeeded and wrote `byte_len` bytes into `buf`.
                let slice = unsafe { std::slice::from_raw_parts_mut(buf, byte_len) };
                let new_len = clamp_logical_processor_info_ex(slice, cap);
                // SAFETY: `return_length` is non-null and writable per Win32 API contract.
                unsafe { *return_length = new_len as u32 };
            }
        }
        ret
    }
}

#[cfg(test)]
#[path = "cpu_tests.rs"]
mod tests;
