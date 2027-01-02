//! Stateful ~2 Hz telemetry monitor and pacing math.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use crate::diag::{DiagContext, IssueTracker, diagnose_issues};
use crate::platform::{self, PlatformGpuSampler};
use crate::types::{
    CaptureKind, CopyPerf, HISTORY_LEN, PerfInstanceInput, PerfSnapshot, SAMPLE_INTERVAL,
    SampleMode, SystemPerf,
};

struct SampleCopyArgs<'a> {
    index: usize,
    inst: &'a PerfInstanceInput,
    mode: SampleMode,
    now: Instant,
    logical_cores: u32,
    target_hz: u32,
    monitor_hz: &'a [u32],
}

struct RateQuery {
    index: usize,
    stat_pid: u32,
    now: Instant,
    generation: u32,
    seq: u32,
    cpu_100ns: Option<u64>,
    logical_cores: u32,
}

struct CopyHistoryUpdate {
    index: usize,
    gone: bool,
    stat_pid: u32,
    short_dt: bool,
    now: Instant,
    generation: u32,
    seq: u32,
    cpu_100ns: Option<u64>,
    fps: f32,
    frame_ms: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct PrevSample {
    pid: u32,
    at: Instant,
    generation: u32,
    seq: u32,
    cpu_100ns: Option<u64>,
}

/// Stateful ~2 Hz sampler tracking deltas across ticks for smooth FPS, CPU, GPU, and VRAM readings.
#[derive(Default)]
pub struct PerfMonitor {
    last_at: Option<Instant>,
    pub(crate) last_mode: SampleMode,
    prev_sys_cpu: Option<(u64, u64)>,
    sys_cpu_pct: f32,
    sys_cpu_history: VecDeque<f32>,
    sys_gpu_history: VecDeque<f32>,
    pub(crate) prev: HashMap<usize, PrevSample>,
    pub(crate) fps_history: HashMap<usize, VecDeque<f32>>,
    pub(crate) ft_history: HashMap<usize, VecDeque<f32>>,
    gpu: PlatformGpuSampler,
    issue_tracker: IssueTracker,
    snapshot: Arc<PerfSnapshot>,
}

impl PerfMonitor {
    /// Returns the most recently captured telemetry snapshot.
    pub fn snapshot(&self) -> &PerfSnapshot {
        &self.snapshot
    }

    /// Refreshes the full snapshot if `SAMPLE_INTERVAL` has elapsed (or if never sampled yet).
    pub fn sample(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
    ) -> &PerfSnapshot {
        self.sample_with_mode(instances, target_hz, monitor_hz, diag, SampleMode::Full)
    }

    /// Refreshes the snapshot in `mode` if `SAMPLE_INTERVAL` has elapsed, instance count
    /// changed, or `mode` upgraded from [`SampleMode::SystemOnly`] to [`SampleMode::Full`].
    pub fn sample_with_mode(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
        mode: SampleMode,
    ) -> &PerfSnapshot {
        self.sample_with_mode_at(instances, target_hz, monitor_hz, diag, mode, Instant::now())
    }

    pub(crate) fn sample_with_mode_at(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
        mode: SampleMode,
        now: Instant,
    ) -> &PerfSnapshot {
        let upgrading_mode = mode == SampleMode::Full && self.last_mode == SampleMode::SystemOnly;
        if !upgrading_mode
            && self
                .last_at
                .is_some_and(|t| now.saturating_duration_since(t) < SAMPLE_INTERVAL)
            && self.snapshot.copies.len() == instances.len()
        {
            return &self.snapshot;
        }
        self.sample_now(instances, target_hz, monitor_hz, diag, mode, now)
    }

    /// Always performs a fresh sample immediately (used by [`crate::BackgroundPerfMonitor`], which
    /// already throttles submissions to `SAMPLE_INTERVAL` on the calling thread).
    pub(crate) fn sample_unthrottled(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
        mode: SampleMode,
    ) -> Arc<PerfSnapshot> {
        self.sample_now(instances, target_hz, monitor_hz, diag, mode, Instant::now());
        Arc::clone(&self.snapshot)
    }

