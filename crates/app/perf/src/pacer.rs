//! Closed-loop fair-share FPS pacer for GPU-bound split-screen sessions.

use std::time::{Duration, Instant};

use crate::{CaptureKind, CopyPerf};

const AUTO_PACE_TIERS: [u16; 3] = [60, 45, 30];
const AUTO_PACE_DOWN_HOLD: Duration = Duration::from_secs(5);
const AUTO_PACE_UP_HOLD: Duration = Duration::from_secs(8);
const AUTO_PACE_UP_BACKOFF: Duration = Duration::from_secs(30);
const AUTO_PACE_COOLDOWN: Duration = Duration::from_secs(8);
const AUTO_PACE_SETTLE: Duration = Duration::from_secs(5);
const AUTO_PACE_GPU_HIGH: f32 = 92.0;
const AUTO_PACE_GPU_SAT: f32 = 95.0;
const AUTO_PACE_GPU_LOW: f32 = 72.0;

/// Transition emitted by `AutoFairPacer::update` when the fair-share cap changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoPaceChange {
    /// New shared FPS cap (`None` to release back to uncapped).
    pub cap: Option<u16>,
    /// Short machine-readable reason for the transition.
    pub reason: &'static str,
}

/// Explicit hysteresis and hold-off phase for [`AutoFairPacer`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PacerPhase {
    #[default]
    Idle,
    /// Waiting for transition frames to flush before evaluating telemetry.
    Settling { until: Instant },
    /// Holding off further tier changes immediately after a cap step.
    Cooldown { until: Instant },
    /// Sustained GPU pressure / starvation / stutter observed since `since`.
    PressureHold { since: Instant },
    /// Sustained GPU headroom observed since `since` (only when `active_cap.is_some()`).
    HeadroomHold { since: Instant },
}

/// Closed-loop fair-share FPS pacer for low-power handheld APUs.
///
/// When 2+ copies compete for a saturated GPU (`>= 92%` busy) and experience starvation,
/// sustained frametime stutter (low 1% lows backed by elevated MAD jitter), or sustained
/// sub-50 FPS GPU saturation (`>= 95%`), this steps all copies onto a shared
/// headroom-preserving tier (`[60, 45, 30]`) after `AUTO_PACE_DOWN_HOLD` so the faster
/// copy yields GPU budget and drains render-queue latency. When GPU headroom returns
/// (`<= 72%` busy with all copies meeting the cap and stable pacing) for
/// `AUTO_PACE_UP_HOLD` (or `AUTO_PACE_UP_BACKOFF` when retrying a tier that recently
/// stepped down), it steps back up and releases to `None`.
#[derive(Debug, Default)]
pub struct AutoFairPacer {
    pub(crate) active_cap: Option<u16>,
    last_failed_tier: Option<u16>,
    phase: PacerPhase,
}

impl AutoFairPacer {
    /// Clears both active cap and hysteresis timers.
    pub fn reset(&mut self) {
        self.active_cap = None;
        self.last_failed_tier = None;
        self.phase = PacerPhase::Idle;
    }

    /// Clears active cap and timers and enforces a short settle grace period so manual
    /// FPS/VSync changes don't immediately re-trigger on stale transition frames.
    pub fn reset_with_settle(&mut self, now: Instant) {
        self.reset();
        self.phase = PacerPhase::Settling {
            until: now + AUTO_PACE_SETTLE,
        };
    }

    /// Clears only the hysteresis hold timers while keeping any active cap and wait gates steady.
    pub fn pause(&mut self) {
        if matches!(
            self.phase,
            PacerPhase::PressureHold { .. } | PacerPhase::HeadroomHold { .. }
        ) {
            self.phase = PacerPhase::Idle;
        }
    }

    /// Clears hysteresis timers and holds off new evaluations for `AUTO_PACE_SETTLE`
    /// after `now` (used while the Full Menu is open or right as the pacer arms so
    /// transition frames flush from the 120-frame window before counting).
    pub fn pause_until_settled(&mut self, now: Instant) {
        let mut until = now + AUTO_PACE_SETTLE;
        if let PacerPhase::Settling { until: cur } | PacerPhase::Cooldown { until: cur } =
            self.phase
            && cur > until
        {
            until = cur;
        }
        self.phase = PacerPhase::Settling { until };
    }

