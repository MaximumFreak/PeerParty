//! Backend-agnostic compositor frame-planning, partial-pass, clear-skip, upscaling,
//! and VSync/fence pacing decisions shared across the D3D11 and Vulkan backends.

use std::time::Duration;

use peerparty_protocol::session::PaneRect;

use crate::geometry::panes_cover_viewport;

/// Default Contrast Adaptive Sharpening (CAS) strength when a pane is upscaled and
/// sharp upscaling is enabled.
pub const CAS_STRENGTH: f32 = 0.6;

/// Returns the CAS sharpening strength (`0.0` or [`CAS_STRENGTH`]) for a pane with source
/// UV crop `uv`, source texture dimensions `src_size`, destination pixel rect `dest`,
/// `sharpen_on` toggle, and quarter-turn `rotation`. Activates only when enabled AND
/// strictly upscaling (`dest > effective source`).
pub fn cas_strength_for_pane(
    uv: [f32; 4],
    src_size: (u32, u32),
    dest: PaneRect,
    sharpen_on: bool,
    rotation: u8,
) -> f32 {
    if !sharpen_on || src_size.0 == 0 || src_size.1 == 0 {
        return 0.0;
    }
    let rot = rotation & 3;
    let uv_w = (uv[2] - uv[0]).abs();
    let uv_h = (uv[3] - uv[1]).abs();
    let eff_w = (src_size.0 as f32 * uv_w).round() as u32;
    let eff_h = (src_size.1 as f32 * uv_h).round() as u32;
    let (cmp_w, cmp_h) = if rot % 2 == 1 {
        (eff_h, eff_w)
    } else {
        (eff_w, eff_h)
    };
    if dest.width > cmp_w || dest.height > cmp_h {
        CAS_STRENGTH
    } else {
        0.0
    }
}

/// Returns `true` when the compositor can safely skip clearing the render target before
/// drawing opaque panes: only on an opaque target (`opaque_target == true`), with no
/// underlay layer, no active zoom-out stage transform, and opaque drawn panes covering
/// every pixel of `size`.
pub fn should_skip_clear(
    opaque_target: bool,
    has_underlay: bool,
    has_stage: bool,
    rects: impl IntoIterator<Item = PaneRect>,
    size: (u32, u32),
) -> bool {
    opaque_target && !has_underlay && !has_stage && panes_cover_viewport(rects, size)
}

/// Per-pane visual and content identity recorded on a swapchain target image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneSnapshot {
    pub pane_index: usize,
    pub dest: PaneRect,
    pub uv_bits: [u32; 4],
    pub z: u8,
    pub rotation: u8,
    pub sharpen: bool,
    pub source_key: u64,
    pub content_seq: u64,
    pub src_size: (u32, u32),
    pub shader_mode: u32,
    pub y_flip: bool,
}

impl PaneSnapshot {
    pub fn same_geometry_and_style(&self, other: &Self) -> bool {
        self.pane_index == other.pane_index
            && self.dest == other.dest
            && self.uv_bits == other.uv_bits
            && self.z == other.z
            && self.rotation == other.rotation
            && self.sharpen == other.sharpen
            && self.src_size == other.src_size
            && self.shader_mode == other.shader_mode
            && self.y_flip == other.y_flip
    }

    pub fn same_content(&self, other: &Self) -> bool {
        self.source_key == other.source_key && self.content_seq == other.content_seq
    }
}

/// Last composited state preserved on a swapchain target image.
#[derive(Clone, Debug, Default)]
pub struct TargetHistory {
    pub panes: Vec<PaneSnapshot>,
    pub had_overlay: bool,
    pub final_layout: u32,
}

/// Target-level parameters for [`plan_partial_composite`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartialCompositeInput {
    pub has_overlay: bool,
    pub caller_layout: u32,
    pub final_layout: u32,
    pub preserved_layout: u32,
    pub size: (u32, u32),
}

/// Render-pass strategy for compositing the current frame onto a target image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartialPlan {
    /// Full redraw required (`clear` or `dont_care` pass).
    Full,
    /// Target already holds all current panes unchanged in the preserved layout; skip the pass.
    SkipPass,
    /// Preserve clean panes via a load pass with tight `dirty_area` (`[x, y, w, h]`),
    /// drawing only panes flagged `true` in `dirty_flags`.
    Partial { dirty_area: [u32; 4] },
}