    pub(crate) fn sample_now(
        &mut self,
        instances: &[PerfInstanceInput],
        target_hz: u32,
        monitor_hz: &[u32],
        diag: DiagContext,
        mode: SampleMode,
        now: Instant,
    ) -> &PerfSnapshot {
        self.last_at = Some(now);
        self.last_mode = mode;
        static LOGICAL_CORES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        let logical_cores = *LOGICAL_CORES
            .get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get() as u32));
        let (ram_used_mib, ram_total_mib) = platform::query_system_ram_mib();
        self.update_system_cpu();

        let batch = platform::sample_platform(&mut self.gpu, instances, mode, now);
        if let Some(gp) = batch.gpu_sys.gpu_pct {
            push_history(&mut self.sys_gpu_history, gp);
        }

        let system = SystemPerf {
            logical_cores,
            cpu_pct: self.sys_cpu_pct,
            gpu_pct: batch.gpu_sys.gpu_pct,
            gpu_name: batch.gpu_sys.gpu_name.clone(),
            gpu_temp_c: batch.gpu_sys.gpu_temp_c,
            gpu_power_w: batch.gpu_sys.gpu_power_w,
            ram_used_mib,
            ram_total_mib,
            vram_used_mib: batch.gpu_sys.vram_used_mib,
            vram_budget_mib: batch.gpu_sys.vram_budget_mib,
            target_hz: target_hz.max(30),
            cpu_history: self.sys_cpu_history.iter().copied().collect(),
            gpu_history: self.sys_gpu_history.iter().copied().collect(),
        };

        let mut copies = Vec::with_capacity(instances.len());
        self.prev.retain(|&idx, _| idx < instances.len());
        self.fps_history.retain(|&idx, _| idx < instances.len());
        self.ft_history.retain(|&idx, _| idx < instances.len());
        let mut proc_threads = batch.proc_threads;
        for (i, inst) in instances.iter().enumerate() {
            copies.push(self.sample_copy(
                SampleCopyArgs {
                    index: i,
                    inst,
                    mode,
                    now,
                    logical_cores,
                    target_hz,
                    monitor_hz,
                },
                &mut proc_threads,
                &batch.proc_groups,
            ));
        }