    /// Evaluates the latest telemetry sample at `now`. Returns `Some(AutoPaceChange)` only
    /// when the target cap changes.
    pub fn update(
        &mut self,
        copies: &[CopyPerf],
        gpu_pct: Option<f32>,
        now: Instant,
    ) -> Option<AutoPaceChange> {
        let mut live_count = 0usize;
        let mut active_count = 0usize;
        for c in copies {
            if !c.gone {
                live_count += 1;
                if c.fps >= 5.0 {
                    active_count += 1;
                }
            }
        }
        if live_count < 2 {
            let had = self.active_cap.is_some();
            self.reset();
            return had.then_some(AutoPaceChange {
                cap: None,
                reason: "solo",
            });
        }
        let Some(gpu) = gpu_pct else {
            self.pause();
            return None;
        };
        if active_count < 2 {
            self.pause_until_settled(now);
            return None;
        }
        let mut active: Vec<&CopyPerf> = Vec::with_capacity(active_count);
        active.extend(copies.iter().filter(|c| !c.gone && c.fps >= 5.0));
        match self.phase {
            PacerPhase::Settling { until } | PacerPhase::Cooldown { until } if now < until => {
                return None;
            }
            PacerPhase::Settling { .. } | PacerPhase::Cooldown { .. } => {
                self.phase = PacerPhase::Idle;
            }
            PacerPhase::Idle
            | PacerPhase::PressureHold { .. }
            | PacerPhase::HeadroomHold { .. } => {}
        }

        let mut lo_fps = f32::INFINITY;
        let mut hi_fps = 0.0f32;
        let mut sum_fps = 0.0f32;
        let mut stuttering = false;
        let mut low_stutter_at_cap = false;
        for c in &active {
            lo_fps = lo_fps.min(c.fps);
            hi_fps = hi_fps.max(c.fps);
            sum_fps += c.fps;
            if copy_stuttering(c, c.fps, 0.65) {
                stuttering = true;
            }
            if let Some(cap) = self.active_cap
                && copy_stuttering(c, f32::from(cap), 0.62)
            {
                low_stutter_at_cap = true;
            }
        }
        let avg_fps = sum_fps / active.len() as f32;

        // Suppress mixed-refresh disparity ONLY when the faster copy is genuinely near its
        // own display refresh (e.g. 90 FPS @ 90 Hz + 60 FPS @ 60 Hz). When the faster copy
        // is already bottlenecked below its refresh (e.g. 44 FPS @ 90 Hz + 34 FPS @ 60 Hz),
        // raw disparity is real GPU starvation and must not be masked by monitor_hz ratios.
        let mut starving = false;
        for (idx, a) in active.iter().enumerate() {
            for b in active.iter().skip(idx + 1) {
                let (hi, lo) = if a.fps >= b.fps { (*a, *b) } else { (*b, *a) };
                if hi.fps - lo.fps < 6.0 || lo.fps >= hi.fps * 0.85 {
                    continue;
                }
                let hi_at_refresh = hi.fps >= hi.monitor_hz.max(30) as f32 * 0.90;
                if hi_at_refresh {
                    let r_hi = hi.fps / hi.monitor_hz.max(30) as f32;
                    let r_lo = lo.fps / lo.monitor_hz.max(30) as f32;
                    let (r_max, r_min) = if r_hi >= r_lo {
                        (r_hi, r_lo)
                    } else {
                        (r_lo, r_hi)
                    };
                    if r_min >= r_max * 0.78 {
                        continue;
                    }
                }
                starving = true;
                break;
            }
            if starving {
                break;
            }
        }

        let gpu_sat_low_fps = gpu >= AUTO_PACE_GPU_SAT && lo_fps < 50.0;
        let cap_struggling = self
            .active_cap
            .is_some_and(|cap| lo_fps < f32::from(cap) * 0.88 || low_stutter_at_cap);
        let pressure_reason = if gpu >= AUTO_PACE_GPU_HIGH {
            if self.active_cap.is_some() {
                if cap_struggling {
                    Some(if low_stutter_at_cap {
                        "step-down-stutter"
                    } else {
                        "step-down"
                    })
                } else if starving {
                    Some("step-down-starvation")
                } else {
                    None
                }
            } else if starving && stuttering {
                Some("starvation+stutter")
            } else if starving {
                Some("starvation")
            } else if stuttering {
                Some("stutter")
            } else if gpu_sat_low_fps {
                Some("gpu-saturated")
            } else {
                None
            }
        } else {
            None
        };

        let stable_lows = active.iter().all(|c| {
            self.active_cap
                .is_none_or(|cap| !copy_stuttering(c, f32::from(cap), 0.72))
        });
        let has_headroom = self.active_cap.is_some_and(|cap| {
            gpu <= AUTO_PACE_GPU_LOW && lo_fps >= f32::from(cap) * 0.90 && stable_lows
        });

        if let Some(reason) = pressure_reason {
            let since = match self.phase {
                PacerPhase::PressureHold { since } => since,
                _ => {
                    self.phase = PacerPhase::PressureHold { since: now };
                    now
                }
            };
            if now.saturating_duration_since(since) >= AUTO_PACE_DOWN_HOLD {
                let target = next_down_cap(self.active_cap, lo_fps, avg_fps, hi_fps);
                if Some(target) != self.active_cap {
                    if let Some(prev) = self.active_cap
                        && target < prev
                    {
                        self.last_failed_tier = Some(prev);
                    }
                    self.active_cap = Some(target);
                    self.phase = PacerPhase::Cooldown {
                        until: now + AUTO_PACE_COOLDOWN,
                    };
                    return Some(AutoPaceChange {
                        cap: self.active_cap,
                        reason,
                    });
                }
            }
        } else if has_headroom {
            let next = next_up_cap(self.active_cap);
            let up_hold = if next.is_some() && next == self.last_failed_tier {
                AUTO_PACE_UP_BACKOFF
            } else {
                AUTO_PACE_UP_HOLD
            };
            let since = match self.phase {
                PacerPhase::HeadroomHold { since } => since,
                _ => {
                    self.phase = PacerPhase::HeadroomHold { since: now };
                    now
                }
            };
            if now.saturating_duration_since(since) >= up_hold {
                if next.is_none() {
                    self.last_failed_tier = None;
                }
                self.active_cap = next;
                self.phase = PacerPhase::Cooldown {
                    until: now + AUTO_PACE_COOLDOWN,
                };
                return Some(AutoPaceChange {
                    cap: next,
                    reason: "headroom",
                });
            }
        } else {
            self.pause();
        }
        None
    }
}

