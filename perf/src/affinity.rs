//! OS process CPU affinity, priority boost, and throttling helpers.

#[cfg(unix)]
use crate::linux;
#[cfg(windows)]
use crate::win;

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