        let issues = if mode == SampleMode::Full {
            let raw_issues = diagnose_issues(&copies, &system, diag);
            self.issue_tracker.update(raw_issues)
        } else {
            Vec::new()
        };
        self.snapshot = Arc::new(PerfSnapshot {
            copies,
            system,
            issues,
        });
        &self.snapshot
    }

    fn update_system_cpu(&mut self) {
        if let Some((idle, total)) = platform::query_system_cpu_ticks() {
            if let Some((prev_idle, prev_total)) = self.prev_sys_cpu {
                let d_total = total.saturating_sub(prev_total);
                let d_idle = idle.saturating_sub(prev_idle);
                if d_total > 0 {
                    let busy = d_total.saturating_sub(d_idle) as f64;
                    self.sys_cpu_pct = ((busy / d_total as f64) * 100.0) as f32;
                    self.sys_cpu_pct = self.sys_cpu_pct.clamp(0.0, 100.0);
                }
            }
            self.prev_sys_cpu = Some((idle, total));
        }
        push_history(&mut self.sys_cpu_history, self.sys_cpu_pct);
    }

    fn sample_copy(
        &mut self,
        args: SampleCopyArgs<'_>,
        proc_threads: &mut HashMap<u32, u32>,
        proc_groups: &HashMap<u32, (u64, u32, u32, Vec<u32>)>,
    ) -> CopyPerf {
        let SampleCopyArgs {
            index: i,
            inst,
            mode,
            now,
            logical_cores,
            target_hz,
            monitor_hz,
        } = args;
        let name = inst.name.clone();
        let stat_pid = platform::stat_pid_for(inst);

        let ring_perf = inst.ring_perf;
        let (generation, seq) = (inst.generation, inst.seq);
        let (cpu_100ns, ram_mib, threads, gpu_pct, vram_mib) =
            if mode == SampleMode::SystemOnly || inst.gone || stat_pid == 0 {
                (None, 0, 0, None, None)
            } else {
                platform::query_copy_stats(&self.gpu, stat_pid, proc_threads, proc_groups)
            };

        let (fps, cpu_pct, short_dt) = self.compute_rates(RateQuery {
            index: i,
            stat_pid,
            now,
            generation,
            seq,
            cpu_100ns,
            logical_cores,
        });
        let frame_ms = if short_dt {
            self.snapshot
                .copies
                .get(i)
                .filter(|c| !c.gone)
                .map_or(0.0, |c| c.frame_ms)
        } else if fps >= 0.5 {
            ring_perf.map_or(1000.0 / fps, |rp| rp.avg_ms)
        } else {
            0.0
        };

        let (fps_history, frame_ms_history) = self.update_copy_history(CopyHistoryUpdate {
            index: i,
            gone: inst.gone,
            stat_pid,
            short_dt,
            now,
            generation,
            seq,
            cpu_100ns,
            fps,
            frame_ms,
        });
        let (fps_1pct_low, frame_ms_p99, pacing_jitter_ms) =
            compute_pacing(fps, frame_ms, ring_perf, &fps_history);

        let capture = classify_capture(
            inst.gone,
            inst.gpu_live,
            inst.dwm_fallback,
            inst.has_surface,
            cfg!(unix),
        );
        let monitor = inst.monitor;
        let copy_hz = monitor_hz
            .get(usize::from(monitor))
            .copied()
            .unwrap_or(target_hz)
            .max(30);
        CopyPerf {
            index: i,
            name,
            pid: inst.pid,
            gone: inst.gone,
            fps,
            frame_ms,
            fps_1pct_low,
            frame_ms_p99,
            pacing_jitter_ms,
            has_ring_perf: ring_perf.is_some(),
            cpu_pct,
            gpu_pct,
            vram_mib,
            ram_mib,
            threads,
            capture,
            api: inst.api.clone(),
            viewport: inst.viewport,
            render_scale: inst.render_scale,
            monitor,
            monitor_hz: copy_hz,
            fps_history,
            frame_ms_history,
        }
    }

    fn compute_rates(&self, q: RateQuery) -> (f32, f32, bool) {
        let RateQuery {
            index: i,
            stat_pid,
            now,
            generation,
            seq,
            cpu_100ns,
            logical_cores,
        } = q;
        let mut fps = 0.0f32;
        let mut cpu_pct = 0.0f32;
        let mut short_dt = false;
        if let Some(prev) = self.prev.get(&i).copied()
            && prev.pid == stat_pid
        {
            let dt = now.saturating_duration_since(prev.at).as_secs_f32();
            if dt >= 0.05 {
                if generation != 0 && generation == prev.generation {
                    let dp = seq.wrapping_sub(prev.seq) & 0xff_ffff;
                    if dp < 0x80_0000 {
                        fps = (dp as f32 / dt).clamp(0.0, 999.0);
                    }
                }
                if let (Some(curr_cpu), Some(prev_cpu)) = (cpu_100ns, prev.cpu_100ns) {
                    let dcpu = curr_cpu.saturating_sub(prev_cpu) as f64;
                    let pct = (dcpu / 10_000_000.0)
                        / (f64::from(dt) * f64::from(logical_cores.max(1)))
                        * 100.0;
                    cpu_pct = (pct as f32).clamp(0.0, 100.0);
                }
            } else {
                short_dt = true;
                if let Some(prev_copy) = self.snapshot.copies.get(i).filter(|c| !c.gone) {
                    fps = prev_copy.fps;
                    cpu_pct = prev_copy.cpu_pct;
                }
            }
        }
        (fps, cpu_pct, short_dt)
    }

    fn update_copy_history(&mut self, u: CopyHistoryUpdate) -> (Vec<f32>, Vec<f32>) {
        let CopyHistoryUpdate {
            index: i,
            gone,
            stat_pid,
            short_dt,
            now,
            generation,
            seq,
            cpu_100ns,
            fps,
            frame_ms,
        } = u;
        let prev_pid = self.prev.get(&i).map(|p| p.pid);
        if !gone && stat_pid != 0 {
            if short_dt {
                if let Some(prev) = self.prev.get_mut(&i)
                    && prev.cpu_100ns.is_none()
                    && cpu_100ns.is_some()
                {
                    prev.cpu_100ns = cpu_100ns;
                }
            } else {
                let keep_prev_cpu = cpu_100ns.is_none()
                    && self
                        .prev
                        .get(&i)
                        .is_some_and(|p| p.pid == stat_pid && p.cpu_100ns.is_some());
                if !keep_prev_cpu {
                    self.prev.insert(
                        i,
                        PrevSample {
                            pid: stat_pid,
                            at: now,
                            generation,
                            seq,
                            cpu_100ns,
                        },
                    );
                }
                let f_hist = self.fps_history.entry(i).or_default();
                let ft_hist = self.ft_history.entry(i).or_default();
                if prev_pid.is_some_and(|p| p != stat_pid) {
                    f_hist.clear();
                    ft_hist.clear();
                }
                if fps >= 0.5 || !f_hist.is_empty() {
                    push_history(f_hist, fps);
                    push_history(ft_hist, if frame_ms > 0.0 { frame_ms } else { 0.0 });
                }
            }
        } else {
            self.prev.remove(&i);
            self.fps_history.remove(&i);
            self.ft_history.remove(&i);
        }
        let fps_history: Vec<f32> = self
            .fps_history
            .get(&i)
            .map(|h| h.iter().copied().collect())
            .unwrap_or_default();
        let frame_ms_history: Vec<f32> = self
            .ft_history
            .get(&i)
            .map(|h| h.iter().copied().collect())
            .unwrap_or_default();
        (fps_history, frame_ms_history)
    }
}

