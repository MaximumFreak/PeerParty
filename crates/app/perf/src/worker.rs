//! Background `peerparty-perf` telemetry worker thread.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::{
    DiagContext, PerfInstanceInput, PerfMonitor, PerfSnapshot, SAMPLE_INTERVAL, SampleMode,
};

/// Input bundle sent to the background `peerparty-perf` thread only when a new sample is due.
#[derive(Clone, Debug)]
pub struct PerfSampleRequest {
    /// Per-copy telemetry inputs for this sample.
    pub instances: Vec<PerfInstanceInput>,
    /// Fallback target refresh rate (Hz).
    pub target_hz: u32,
    /// Refresh rate (Hz) per monitor index.
    pub monitor_hz: Vec<u32>,
    /// Session flags suppressing already-enabled diagnostic fix suggestions.
    pub diag: DiagContext,
    /// Whether to collect full per-process stats or system-only telemetry.
    pub mode: SampleMode,
}

struct WorkerState {
    pending: Option<PerfSampleRequest>,
    stop: bool,
}

struct WorkerShared {
    state: Mutex<WorkerState>,
    cvar: Condvar,
    latest: Mutex<(u64, Arc<PerfSnapshot>)>,
}

/// Non-blocking wrapper that runs [`PerfMonitor`] on a lazily spawned background thread
/// (`peerparty-perf`), publishing the latest [`Arc<PerfSnapshot>`] so the main input and
/// compositor thread never blocks on `/proc` walks, `read_link` FD scans,
/// `TH32CS_SNAPPROCESS`, or `D3DKMTQueryStatistics`.
pub struct BackgroundPerfMonitor {
    shared: Arc<WorkerShared>,
    worker: Option<std::thread::JoinHandle<()>>,
    last_submitted_at: Option<Instant>,
    last_submitted_mode: SampleMode,
    last_submitted_count: usize,
}

impl Default for BackgroundPerfMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundPerfMonitor {
    /// Creates a new idle monitor; the worker thread spawns lazily on the first sample request.
    pub fn new() -> Self {
        Self {
            shared: Arc::new(WorkerShared {
                state: Mutex::new(WorkerState {
                    pending: None,
                    stop: false,
                }),
                cvar: Condvar::new(),
                latest: Mutex::new((0, Arc::new(PerfSnapshot::default()))),
            }),
            worker: None,
            last_submitted_at: None,
            last_submitted_mode: SampleMode::Full,
            last_submitted_count: 0,
        }
    }

    /// Returns the most recently published telemetry snapshot without blocking.
    pub fn snapshot(&self) -> Arc<PerfSnapshot> {
        let guard = match self.shared.latest.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        Arc::clone(&guard.1)
    }

    /// Returns `(generation, snapshot)` where `generation` increments monotonically on each
    /// completed background sample (`0` before the first sample finishes).
    pub fn snapshot_with_gen(&self) -> (u64, Arc<PerfSnapshot>) {
        let guard = match self.shared.latest.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        (guard.0, Arc::clone(&guard.1))
    }

    /// True if a new background sample should be submitted for `(instance_count, mode)` at `now`.
    pub fn needs_sample(&self, instance_count: usize, mode: SampleMode, now: Instant) -> bool {
        if self.last_submitted_at.is_none() || self.last_submitted_count != instance_count {
            return true;
        }
        if mode == SampleMode::Full && self.last_submitted_mode == SampleMode::SystemOnly {
            return true;
        }
        self.last_submitted_at
            .is_some_and(|t| now.saturating_duration_since(t) >= SAMPLE_INTERVAL)
    }

    /// When the next periodic background sample is due (`None` if never sampled yet).
    pub fn next_sample_at(&self) -> Option<Instant> {
        self.last_submitted_at.map(|t| t + SAMPLE_INTERVAL)
    }

    /// Submits a background sample request if one is due, invoking `build_request` ONLY when
    /// a sample is actually needed so non-due ticks allocate zero `PerfInstanceInput`s or strings.
    /// Always returns the latest published `Arc<PerfSnapshot>` immediately without blocking.
    pub fn request_sample_if_due(
        &mut self,
        instance_count: usize,
        mode: SampleMode,
        build_request: impl FnOnce() -> PerfSampleRequest,
    ) -> Arc<PerfSnapshot> {
        self.request_sample_if_due_at(instance_count, mode, Instant::now(), build_request)
    }

    /// Same as [`Self::request_sample_if_due`] with an explicit timestamp (for deterministic tests).
    pub fn request_sample_if_due_at(
        &mut self,
        instance_count: usize,
        mode: SampleMode,
        now: Instant,
        build_request: impl FnOnce() -> PerfSampleRequest,
    ) -> Arc<PerfSnapshot> {
        if self.needs_sample(instance_count, mode, now) {
            self.ensure_worker();
            self.last_submitted_at = Some(now);
            self.last_submitted_mode = mode;
            self.last_submitted_count = instance_count;
            let req = build_request();
            {
                let mut guard = match self.shared.state.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                guard.pending = Some(req);
            }
            self.shared.cvar.notify_one();
        }
        self.snapshot()
    }

    #[cfg(test)]
    pub(crate) fn has_worker(&self) -> bool {
        self.worker.is_some()
    }

    fn ensure_worker(&mut self) {
        if self.worker.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new()
            .name("peerparty-perf".into())
            .spawn(move || perf_worker_loop(shared))
        {
            Ok(handle) => self.worker = Some(handle),
            Err(err) => {
                peerparty_rt::logging::shell_note(&format!(
                    "perf: failed to spawn peerparty-perf background thread: {err}"
                ));
            }
        }
    }
}

/// Maximum time [`BackgroundPerfMonitor::drop`] waits for an in-flight OS telemetry query
/// to finish before detaching the worker thread so session teardown never hangs.
const DROP_JOIN_WAIT: Duration = Duration::from_millis(500);

impl Drop for BackgroundPerfMonitor {
    fn drop(&mut self) {
        {
            let mut guard = match self.shared.state.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            guard.stop = true;
            guard.pending = None;
        }
        self.shared.cvar.notify_all();
        if let Some(handle) = self.worker.take() {
            let until = Instant::now() + DROP_JOIN_WAIT;
            while !handle.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

fn perf_worker_loop(shared: Arc<WorkerShared>) {
    let mut monitor = PerfMonitor::default();
    loop {
        let req = {
            let mut guard = match shared.state.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            loop {
                if guard.stop {
                    return;
                }
                if let Some(req) = guard.pending.take() {
                    break req;
                }
                guard = match shared.cvar.wait(guard) {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
            }
        };

        let snap = Arc::new(
            monitor
                .sample_unthrottled(
                    &req.instances,
                    req.target_hz,
                    &req.monitor_hz,
                    req.diag,
                    req.mode,
                )
                .clone(),
        );

        let mut latest = match shared.latest.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        latest.0 = latest.0.wrapping_add(1);
        latest.1 = snap;
    }
}
