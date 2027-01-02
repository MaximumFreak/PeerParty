//! Frame-pacing and resource-bottleneck diagnostics with hysteresis tracking.

use std::collections::HashMap;

use peerparty_rt::t;

use crate::{CaptureKind, CopyPerf, SystemPerf};

/// Severity level of a performance diagnostic callout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueSeverity {
    /// Informational notice (minor stutter or fallback capture).
    Info,
    /// Actionable warning (uneven FPS, high VRAM/GPU/CPU pressure).
    Warning,
}

/// Stable diagnostic category used for hysteresis tracking and UI identity so notices
/// never shift widget IDs or jump around when telemetry fluctuates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IssueKind {
    /// Active copies are running at mismatched framerates.
    UnevenFps,
    /// System VRAM usage is near or above budget.
    HighVram,
    /// System GPU utilization is saturated while a copy lags behind target refresh.
    GpuBottleneck,
    /// Aggregate or system CPU utilization is saturated.
    HighCpu,
    /// A copy's 1% low FPS is significantly below its average FPS.
    FrameStutter,
    /// A copy is falling back to Windows DWM thumbnail capture.
    DwmFallback,
}

impl IssueKind {
    const ALL: [IssueKind; 6] = [
        Self::UnevenFps,
        Self::HighVram,
        Self::GpuBottleneck,
        Self::HighCpu,
        Self::FrameStutter,
        Self::DwmFallback,
    ];
}

/// Consecutive ~2 Hz samples an issue must persist before surfacing (1.0 s) and remain
/// clear before dismissing (3.0 s), preventing threshold flicker in the Performance UI.
const ISSUE_SHOW_STREAK: u8 = 2;
pub(crate) const ISSUE_HIDE_STREAK: u8 = 6;

#[derive(Clone, Debug)]
struct TrackedIssue {
    active: bool,
    seen_streak: u8,
    clear_streak: u8,
    latest: PerfIssue,
}

/// Debounces raw `diagnose_issues` output across ~2 Hz samples so transient frame spikes
/// never flicker notices in and out.
#[derive(Default)]
pub(crate) struct IssueTracker {
    entries: HashMap<IssueKind, TrackedIssue>,
}

impl IssueTracker {
    pub(crate) fn update(&mut self, raw: Vec<PerfIssue>) -> Vec<PerfIssue> {
        let mut by_kind: [Option<PerfIssue>; 6] = [const { None }; 6];
        for issue in raw {
            if let Some(slot) = by_kind.get_mut(issue.kind as usize) {
                *slot = Some(issue);
            }
        }
        for kind in IssueKind::ALL {
            if let Some(issue) = by_kind.get_mut(kind as usize).and_then(Option::take) {
                let entry = self.entries.entry(kind).or_insert_with(|| TrackedIssue {
                    active: false,
                    seen_streak: 0,
                    clear_streak: 0,
                    latest: issue.clone(),
                });
                entry.seen_streak = entry.seen_streak.saturating_add(1);
                entry.clear_streak = 0;
                entry.latest = issue;
                if entry.seen_streak >= ISSUE_SHOW_STREAK {
                    entry.active = true;
                }
            } else if let Some(entry) = self.entries.get_mut(&kind) {
                entry.seen_streak = 0;
                if entry.active {
                    entry.clear_streak = entry.clear_streak.saturating_add(1);
                    if entry.clear_streak >= ISSUE_HIDE_STREAK {
                        self.entries.remove(&kind);
                    }
                } else {
                    self.entries.remove(&kind);
                }
            }
        }
        IssueKind::ALL
            .into_iter()
            .filter_map(|k| {
                self.entries
                    .get(&k)
                    .filter(|e| e.active)
                    .map(|e| e.latest.clone())
            })
            .collect()
    }
}

/// One-click live remediation action attached to a diagnostic callout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfFix {
    /// Lock all copies to a shared FPS cap.
    LockSharedFps(u16),
    /// Lower active render scale percentage.
    SetRenderScale(u8),
    /// Switch compositor pacing to half refresh rate.
    SetHalfRefresh,
    /// Enable VRAM budget enforcement.
    EnableVramBudget,
    /// Enable CPU core balancing across copies.
    EnableCpuBalance,
    /// Enable process priority boosting for active copies.
    EnablePriorityBoost,
}

impl PerfFix {
    /// Localized button label describing this remediation action.
    pub fn label(self) -> String {
        match self {
            Self::LockSharedFps(fps) => t!("perf.fix_lock_fps", fps = fps),
            Self::SetRenderScale(pct) if pct == peerparty_protocol::session::RENDER_SCALE_AUTO => {
                format!("{} + CAS", t!("shell.fps_auto"))
            }
            Self::SetRenderScale(pct) => t!("perf.fix_scale", pct = pct),
            Self::SetHalfRefresh => t!("perf.fix_half_refresh").to_string(),
            Self::EnableVramBudget => t!("perf.fix_vram_budget").to_string(),
            Self::EnableCpuBalance => t!("perf.fix_cpu_balance").to_string(),
            Self::EnablePriorityBoost => t!("perf.fix_priority").to_string(),
        }
    }
}