fn compute_pacing(
    fps: f32,
    frame_ms: f32,
    ring_perf: Option<peerparty_protocol::frame_ring::RingPerfSummary>,
    fps_history: &[f32],
) -> (f32, f32, f32) {
    if fps < 0.5 {
        return (0.0, 0.0, 0.0);
    }
    if let Some(rp) = ring_perf {
        let p99 = rp.p99_ms.max(frame_ms);
        let low = if p99 > 0.1 {
            (1000.0 / p99).min(fps)
        } else {
            fps
        };
        (low, p99, rp.jitter_ms)
    } else {
        let low = estimate_1pct_low(fps_history, fps);
        let p99 = if low >= 0.5 { 1000.0 / low } else { frame_ms };
        (low, p99, 0.0)
    }
}

pub(crate) fn push_history(q: &mut VecDeque<f32>, val: f32) {
    if q.len() >= HISTORY_LEN {
        q.pop_front();
    }
    q.push_back(val);
}

pub(crate) fn estimate_1pct_low(history: &[f32], current_fps: f32) -> f32 {
    // 5th percentile across 2 Hz samples approximates the 1% low floor when hook summary isn't populated.
    if history.len() < 20 {
        let mut count = 0usize;
        let mut min_v = f32::INFINITY;
        for &v in history {
            if v >= 0.5 {
                count += 1;
                if v.total_cmp(&min_v).is_lt() {
                    min_v = v;
                }
            }
        }
        return if count < 3 {
            current_fps
        } else {
            min_v.min(current_fps)
        };
    }
    let mut live: Vec<f32> = history.iter().copied().filter(|&v| v >= 0.5).collect();
    if live.len() < 3 {
        return current_fps;
    }
    let idx = (live.len() / 20).min(live.len() - 1);
    live.select_nth_unstable_by(idx, f32::total_cmp);
    live.get(idx).map_or(current_fps, |&v| v.min(current_fps))
}

/// Classifies a copy's active capture path without falsely flagging loading panes as
/// `DwmFallback` just because their window/viewport exists.
pub(crate) fn classify_capture(
    gone: bool,
    gpu_live: bool,
    dwm_fallback: bool,
    has_surface: bool,
    is_unix: bool,
) -> CaptureKind {
    if gone {
        CaptureKind::Starting
    } else if gpu_live {
        if is_unix {
            CaptureKind::PixelCopy
        } else {
            CaptureKind::GpuShared
        }
    } else if dwm_fallback {
        CaptureKind::DwmFallback
    } else if has_surface {
        CaptureKind::GpuShared
    } else {
        CaptureKind::Starting
    }
}