/// Detects sustained frametime stutter rather than isolated 1-2 frame GC/shader hitches.
/// When live hook MAD jitter (`pacing_jitter_ms`) is available, requires both a low 1%-low
/// ratio and elevated window-wide jitter so a smooth lock with a single 35 ms hitch holds steady.
fn copy_stuttering(c: &CopyPerf, ref_fps: f32, ratio: f32) -> bool {
    if c.fps < 15.0 || c.fps_1pct_low < 1.0 || c.fps_1pct_low >= ref_fps * ratio {
        return false;
    }
    let has_ring_jitter = c.pacing_jitter_ms > 0.0
        || matches!(c.capture, CaptureKind::PixelCopy | CaptureKind::GpuShared);
    if has_ring_jitter {
        let min_jitter = (c.frame_ms * 0.18).max(3.0);
        c.pacing_jitter_ms >= min_jitter
    } else {
        true
    }
}

fn next_down_cap(current: Option<u16>, lo_fps: f32, avg_fps: f32, hi_fps: f32) -> u16 {
    match current {
        None => {
            // Choose the highest clean tier that gives real GPU headroom below the faster
            // copy (`< hi_fps * 0.95`) and stays achievable by the slower copy (trying 60 FPS
            // first when copies are near 54-60+ FPS instead of skipping straight to 45 FPS).
            let sustain = lo_fps.min(avg_fps * 0.95);
            AUTO_PACE_TIERS
                .iter()
                .copied()
                .find(|&tier| {
                    let t = f32::from(tier);
                    t <= sustain * 1.12 && t < hi_fps * 0.95
                })
                .unwrap_or(AUTO_PACE_TIERS.last().copied().unwrap_or(30))
        }
        Some(cur) => AUTO_PACE_TIERS
            .iter()
            .copied()
            .find(|&tier| tier < cur)
            .unwrap_or(AUTO_PACE_TIERS.last().copied().unwrap_or(30)),
    }
}

fn next_up_cap(current: Option<u16>) -> Option<u16> {
    let cur = current?;
    AUTO_PACE_TIERS
        .iter()
        .rev()
        .copied()
        .find(|&tier| tier > cur)
}