/// Returns whether pane at z-sorted index `pane_order_idx` must be sampled/drawn under `plan`.
pub fn should_use_pane_in_pass(
    plan: PartialPlan,
    dirty_flags: &[bool],
    pane_order_idx: usize,
) -> bool {
    match plan {
        PartialPlan::Full => true,
        PartialPlan::SkipPass => false,
        PartialPlan::Partial { .. } => dirty_flags.get(pane_order_idx).copied().unwrap_or(true),
    }
}

fn rects_overlap(a: PaneRect, b: PaneRect) -> bool {
    let a_x1 = i64::from(a.x) + i64::from(a.width);
    let a_y1 = i64::from(a.y) + i64::from(a.height);
    let b_x1 = i64::from(b.x) + i64::from(b.width);
    let b_y1 = i64::from(b.y) + i64::from(b.height);
    i64::from(a.x) < b_x1 && i64::from(b.x) < a_x1 && i64::from(a.y) < b_y1 && i64::from(b.y) < a_y1
}

fn clamp_dirty_bounds(
    panes: &[PaneSnapshot],
    dirty_flags: &[bool],
    size: (u32, u32),
) -> Option<[u32; 4]> {
    let max_x = i64::from(size.0);
    let max_y = i64::from(size.1);
    let mut x0 = max_x;
    let mut y0 = max_y;
    let mut x1 = 0i64;
    let mut y1 = 0i64;
    for (p, &dirty) in panes.iter().zip(dirty_flags.iter()) {
        if !dirty {
            continue;
        }
        let px0 = i64::from(p.dest.x).clamp(0, max_x);
        let py0 = i64::from(p.dest.y).clamp(0, max_y);
        let px1 = (i64::from(p.dest.x) + i64::from(p.dest.width)).clamp(0, max_x);
        let py1 = (i64::from(p.dest.y) + i64::from(p.dest.height)).clamp(0, max_y);
        if px1 > px0 && py1 > py0 {
            x0 = x0.min(px0);
            y0 = y0.min(py0);
            x1 = x1.max(px1);
            y1 = y1.max(py1);
        }
    }
    if x1 > x0 && y1 > y0 {
        Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
    } else {
        None
    }
}

/// Decides whether `target` can preserve clean panes via a load pass (or skip the
/// render pass altogether) instead of re-sampling every pane.
pub fn plan_partial_composite(
    prev: Option<&TargetHistory>,
    current: &[PaneSnapshot],
    input: PartialCompositeInput,
    dirty_flags: &mut Vec<bool>,
) -> PartialPlan {
    dirty_flags.clear();
    dirty_flags.resize(current.len(), true);
    if input.caller_layout != input.preserved_layout
        || input.final_layout != input.preserved_layout
        || input.has_overlay
    {
        return PartialPlan::Full;
    }
    let Some(h) = prev else {
        return PartialPlan::Full;
    };
    if h.had_overlay
        || h.final_layout != input.preserved_layout
        || current.is_empty()
        || h.panes.len() != current.len()
    {
        return PartialPlan::Full;
    }
    for (cur, old) in current.iter().zip(h.panes.iter()) {
        if !cur.same_geometry_and_style(old) {
            return PartialPlan::Full;
        }
    }
    for (k, (cur, old)) in current.iter().zip(h.panes.iter()).enumerate() {
        dirty_flags[k] = !cur.same_content(old);
    }
    // If a lower-z pane is dirty and a higher-z pane overlaps it, redraw the higher-z
    // pane on top so z-order stays intact.
    for a in 0..current.len() {
        if !dirty_flags[a] {
            continue;
        }
        for b in (a + 1)..current.len() {
            if !dirty_flags[b] && rects_overlap(current[a].dest, current[b].dest) {
                dirty_flags[b] = true;
            }
        }
    }
    let dirty_count = dirty_flags.iter().filter(|&&d| d).count();
    if dirty_count == 0 {
        return PartialPlan::SkipPass;
    }
    if dirty_count == current.len() {
        return PartialPlan::Full;
    }
    match clamp_dirty_bounds(current, dirty_flags, input.size) {
        Some(dirty_area) => PartialPlan::Partial { dirty_area },
        None => PartialPlan::SkipPass,
    }
}

/// Chooses the swap-chain render size. Composition swap chains are independent of the
/// native window client rect, so a positive `size_override` takes precedence over
/// `client`; non-composition swap chains always track `client`.
pub fn resolve_target_size(
    composition: bool,
    client: (u32, u32),
    size_override: Option<(u32, u32)>,
) -> (u32, u32) {
    if composition
        && let Some((ow, oh)) = size_override
        && ow > 0
        && oh > 0
    {
        (ow, oh)
    } else {
        client
    }
}