#[cfg(test)]
mod tests {
    use super::estimate_1pct_low;

    fn estimate_1pct_low_ref(history: &[f32], current_fps: f32) -> f32 {
        let mut live: Vec<f32> = history.iter().copied().filter(|&v| v >= 0.5).collect();
        if live.len() < 3 {
            return current_fps;
        }
        live.sort_by(f32::total_cmp);
        let idx = (live.len() / 20).min(live.len() - 1);
        live[idx].min(current_fps)
    }

    fn assert_same(history: &[f32], current_fps: f32) {
        let got = estimate_1pct_low(history, current_fps);
        let expected = estimate_1pct_low_ref(history, current_fps);
        assert_eq!(got.to_bits(), expected.to_bits(), "len={}", history.len());
    }

    #[test]
    fn estimate_1pct_low_matches_sort_reference() {
        assert_same(&[], 60.0);
        assert_same(&[0.0, 0.4, 59.0, 60.0], 58.0);
        assert_same(&[f32::NAN, 0.1, 40.0, f32::NAN, 50.0], 55.0);
        assert_same(&[f32::INFINITY, f32::INFINITY, f32::INFINITY], 45.0);

        for len in [12usize, 19, 20, 21, 60] {
            let hist: Vec<f32> = (0..len)
                .map(|i| {
                    if i % 7 == 0 {
                        0.25
                    } else if i % 11 == 0 {
                        f32::NAN
                    } else {
                        20.0 + ((i * 17) % 100) as f32
                    }
                })
                .collect();
            assert_same(&hist, 120.0);
            assert_same(&hist, 15.0);
            assert_same(&hist, 40.0);
        }

        // len >= 20 with fewer than 3 live entries.
        let mostly_low: Vec<f32> = (0..25).map(|i| if i < 2 { 60.0 } else { 0.2 }).collect();
        assert_same(&mostly_low, 48.0);
    }

    #[test]
    fn missing_cpu_sample_preserves_previous_valid_cpu_and_timestamp() {
        let mut mon = super::PerfMonitor::default();
        let t0 = std::time::Instant::now();
        let t1 = t0 + std::time::Duration::from_secs(1);
        let t2 = t0 + std::time::Duration::from_secs(2);

        mon.update_copy_history(super::CopyHistoryUpdate {
            index: 0,
            gone: false,
            stat_pid: 4242,
            short_dt: false,
            now: t0,
            generation: 1,
            seq: 10,
            cpu_100ns: Some(10_000_000),
            fps: 60.0,
            frame_ms: 16.6,
        });

        // Transient miss: cpu_100ns is None.
        let (_, cpu_miss, _) = mon.compute_rates(super::RateQuery {
            index: 0,
            stat_pid: 4242,
            now: t1,
            generation: 1,
            seq: 70,
            cpu_100ns: None,
            logical_cores: 4,
        });
        assert_eq!(cpu_miss, 0.0);
        mon.update_copy_history(super::CopyHistoryUpdate {
            index: 0,
            gone: false,
            stat_pid: 4242,
            short_dt: false,
            now: t1,
            generation: 1,
            seq: 70,
            cpu_100ns: None,
            fps: 60.0,
            frame_ms: 16.6,
        });

        let prev = mon.prev.get(&0).copied().expect("prev sample preserved");
        assert_eq!(prev.cpu_100ns, Some(10_000_000));
        assert_eq!(prev.at, t0);

        // Recovery after 2s with 2s of CPU work across 4 cores -> 25%, not 100%.
        let (_, cpu_rec, _) = mon.compute_rates(super::RateQuery {
            index: 0,
            stat_pid: 4242,
            now: t2,
            generation: 1,
            seq: 130,
            cpu_100ns: Some(30_000_000),
            logical_cores: 4,
        });
        assert!(
            (cpu_rec - 25.0).abs() < 0.1,
            "expected ~25% CPU after recovery, got {cpu_rec}"
        );
    }
}
