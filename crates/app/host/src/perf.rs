//! Thin host adapter over [`peerparty_perf`], projecting `InstanceConn`
//! and `CompositorWindow` state into the crate's decoupled telemetry inputs.

#[cfg(windows)]
pub use peerparty_perf::disable_background_throttling;
pub use peerparty_perf::{
    AutoFairPacer, AutoPaceChange, BackgroundPerfMonitor, CaptureKind, CopyPerf, DiagContext,
    IssueKind, IssueSeverity, PerfFix, PerfHudMode, PerfInstanceInput, PerfIssue, PerfMonitor,
    PerfPreset, PerfSampleRequest, PerfSnapshot, SAMPLE_INTERVAL, SAMPLE_SECS, SampleMode,
    SystemPerf, apply_cpu_balance_live_pids, apply_priority_boost_live_pids, diagnose_issues, hud,
};
#[cfg(unix)]
pub use peerparty_perf::{apply_cpu_affinity_pid, format_proton_cpu_topology, slot_cpu_partition};

use std::sync::Arc;

use super::compositor::CompositorWindow;
use super::instance::InstanceConn;

/// Requests a background telemetry refresh when due (skipping all input/string allocations
/// when `SAMPLE_INTERVAL` has not elapsed) and returns the latest published `Arc<PerfSnapshot>`
/// without blocking the host input/compositor thread.
pub fn sample_instances(
    monitor: &mut BackgroundPerfMonitor,
    instances: &[InstanceConn],
    compositor: Option<&CompositorWindow>,
    target_hz: u32,
    monitor_hz: &[u32],
    diag: DiagContext,
    mode: SampleMode,
) -> Arc<PerfSnapshot> {
    monitor.request_sample_if_due(instances.len(), mode, || {
        let inputs: Vec<PerfInstanceInput> = instances
            .iter()
            .enumerate()
            .map(|(i, inst)| {
                let name = inst
                    .spec
                    .identity_override
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Player {}", i + 1));
                let ring_hdr = inst.ring.as_ref().map(|r| r.header());
                let pub_frame = ring_hdr.and_then(|h| h.published());
                let ring_perf = ring_hdr.and_then(|h| h.perf_summary());
                let (generation, seq) = pub_frame.map_or((0, 0), |p| (p.generation, p.seq));
                let api = inst
                    .surface
                    .as_ref()
                    .map(|s| s.api.clone())
                    .or_else(|| inst.viewport.as_ref().map(|v| v.api.clone()))
                    .unwrap_or_default();
                let viewport = inst
                    .surface
                    .as_ref()
                    .map(|s| (s.width, s.height))
                    .or_else(|| inst.viewport.as_ref().map(|v| (v.width, v.height)))
                    .unwrap_or((0, 0));
                PerfInstanceInput {
                    name,
                    pid: inst.pid,
                    launch_pid: inst.launch_pid(),
                    gone: inst.is_gone(),
                    generation,
                    seq,
                    ring_perf,
                    has_surface: inst.surface.is_some(),
                    api,
                    viewport,
                    gpu_live: compositor.is_some_and(|c| c.is_gpu_live(i)),
                    dwm_fallback: compositor.is_some_and(|c| c.is_dwm_fallback(i)),
                    monitor: compositor.map_or(0, |c| c.pane_monitor(i) as u8),
                    render_scale: compositor.map_or(100, |c| c.pane_render_scale(i)),
                }
            })
            .collect();
        PerfSampleRequest {
            instances: inputs,
            target_hz,
            monitor_hz: monitor_hz.to_vec(),
            diag,
            mode,
        }
    })
}

/// Computes the target FPS displayed in the performance HUD for a single pane.
pub(crate) fn hud_target_fps(
    pane_cap: Option<u16>,
    global_cap: u16,
    monitor_hz: u32,
    sync: peerparty_layout::StudioSync,
) -> f32 {
    let cap = pane_cap.unwrap_or(global_cap);
    if cap > 0 {
        f32::from(cap)
    } else {
        let hz = monitor_hz.max(30) as f32;
        match sync {
            peerparty_layout::StudioSync::Half => hz * 0.5,
            peerparty_layout::StudioSync::Third => hz / 3.0,
            _ => hz,
        }
    }
}

/// Applies or clears live CPU core affinity partitioning across running game processes.
pub fn apply_cpu_balance_live(instances: &[InstanceConn], enable: bool) -> usize {
    let pids = active_pids(instances);
    peerparty_perf::apply_cpu_balance_live_pids(&pids, enable)
}

/// Raises or restores live process priority (and disables Windows EcoQoS background throttling).
pub fn apply_priority_boost_live(instances: &[InstanceConn], boost: bool) -> usize {
    let pids = active_pids(instances);
    peerparty_perf::apply_priority_boost_live_pids(&pids, boost)
}

fn active_pids(instances: &[InstanceConn]) -> Vec<u32> {
    instances
        .iter()
        .filter(|i| !i.is_gone())
        .map(InstanceConn::active_perf_pid)
        .filter(|&p| p != 0)
        .collect()
}