/// Keeps composition whenever transparency is needed (GDI labels or DWM thumbnail
/// fallback), HDR scRGB is active (avoiding FP16 HWND MPO quirks), or unsynced tearing
/// was requested without tearing support. When all visible panes are GPU-drawn on SDR,
/// uses an opaque flip-model swap chain for both VSync (Independent Flip) and tearing.
pub fn want_composition(
    need_transparency: bool,
    sync_interval: u32,
    allow_tearing: bool,
    hdr: bool,
) -> bool {
    need_transparency || hdr || (sync_interval == 0 && !allow_tearing)
}

/// Maximum time to wait after a VBlank wakeup for active synced panes to finish rendering
/// before compositing the next VSync frame. Leaves a small headroom margin (`0.8..=2.5 ms`,
/// at most 1/4 of the refresh period) so the GPU blit pass still lands cleanly before the
/// upcoming VBlank.
pub fn late_latch_window(refresh_hz: u32, sync_interval: u32) -> Duration {
    let hz = u64::from(refresh_hz.clamp(24, 500));
    let div = u64::from(sync_interval.clamp(1, 4));
    let period_us = (1_000_000 * div) / hz;
    let margin_us = (period_us / 4).clamp(800, 2_500);
    Duration::from_micros(period_us.saturating_sub(margin_us).max(1_000))
}

/// Action to take during an active VBlank late-latch window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LateLatchAction {
    /// Still before the deadline with pending expected panes: keep waiting.
    Wait,
    /// Deadline arrived with no new frame or dirty state: skip redundant present and clear `vblank_at`.
    SkipIdle,
    /// Ready to composite and present now.
    Present,
}

/// Evaluates whether a late-latch VSync cycle should keep waiting, skip an idle present,
/// or composite and present immediately.
pub fn decide_late_latch(
    dirty: bool,
    fresh: bool,
    all_expected: bool,
    past_deadline: bool,
) -> LateLatchAction {
    if !dirty && !past_deadline && !(fresh && all_expected) {
        LateLatchAction::Wait
    } else if !dirty && !fresh {
        LateLatchAction::SkipIdle
    } else {
        LateLatchAction::Present
    }
}

/// Returns `true` when post-present pacing should be deferred until the upcoming VBlank
/// waitable signals so synced games sample input at VBlank and land in the same refresh.
pub fn should_defer_pace(late_latch: bool, present_ok_not_occluded: bool, instant: bool) -> bool {
    late_latch && present_ok_not_occluded && !instant
}