/// An actionable diagnostic callout shown in the `Performance` tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerfIssue {
    /// Stable diagnostic category for hysteresis and widget identity.
    pub kind: IssueKind,
    /// Severity level (informational or warning).
    pub severity: IssueSeverity,
    /// Short localized headline.
    pub title: String,
    /// Supporting localized detail text.
    pub detail: String,
    /// Optional 1-click remediation action.
    pub fix: Option<PerfFix>,
}

/// Session flags passed into diagnostics so auto-fix buttons never suggest already-enabled options.
#[derive(Clone, Copy, Debug, Default)]
pub struct DiagContext {
    /// Whether VRAM budgeting is already enabled.
    pub vram_budget_on: bool,
    /// Whether CPU balancing is already enabled.
    pub cpu_balance_on: bool,
    /// Whether priority boost is already enabled.
    pub priority_boost_on: bool,
    /// Current session render scale setting.
    pub render_scale: u8,
}

/// Evaluates live metrics and produces concise, actionable callouts with 1-click fixes
/// when copies have mismatched framerates, GPU/VRAM bottlenecks, CPU contention, stutter,
/// or fallback capture.
pub fn diagnose_issues(
    copies: &[CopyPerf],
    system: &SystemPerf,
    diag: DiagContext,
) -> Vec<PerfIssue> {
    let mut issues = Vec::new();

    // 1. Mismatched framerates between active copies (normalized per monitor refresh rate).
    let active_fps = || copies.iter().filter(|c| !c.gone && c.fps >= 5.0);
    {
        let mut worst: Option<(&CopyPerf, &CopyPerf, f32)> = None;
        for (idx, a) in active_fps().enumerate() {
            for b in active_fps().skip(idx + 1) {
                let (hi, lo) = if a.fps >= b.fps { (a, b) } else { (b, a) };
                let diff = hi.fps - lo.fps;
                if diff < 10.0 || lo.fps >= hi.fps * 0.80 {
                    continue;
                }
                let r_hi = hi.fps / hi.monitor_hz.max(30) as f32;
                let r_lo = lo.fps / lo.monitor_hz.max(30) as f32;
                let (r_max, r_min) = if r_hi >= r_lo {
                    (r_hi, r_lo)
                } else {
                    (r_lo, r_hi)
                };
                if r_min >= r_max * 0.80 {
                    continue;
                }
                if worst.is_none_or(|(_, _, d)| diff > d) {
                    worst = Some((hi, lo, diff));
                }
            }
        }
        if let Some((max_c, min_c, _)) = worst {
            let suggested_cap = if min_c.fps >= 55.0 {
                60
            } else if min_c.fps >= 40.0 {
                45
            } else {
                30
            };
            issues.push(PerfIssue {
                kind: IssueKind::UnevenFps,
                severity: IssueSeverity::Warning,
                title: t!("perf.issue_uneven_title").to_string(),
                detail: t!(
                    "perf.issue_uneven_detail",
                    p1 = max_c.index + 1,
                    n1 = max_c.name,
                    fps1 = format!("{:.0}", max_c.fps),
                    p2 = min_c.index + 1,
                    n2 = min_c.name,
                    fps2 = format!("{:.0}", min_c.fps)
                ),
                fix: Some(PerfFix::LockSharedFps(suggested_cap)),
            });
        }
    }

    // 2. GPU VRAM pressure.
    if system.vram_budget_mib > 0
        && system.vram_used_mib.saturating_mul(100) >= system.vram_budget_mib.saturating_mul(88)
    {
        let pct =
            ((u64::from(system.vram_used_mib) * 100) / u64::from(system.vram_budget_mib)).min(100);
        let fix = if !diag.vram_budget_on {
            Some(PerfFix::EnableVramBudget)
        } else {
            suggested_lower_scale(copies, diag.render_scale, 75).map(PerfFix::SetRenderScale)
        };
        issues.push(PerfIssue {
            kind: IssueKind::HighVram,
            severity: IssueSeverity::Warning,
            title: t!("perf.issue_vram_title", pct = pct),
            detail: t!(
                "perf.issue_vram_detail",
                used = system.vram_used_mib,
                budget = system.vram_budget_mib
            ),
            fix,
        });
    }

    // 3. GPU saturation bottleneck (System GPU >= 95% while at least one copy drops below 85% target).
    if let Some(gpu_pct) = system.gpu_pct
        && gpu_pct >= 95.0
        && let Some(slow) = active_fps().find(|c| c.fps < c.monitor_hz.max(30) as f32 * 0.85)
    {
        let next_scale = suggested_lower_scale(copies, diag.render_scale, 85);
        issues.push(PerfIssue {
            kind: IssueKind::GpuBottleneck,
            severity: IssueSeverity::Warning,
            title: t!("perf.issue_gpu_title", pct = format!("{gpu_pct:.0}")),
            detail: t!(
                "perf.issue_gpu_detail",
                p = slow.index + 1,
                fps = format!("{:.0}", slow.fps),
                hz = slow.monitor_hz
            ),
            fix: next_scale
                .map(PerfFix::SetRenderScale)
                .or(Some(PerfFix::SetHalfRefresh)),
        });
    }

    // 4. Aggregate / System CPU contention.
    let (total_cpu, total_threads) = copies
        .iter()
        .filter(|c| !c.gone)
        .fold((0.0f32, 0u32), |(cpu, thr), c| {
            (cpu + c.cpu_pct, thr + c.threads)
        });
    let cpu_peak = total_cpu.max(system.cpu_pct);
    if total_cpu >= 90.0 || (system.cpu_pct >= 94.0 && active_fps().next().is_some()) {
        let fix = if !diag.cpu_balance_on && copies.len() >= 2 {
            Some(PerfFix::EnableCpuBalance)
        } else {
            Some(PerfFix::SetHalfRefresh)
        };
        issues.push(PerfIssue {
            kind: IssueKind::HighCpu,
            severity: IssueSeverity::Warning,
            title: t!("perf.issue_cpu_title", pct = format!("{cpu_peak:.0}")),
            detail: t!(
                "perf.issue_cpu_detail",
                threads = total_threads,
                cores = system.logical_cores
            ),
            fix,
        });
    }

    // 5. Severe frame-pacing stutter (1% Low drops below 65% of Avg FPS on an active copy).
    if let Some(stut) = active_fps()
        .find(|c| c.fps >= 30.0 && c.fps_1pct_low >= 1.0 && c.fps_1pct_low < c.fps * 0.65)
    {
        let fix = if !diag.priority_boost_on {
            Some(PerfFix::EnablePriorityBoost)
        } else {
            Some(PerfFix::SetHalfRefresh)
        };
        issues.push(PerfIssue {
            kind: IssueKind::FrameStutter,
            severity: IssueSeverity::Info,
            title: t!("perf.issue_stutter_title", p = stut.index + 1),
            detail: t!(
                "perf.issue_stutter_detail",
                fps = format!("{:.0}", stut.fps),
                low = format!("{:.0}", stut.fps_1pct_low)
            ),
            fix,
        });
    }

    // 6. Fallback capture path (Windows DWM thumbnail instead of GPU shared texture).
    let mut dwm_players = String::new();
    for c in copies
        .iter()
        .filter(|c| !c.gone && c.capture == CaptureKind::DwmFallback)
    {
        if !dwm_players.is_empty() {
            dwm_players.push_str(", ");
        }
        let _ = std::fmt::Write::write_fmt(&mut dwm_players, format_args!("P{}", c.index + 1));
    }
    if !dwm_players.is_empty() {
        issues.push(PerfIssue {
            kind: IssueKind::DwmFallback,
            severity: IssueSeverity::Info,
            title: t!("perf.issue_dwm_title", players = dwm_players),
            detail: t!("perf.issue_dwm_detail").to_string(),
            fix: None,
        });
    }

    issues
}

