//! Unix telemetry sampling helpers for [`crate::PerfMonitor`].

use std::collections::HashMap;
use std::time::Instant;

use super::PlatformBatch;
use crate::types::{PerfInstanceInput, SampleMode};

pub(crate) use crate::linux::PlatformGpuSampler;

pub(crate) fn sample_platform(
    gpu: &mut PlatformGpuSampler,
    instances: &[PerfInstanceInput],
    mode: SampleMode,
    now: Instant,
) -> PlatformBatch {
    let (gpu_sys, proc_groups) = if mode == SampleMode::Full {
        let launch_pids: Vec<u32> = instances
            .iter()
            .filter(|i| !i.gone)
            .map(stat_pid_for)
            .filter(|&p| p != 0)
            .collect();
        let groups = crate::linux::query_process_groups(&launch_pids);
        let sample = gpu.sample_groups(&groups, now, mode);
        (sample, groups)
    } else {
        let empty = HashMap::new();
        let sample = gpu.sample_groups(&empty, now, mode);
        (sample, empty)
    };
    PlatformBatch {
        gpu_sys,
        proc_threads: HashMap::new(),
        proc_groups,
    }
}

pub(crate) fn stat_pid_for(inst: &PerfInstanceInput) -> u32 {
    if inst.launch_pid != 0 {
        inst.launch_pid
    } else {
        inst.pid
    }
}

pub(crate) fn query_copy_stats(
    gpu: &PlatformGpuSampler,
    stat_pid: u32,
    _proc_threads: &mut HashMap<u32, u32>,
    proc_groups: &HashMap<u32, (u64, u32, u32, Vec<u32>)>,
) -> (Option<u64>, u32, u32, Option<f32>, Option<u32>) {
    let (cpu, ram, thr) = proc_groups
        .get(&stat_pid)
        .map_or((None, 0, 0), |&(c, r, t, _)| (Some(c), r, t));
    (
        cpu,
        ram,
        thr,
        gpu.process_gpu_pct(stat_pid),
        gpu.process_vram_mib(stat_pid),
    )
}

pub(crate) fn query_system_cpu_ticks() -> Option<(u64, u64)> {
    crate::linux::query_system_cpu_ticks()
}

pub(crate) fn query_system_ram_mib() -> (u32, u32) {
    crate::linux::query_system_ram_mib()
}