/// Returns the maximum `content` fence value acceptable for a shared-texture pane given
/// the GPU's completed value `done`, the pane's previous submitted fence, its stall
/// cooldown, whether an unshown CPU-completed frame is already ready, and the ring's
/// newest `published` fence value.
///
/// Returns `done + 1` (enabling GPU-to-GPU fence pipelining for at most 1 in-flight frame)
/// only when the surface set has already completed at least one frame (`done > 0`), no
/// previous compositor GPU wait is still pending, the pane is not in stall cooldown, no
/// unshown CPU-completed frame is waiting, and the producer is not backed up with 2+
/// uncompleted frames.
pub fn pipelined_fence_limit(
    allow_pipeline: bool,
    done: u64,
    last_submitted_fence: u64,
    stall_cooldown: u8,
    has_fresh_completed: bool,
    published_ready: Option<u64>,
) -> u64 {
    if !allow_pipeline
        || done == 0
        || last_submitted_fence > done
        || stall_cooldown > 0
        || has_fresh_completed
    {
        return done;
    }
    match published_ready {
        Some(r) if r > done && r <= done.saturating_add(1) => done.saturating_add(1),
        _ => done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESERVED: u32 = 1_000_001_002;
    const UNDEFINED: u32 = 0;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PaneRect {
        PaneRect {
            x,
            y,
            width,
            height,
        }
    }

    fn snap(pane_index: usize, dest: PaneRect, z: u8, seq: u64) -> PaneSnapshot {
        PaneSnapshot {
            pane_index,
            dest,
            uv_bits: [
                0.0f32.to_bits(),
                0.0f32.to_bits(),
                1.0f32.to_bits(),
                1.0f32.to_bits(),
            ],
            z,
            rotation: 0,
            sharpen: false,
            source_key: 0x1000 + pane_index as u64,
            content_seq: seq,
            src_size: (960, 1080),
            shader_mode: 0,
            y_flip: false,
        }
    }

    fn input(has_overlay: bool, caller_layout: u32, final_layout: u32) -> PartialCompositeInput {
        PartialCompositeInput {
            has_overlay,
            caller_layout,
            final_layout,
            preserved_layout: PRESERVED,
            size: (1920, 1080),
        }
    }

    #[test]
    fn cas_strength_respects_toggle_upscaling_uv_and_rotation() {
        let full = [0.0, 0.0, 1.0, 1.0];
        let dest = rect(0, 0, 1920, 1080);
        assert_eq!(
            cas_strength_for_pane(full, (1280, 720), dest, true, 0),
            CAS_STRENGTH
        );
        assert_eq!(
            cas_strength_for_pane(full, (1280, 720), dest, false, 0),
            0.0
        );
        assert_eq!(
            cas_strength_for_pane(full, (1920, 1080), dest, true, 0),
            0.0
        );
        assert_eq!(cas_strength_for_pane(full, (0, 720), dest, true, 0), 0.0);
        // Cropped UV shrinks effective source from 1920x1080 to 960x1080 -> upscaling active.
        assert_eq!(
            cas_strength_for_pane([0.25, 0.0, 0.75, 1.0], (1920, 1080), dest, true, 0),
            CAS_STRENGTH
        );
        // 90° rotation swaps source axes: 1080x1920 rotated fills 1920x1080 1:1 (no sharpen).
        assert_eq!(
            cas_strength_for_pane(full, (1080, 1920), dest, true, 1),
            0.0
        );
        assert_eq!(
            cas_strength_for_pane(full, (540, 960), dest, true, 3),
            CAS_STRENGTH
        );
    }

    #[test]
    fn should_skip_clear_checks_opaque_underlay_stage_and_coverage() {
        let full = [rect(0, 0, 960, 1080), rect(960, 0, 960, 1080)];
        let partial = [rect(0, 0, 960, 1080)];

        assert!(should_skip_clear(true, false, false, full, (1920, 1080)));
        assert!(!should_skip_clear(false, false, false, full, (1920, 1080)));
        assert!(!should_skip_clear(true, true, false, full, (1920, 1080)));
        assert!(!should_skip_clear(true, false, true, full, (1920, 1080)));
        assert!(!should_skip_clear(
            true,
            false,
            false,
            partial,
            (1920, 1080)
        ));
        assert!(!should_skip_clear(true, false, false, full, (0, 1080)));
    }

    #[test]
    fn plan_partial_composite_covers_skip_partial_overlap_and_full_fallbacks() {
        let p0 = snap(0, rect(0, 0, 960, 1080), 0, 10);
        let p1 = snap(1, rect(960, 0, 960, 1080), 0, 20);
        let prev = TargetHistory {
            panes: vec![p0.clone(), p1.clone()],
            had_overlay: false,
            final_layout: PRESERVED,
        };
        let mut flags = Vec::new();

        // Identical frames -> SkipPass
        assert_eq!(
            plan_partial_composite(
                Some(&prev),
                &[p0.clone(), p1.clone()],
                input(false, PRESERVED, PRESERVED),
                &mut flags
            ),
            PartialPlan::SkipPass
        );
        assert_eq!(flags, vec![false, false]);

        // Only right pane updated -> tight partial rect
        let p1_new = snap(1, rect(960, 0, 960, 1080), 0, 21);
        assert_eq!(
            plan_partial_composite(
                Some(&prev),
                &[p0.clone(), p1_new.clone()],
                input(false, PRESERVED, PRESERVED),
                &mut flags
            ),
            PartialPlan::Partial {
                dirty_area: [960, 0, 960, 1080]
            }
        );
        assert_eq!(flags, vec![false, true]);
        assert!(!should_use_pane_in_pass(
            PartialPlan::Partial {
                dirty_area: [960, 0, 960, 1080]
            },
            &flags,
            0
        ));
        assert!(should_use_pane_in_pass(
            PartialPlan::Partial {
                dirty_area: [960, 0, 960, 1080]
            },
            &flags,
            1
        ));

        // Both panes updated -> Full
        let p0_new = snap(0, rect(0, 0, 960, 1080), 0, 11);
        assert_eq!(
            plan_partial_composite(
                Some(&prev),
                &[p0_new, p1_new],
                input(false, PRESERVED, PRESERVED),
                &mut flags
            ),
            PartialPlan::Full
        );

        // Missing history, overlay, or unpreserved layout -> Full
        assert_eq!(
            plan_partial_composite(
                None,
                &[p0.clone(), p1.clone()],
                input(false, PRESERVED, PRESERVED),
                &mut flags
            ),
            PartialPlan::Full
        );
        assert_eq!(
            plan_partial_composite(
                Some(&prev),
                &[p0.clone(), p1.clone()],
                input(true, PRESERVED, PRESERVED),
                &mut flags
            ),
            PartialPlan::Full
        );
        assert_eq!(
            plan_partial_composite(
                Some(&prev),
                &[p0.clone(), p1.clone()],
                input(false, UNDEFINED, PRESERVED),
                &mut flags
            ),
            PartialPlan::Full
        );

        // Lower-z dirty pane overlapping higher-z clean pane marks higher-z pane dirty too
        let bg = snap(0, rect(0, 0, 1200, 1080), 0, 1);
        let pip = snap(1, rect(1000, 100, 400, 300), 1, 2);
        let side = snap(2, rect(1400, 0, 520, 1080), 0, 3);
        let prev_overlap = TargetHistory {
            panes: vec![bg.clone(), pip.clone(), side.clone()],
            had_overlay: false,
            final_layout: PRESERVED,
        };
        let bg_new = snap(0, rect(0, 0, 1200, 1080), 0, 2);
        let plan = plan_partial_composite(
            Some(&prev_overlap),
            &[bg_new, pip, side],
            input(false, PRESERVED, PRESERVED),
            &mut flags,
        );
        assert_eq!(
            plan,
            PartialPlan::Partial {
                dirty_area: [0, 0, 1400, 1080]
            }
        );
        assert_eq!(flags, vec![true, true, false]);
    }

    #[test]
    fn late_latch_window_and_decision_matrix() {
        let w60 = late_latch_window(60, 1);
        let w120 = late_latch_window(120, 1);
        let w240 = late_latch_window(240, 1);
        let w60_half = late_latch_window(60, 2);
        assert!(w60 > w120 && w120 > w240);
        assert!(w60_half > w60);
        assert!(late_latch_window(1000, 1) >= Duration::from_micros(1_000));

        assert_eq!(
            decide_late_latch(false, false, false, false),
            LateLatchAction::Wait
        );
        assert_eq!(
            decide_late_latch(false, true, false, false),
            LateLatchAction::Wait
        );
        assert_eq!(
            decide_late_latch(false, true, true, false),
            LateLatchAction::Present
        );
        assert_eq!(
            decide_late_latch(true, false, false, false),
            LateLatchAction::Present
        );
        assert_eq!(
            decide_late_latch(false, false, false, true),
            LateLatchAction::SkipIdle
        );
        assert_eq!(
            decide_late_latch(false, true, false, true),
            LateLatchAction::Present
        );
        assert_eq!(
            decide_late_latch(true, false, false, true),
            LateLatchAction::Present
        );

        assert!(should_defer_pace(true, true, false));
        assert!(!should_defer_pace(false, true, false));
        assert!(!should_defer_pace(true, false, false));
        assert!(!should_defer_pace(true, true, true));
    }

    #[test]
    fn pipelined_fence_limit_enforces_depth_and_cooldown_guards() {
        assert_eq!(pipelined_fence_limit(true, 1, 1, 0, false, Some(2)), 2);
        assert_eq!(pipelined_fence_limit(true, 0, 0, 0, false, Some(1)), 0);
        assert_eq!(pipelined_fence_limit(false, 1, 1, 0, false, Some(2)), 1);
        assert_eq!(pipelined_fence_limit(true, 1, 2, 0, false, Some(3)), 1);
        assert_eq!(pipelined_fence_limit(true, 5, 5, 1, false, Some(6)), 5);
        assert_eq!(pipelined_fence_limit(true, 2, 1, 0, true, Some(3)), 2);
        assert_eq!(pipelined_fence_limit(true, 1, 1, 0, false, Some(3)), 1);
        assert_eq!(pipelined_fence_limit(true, 4, 4, 0, false, Some(4)), 4);
        assert_eq!(pipelined_fence_limit(true, 4, 4, 0, false, None), 4);
    }

    #[test]
    fn target_size_and_composition_selection() {
        assert_eq!(
            resolve_target_size(true, (1280, 720), Some((3440, 1440))),
            (3440, 1440)
        );
        assert_eq!(resolve_target_size(true, (1280, 720), None), (1280, 720));
        assert_eq!(
            resolve_target_size(true, (1280, 720), Some((0, 1440))),
            (1280, 720)
        );
        assert_eq!(
            resolve_target_size(false, (1280, 720), Some((3440, 1440))),
            (1280, 720)
        );

        assert!(want_composition(true, 1, true, false));
        assert!(want_composition(false, 1, true, true));
        assert!(want_composition(false, 0, false, false));
        assert!(!want_composition(false, 1, true, false));
        assert!(!want_composition(false, 0, true, false));
    }
}