/// Suggests the next lower render scale when GPU or VRAM is saturated. When any active
/// copy renders at high resolution (e.g. 4K or 1440p) above the handheld pixel budget,
/// recommends `auto_low_power_render_scale_for` directly; otherwise steps down through
/// `[85, 75, 67, 50, 40, 33]`.
pub(crate) fn suggested_lower_scale(
    copies: &[CopyPerf],
    current_scale: u8,
    first_step: u8,
) -> Option<u8> {
    let cur = if current_scale == 0
        || current_scale == peerparty_protocol::session::RENDER_SCALE_AUTO
    {
        copies
            .iter()
            .filter(|c| !c.gone && c.render_scale >= peerparty_protocol::session::MIN_RENDER_SCALE)
            .map(|c| c.render_scale)
            .max()
            .unwrap_or(100)
    } else {
        current_scale
    };
    if cur <= peerparty_protocol::session::MIN_RENDER_SCALE {
        return None;
    }
    let live_count = copies.iter().filter(|c| !c.gone).count().max(1);
    if let Some((w, h)) = copies
        .iter()
        .filter(|c| !c.gone && c.viewport.0 > 0 && c.viewport.1 > 0)
        .map(|c| {
            let s = if c.render_scale >= peerparty_protocol::session::MIN_RENDER_SCALE
                && c.render_scale < 100
            {
                u32::from(c.render_scale)
            } else {
                100
            };
            (
                c.viewport.0.saturating_mul(100) / s,
                c.viewport.1.saturating_mul(100) / s,
            )
        })
        .max_by_key(|&(w, h)| u64::from(w) * u64::from(h))
        && u64::from(w) * u64::from(h) >= 3_000_000
    {
        let auto = peerparty_protocol::session::auto_low_power_render_scale_for(w, h, live_count);
        if auto < cur {
            return Some(auto);
        }
    }
    [
        85u8,
        75,
        67,
        60,
        50,
        40,
        peerparty_protocol::session::MIN_RENDER_SCALE,
    ]
    .into_iter()
    .find(|&s| s <= first_step && s < cur)
}
