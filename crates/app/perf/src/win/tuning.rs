//! Live Windows CPU Sets partitioning, priority boost, and EcoQoS background throttling controls.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_SET_INFORMATION,
    PROCESS_SET_LIMITED_INFORMATION, SetPriorityClass,
};

use peerparty_gfx::gpu::system_proc_pub;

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
pub(super) struct PowerThrottlingState {
    pub(super) version: u32,
    pub(super) control_mask: u32,
    pub(super) state_mask: u32,
}

pub(super) const fn power_throttling_opt_out_state() -> PowerThrottlingState {
    PowerThrottlingState {
        version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: BACKGROUND_THROTTLING_OPT_OUT_MASK,
        state_mask: 0,
    }
}

pub(super) const fn power_throttling_exec_speed_opt_out_state() -> PowerThrottlingState {
    PowerThrottlingState {
        version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        state_mask: 0,
    }
}

pub(super) const fn priority_boost_throttling_state(boost: bool) -> Option<PowerThrottlingState> {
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
