//! OS-specific sampling dispatch for [`crate::PerfMonitor`].

use std::collections::HashMap;

use crate::types::GpuSystemSample;

pub(crate) struct PlatformBatch {
    pub gpu_sys: GpuSystemSample,
    pub proc_threads: HashMap<u32, u32>,
    pub proc_groups: HashMap<u32, (u64, u32, u32, Vec<u32>)>,
}

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod win;

#[cfg(windows)]
pub(crate) use self::win::{
    PlatformGpuSampler, query_copy_stats, query_system_cpu_ticks, query_system_ram_mib,
    sample_platform, stat_pid_for,
};

#[cfg(unix)]
pub(crate) use self::unix::{
    PlatformGpuSampler, query_copy_stats, query_system_cpu_ticks, query_system_ram_mib,
    sample_platform, stat_pid_for,
};

#[cfg(not(any(windows, unix)))]
mod fallback {
    use std::collections::HashMap;
    use std::time::Instant;

    use super::PlatformBatch;
    use crate::types::{GpuSystemSample, PerfInstanceInput, SampleMode};

    #[derive(Default)]
    pub(crate) struct PlatformGpuSampler;

    pub(crate) fn sample_platform(
        _gpu: &mut PlatformGpuSampler,
        _instances: &[PerfInstanceInput],
        _mode: SampleMode,
        _now: Instant,
    ) -> PlatformBatch {
        PlatformBatch {
            gpu_sys: GpuSystemSample::default(),
            proc_threads: HashMap::new(),
            proc_groups: HashMap::new(),
        }
    }

    pub(crate) fn stat_pid_for(inst: &PerfInstanceInput) -> u32 {
        inst.pid
    }

    pub(crate) fn query_copy_stats(
        _gpu: &PlatformGpuSampler,
        _stat_pid: u32,
        _proc_threads: &mut HashMap<u32, u32>,
        _proc_groups: &HashMap<u32, (u64, u32, u32, Vec<u32>)>,
    ) -> (Option<u64>, u32, u32, Option<f32>, Option<u32>) {
        (None, 0, 0, None, None)
    }

    pub(crate) fn query_system_cpu_ticks() -> Option<(u64, u64)> {
        None
    }

    pub(crate) fn query_system_ram_mib() -> (u32, u32) {
        (0, 0)
    }
}

#[cfg(not(any(windows, unix)))]
pub(crate) use self::fallback::{
    PlatformGpuSampler, query_copy_stats, query_system_cpu_ticks, query_system_ram_mib,
    sample_platform, stat_pid_for,
};
