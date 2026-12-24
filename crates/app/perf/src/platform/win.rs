//! Windows telemetry sampling helpers for [`crate::PerfMonitor`].

use std::collections::HashMap;
use std::time::Instant;

use super::PlatformBatch;
use crate::types::{PerfInstanceInput, SampleMode};

pub(crate) use crate::win::PlatformGpuSampler;

pub(crate) fn sample_platform(
    gpu: &mut PlatformGpuSampler,
    instances: &[PerfInstanceInput],
    mode: SampleMode,
    now: Instant,
) -> PlatformBatch {
    let (gpu_sys, proc_threads) = if mode == SampleMode::Full {
        let pids: Vec<u32> = instances
            .iter()
            .filter(|i| !i.gone && i.pid != 0)
            .map(|i| i.pid)
            .collect();
        (gpu.sample(&pids, now), crate::win::query_thread_counts())
    } else {
        (gpu.sample(&[], now), HashMap::new())
    };
    PlatformBatch {
        gpu_sys,
        proc_threads,
        proc_groups: HashMap::new(),
    }
}

pub(crate) fn stat_pid_for(inst: &PerfInstanceInput) -> u32 {
    inst.pid
}

pub(crate) fn query_copy_stats(
    gpu: &PlatformGpuSampler,
    stat_pid: u32,
    proc_threads: &mut HashMap<u32, u32>,
    _proc_groups: &HashMap<u32, (u64, u32, u32, Vec<u32>)>,
) -> (Option<u64>, u32, u32, Option<f32>, Option<u32>) {
    let (cpu, ram, st_t) = crate::win::query_process_cpu_ram_threads(stat_pid);
    let thr = if st_t > 0 {
        st_t
    } else {
        proc_threads.remove(&stat_pid).unwrap_or(0)
    };
    (
        Some(cpu),
        ram,
        thr,
        gpu.process_gpu_pct(stat_pid),
        gpu.process_vram_mib(stat_pid),
    )
}

pub(crate) fn query_system_cpu_ticks() -> Option<(u64, u64)> {
    crate::win::query_system_cpu_ticks()
}

pub(crate) fn query_system_ram_mib() -> (u32, u32) {
    crate::win::query_system_ram_mib()
}
