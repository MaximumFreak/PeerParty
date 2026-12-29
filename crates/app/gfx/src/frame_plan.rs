//! Backend-agnostic compositor frame-planning, partial-pass, clear-skip, upscaling,
//! and VSync/fence pacing decisions shared across the D3D11 and Vulkan backends.

use std::time::{Duration, Instant};

use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB};
use peerparty_protocol::session::PaneRect;

use crate::geometry::panes_cover_viewport;

/// Reference white in nits used when tone-mapping HDR frames onto an SDR display
/// (ITU-R BT.2408), shared across the D3D11 HLSL shader, Vulkan SPIR-V shader, and CPU tonemapper.
pub const HDR_WHITE_NITS: f32 = 203.0;

/// Default Contrast Adaptive Sharpening (CAS) strength when a pane is upscaled and
/// sharp upscaling is enabled.
pub const CAS_STRENGTH: f32 = 0.6;

/// Classifies a DXGI surface `(format, color_space)` into the compositor shader's input
/// encoding mode:
/// - `0`: sRGB-encoded SDR
/// - `1`: linear scRGB float (`DXGI_FORMAT_R16G16B16A16_FLOAT` / `COLOR_SPACE_SCRGB`)
/// - `2`: HDR10 PQ BT.2020 (`COLOR_SPACE_HDR10`)
/// - `3`: hardware-decoded linear SDR (only when `hw_srgb_decode` is `true`, e.g. D3D11 `_SRGB` SRV)
pub fn input_encoding(format: u32, color_space: u32, hw_srgb_decode: bool) -> u32 {
    match (format, color_space) {
        (_, COLOR_SPACE_HDR10) => 2,
        (9 | 10, _) | (_, COLOR_SPACE_SCRGB) => 1,
        (29 | 91 | 93, _) if hw_srgb_decode => 3,
        _ => 0,
    }
}

/// Returns `[1.0 / src_w, 1.0 / src_h]` (or `0.0` for zero axes) for CAS texel stepping.
pub fn texel_step(src_size: (u32, u32)) -> [f32; 2] {
    [
        if src_size.0 > 0 {
            1.0 / src_size.0 as f32
        } else {
            0.0
        },
        if src_size.1 > 0 {
            1.0 / src_size.1 as f32
        } else {
            0.0
        },
    ]
}

/// Converts a pixel destination `rect` inside `target_size` into top-left-origin Vulkan
/// NDC bounds `[x0, y0, x1, y1]` in `-1.0..=1.0`.
pub fn pane_dest_ndc(rect: PaneRect, target_size: (u32, u32)) -> [f32; 4] {
    if target_size.0 == 0 || target_size.1 == 0 {
        return [-1.0, -1.0, -1.0, -1.0];
    }
    let inv_w = 2.0 / target_size.0 as f32;
    let inv_h = 2.0 / target_size.1 as f32;
    [
        rect.x as f32 * inv_w - 1.0,
        rect.y as f32 * inv_h - 1.0,
        (rect.x + rect.width as i32) as f32 * inv_w - 1.0,
        (rect.y + rect.height as i32) as f32 * inv_h - 1.0,
    ]
}

/// Computes `(dest_ndc, uv_rect)` where `uv_rect` is `[u0, v0, du, dv]` clamped to `0..=1`.
///
/// When `y_flip` is `true` (bottom-up OpenGL DMA-BUF surface), vertically mirrors the
/// sampled source image by remapping `uv_rect` to `[u0, 1 - v1, du, dv]` (keeping
/// `du >= 0` and `dv >= 0` so CAS neighbor clamping stays valid) and swapping the
/// destination NDC axis corresponding to source Y.
pub fn pane_quad_rects(
    dest_ndc: [f32; 4],
    uv: [f32; 4],
    rotation: u8,
    y_flip: bool,
) -> ([f32; 4], [f32; 4]) {
    let u0 = uv[0].clamp(0.0, 1.0);
    let v0 = uv[1].clamp(0.0, 1.0);
    let u1 = uv[2].clamp(0.0, 1.0);
    let v1 = uv[3].clamp(0.0, 1.0);
    let du = (u1 - u0).clamp(0.0, 1.0);
    let dv = (v1 - v0).clamp(0.0, 1.0);
    if !y_flip {
        return (dest_ndc, [u0, v0, du, dv]);
    }
    let uv_rect = [u0, (1.0 - v1).clamp(0.0, 1.0), du, dv];
    let flipped_ndc = if (rotation & 3) % 2 == 1 {
        [dest_ndc[2], dest_ndc[1], dest_ndc[0], dest_ndc[3]]
    } else {
        [dest_ndc[0], dest_ndc[3], dest_ndc[2], dest_ndc[1]]
    };
    (flipped_ndc, uv_rect)
}

/// Sorts pane draw entries by ascending `(z, original_index)` so higher Z draws on top
/// with deterministic tie-breaking across both D3D11 and Vulkan compositors.
pub fn sort_pane_order<T>(items: &mut [T], key: impl FnMut(&T) -> (u8, usize)) {
    items.sort_by_key(key);
}

/// Packs an optional positive `(width, height)` render-size override into a single `u64`
/// (`0` = none) for lock-free atomic sharing between UI and render threads.
pub fn pack_size_override(size: Option<(u32, u32)>) -> u64 {
    match size {
        Some((w, h)) if w > 0 && h > 0 => (u64::from(w) << 32) | u64::from(h),
        _ => 0,
    }
}

/// Unpacks a packed render-size override (`0` or zero-axis -> `None`).
pub fn unpack_size_override(packed: u64) -> Option<(u32, u32)> {
    let w = (packed >> 32) as u32;
    let h = packed as u32;
    (w > 0 && h > 0).then_some((w, h))
}

/// Interval between periodic frame-presentation cadence log summaries.
pub const CADENCE_REPORT_INTERVAL: Duration = Duration::from_secs(30);

/// Tracks how a pane's frames were presented over [`CADENCE_REPORT_INTERVAL`]: an even
/// pane shows each frame once; repeated or skipped sequence numbers surface stutter.
#[derive(Default, Debug)]
pub struct PresentationCadence {
    /// Start of the current reporting window.
    pub since: Option<Instant>,
    /// The 24-bit sequence number last drawn.
    pub last: Option<u32>,
    /// Distinct new frames shown in this window.
    pub new: u32,
    /// Presents that repeated the previous sequence number.
    pub again: u32,
    /// Skipped sequence numbers observed between consecutive new frames.
    pub missed: u32,
    /// Total compositor presents recorded in this window.
    pub presents: u32,
}

impl PresentationCadence {
    /// Records one compositor present with frame sequence `seq` (`None` when showing an
    /// older surface set that should not be counted against the new ring's cadence).
    pub fn presented(&mut self, seq: Option<u32>) {
        self.presents += 1;
        let Some(seq) = seq else { return };
        match self.last {
            Some(l) if l == seq => self.again += 1,
            Some(l) => {
                self.new += 1;
                // Sequence numbers are 24 bits (`frame_ring::pack`); a jump of more than
                // a few seconds' frames is a ring set up again, not frames missed.
                let gap = seq.wrapping_sub(l) & 0xff_ffff;
                if gap <= 1000 {
                    self.missed += gap - 1;
                }
            }
            None => self.new += 1,
        }
        self.last = Some(seq);
    }

    /// Formats and resets the cadence summary once [`CADENCE_REPORT_INTERVAL`] has elapsed.
    pub fn report(&mut self, now: Instant) -> Option<String> {
        let since = *self.since.get_or_insert(now);
        let secs = now.duration_since(since).as_secs_f32();
        if secs < CADENCE_REPORT_INTERVAL.as_secs_f32() {
            return None;
        }
        let line = format!(
            "{} new frames shown ({:.0} a second), {} shown again while it had none newer, {} it made never shown; the window drew {:.0} a second",
            self.new,
            self.new as f32 / secs,
            self.again,
            self.missed,
            self.presents as f32 / secs
        );
        *self = Self {
            since: Some(now),
            last: self.last,
            ..Self::default()
        };
        Some(line)
    }
}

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
    /// Index of the pane within the session.
    pub pane_index: usize,
    /// Destination pixel rectangle on the target image.
    pub dest: PaneRect,
    /// Bitwise representation of source UV bounds `[u0, v0, u1, v1]`.
    pub uv_bits: [u32; 4],
    /// Pane z-order layer.
    pub z: u8,
    /// Clockwise 90-degree rotation count (`0..=3`).
    pub rotation: u8,
    /// Whether CAS sharpening was active for this pane.
    pub sharpen: bool,
    /// Identity key for the pane's current source surface.
    pub source_key: u64,
    /// Content sequence number for the drawn frame.
    pub content_seq: u64,
    /// Source texture dimensions `(width, height)`.
    pub src_size: (u32, u32),
    /// Shader input encoding mode.
    pub shader_mode: u32,
    /// Whether the source was sampled vertically flipped.
    pub y_flip: bool,
}

impl PaneSnapshot {
    /// Returns true when layout, UV crop, rotation, sharpening, and shader settings match.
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

    /// Returns true when the underlying source surface and frame sequence match.
    pub fn same_content(&self, other: &Self) -> bool {
        self.source_key == other.source_key && self.content_seq == other.content_seq
    }
}

/// Last composited state preserved on a swapchain target image.
#[derive(Clone, Debug, Default)]
pub struct TargetHistory {
    /// Pane snapshots drawn on the previous pass.
    pub panes: Vec<PaneSnapshot>,
    /// Whether an overlay layer was composited on top.
    pub had_overlay: bool,
    /// Image layout left behind after the previous pass.
    pub final_layout: u32,
}

/// Target-level parameters for [`plan_partial_composite`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartialCompositeInput {
    /// Whether an overlay layer will be drawn this frame.
    pub has_overlay: bool,
    /// Image layout held on entry to the pass.
    pub caller_layout: u32,
    /// Image layout expected after the pass.
    pub final_layout: u32,
    /// Image layout required to preserve previous contents.
    pub preserved_layout: u32,
    /// Target image dimensions `(width, height)`.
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
    Partial {
        /// Bounding rectangle `[x, y, width, height]` of dirty panes.
        dirty_area: [u32; 4],
    },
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
        if let Some(flag) = dirty_flags.get_mut(k) {
            *flag = !cur.same_content(old);
        }
    }
    // If a lower-z pane is dirty and a higher-z pane overlaps it, redraw the higher-z
    // pane on top so z-order stays intact.
    for a in 0..current.len() {
        if dirty_flags.get(a) != Some(&true) {
            continue;
        }
        let Some(cur_a) = current.get(a) else {
            continue;
        };
        for b in (a + 1)..current.len() {
            if dirty_flags.get(b) == Some(&false)
                && let Some(cur_b) = current.get(b)
                && rects_overlap(cur_a.dest, cur_b.dest)
                && let Some(flag) = dirty_flags.get_mut(b)
            {
                *flag = true;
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

    #[test]
    fn input_encoding_texel_step_and_ndc_conformance() {
        // Shared SDR / scRGB / HDR10 classification across D3D11 (hw_srgb_decode=true) & Vulkan (false).
        assert_eq!(input_encoding(87, 0, true), 0);
        assert_eq!(input_encoding(87, 0, false), 0);
        assert_eq!(input_encoding(91, 0, true), 3);
        assert_eq!(input_encoding(91, 0, false), 0);
        assert_eq!(input_encoding(29, 0, true), 3);
        assert_eq!(input_encoding(10, 0, true), 1);
        assert_eq!(input_encoding(10, 0, false), 1);
        assert_eq!(input_encoding(24, COLOR_SPACE_HDR10, true), 2);
        assert_eq!(input_encoding(24, COLOR_SPACE_HDR10, false), 2);
        assert_eq!(input_encoding(24, 0, false), 0);
        assert_eq!(input_encoding(87, COLOR_SPACE_SCRGB, false), 1);

        assert_eq!(texel_step((1920, 1080)), [1.0 / 1920.0, 1.0 / 1080.0]);
        assert_eq!(texel_step((0, 1080)), [0.0, 1.0 / 1080.0]);
        assert_eq!(texel_step((1920, 0)), [1.0 / 1920.0, 0.0]);

        // Fullscreen rect -> [-1, -1, 1, 1]; right-half -> [0, -1, 1, 1].
        assert_eq!(
            pane_dest_ndc(rect(0, 0, 1920, 1080), (1920, 1080)),
            [-1.0, -1.0, 1.0, 1.0]
        );
        assert_eq!(
            pane_dest_ndc(rect(960, 0, 960, 1080), (1920, 1080)),
            [0.0, -1.0, 1.0, 1.0]
        );
        assert_eq!(
            pane_dest_ndc(rect(0, 0, 100, 100), (0, 1080)),
            [-1.0, -1.0, -1.0, -1.0]
        );

        // Y-flip swaps Y for 0/180° and X for 90/270°, while keeping du/dv non-negative.
        let (ndc_0, uv_0) = pane_quad_rects([-1.0, -1.0, 0.0, 1.0], [0.1, 0.2, 0.9, 0.8], 0, true);
        assert_eq!(ndc_0, [-1.0, 1.0, 0.0, -1.0]);
        assert!((uv_0[0] - 0.1).abs() < 1e-6 && (uv_0[1] - 0.2).abs() < 1e-6);
        assert!((uv_0[2] - 0.8).abs() < 1e-6 && (uv_0[3] - 0.6).abs() < 1e-6);

        let (ndc_90, _) = pane_quad_rects([-1.0, -1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], 1, true);
        assert_eq!(ndc_90, [0.0, -1.0, -1.0, 1.0]);
    }

    #[test]
    fn size_override_packing_z_order_and_cadence_invariants() {
        assert_eq!(pack_size_override(None), 0);
        assert_eq!(pack_size_override(Some((0, 1080))), 0);
        assert_eq!(pack_size_override(Some((1920, 0))), 0);
        assert_eq!(unpack_size_override(0), None);
        let packed = pack_size_override(Some((3440, 1440)));
        assert_eq!(unpack_size_override(packed), Some((3440, 1440)));

        // Z-order sorting breaks ties by original index.
        let mut order = [(1u8, 0usize), (0, 1), (1, 2), (0, 3)];
        sort_pane_order(&mut order, |&item| item);
        assert_eq!(order, [(0, 1), (0, 3), (1, 0), (1, 2)]);

        // Presentation cadence tracks new/again/missed frames, 24-bit wraparound, and resets.
        let mut cadence = PresentationCadence::default();
        let t0 = Instant::now();
        assert!(cadence.report(t0).is_none());
        cadence.presented(Some(0xff_fffe));
        cadence.presented(Some(0xff_fffe)); // again
        cadence.presented(Some(0xff_ffff)); // +1
        cadence.presented(Some(1)); // wrapped +2 -> 1 missed (seq 0)
        cadence.presented(Some(5000)); // >1000 jump -> ring reset, not counted as missed
        cadence.presented(None); // older set, increments presents only
        assert_eq!(cadence.new, 4);
        assert_eq!(cadence.again, 1);
        assert_eq!(cadence.missed, 1);
        assert_eq!(cadence.presents, 6);
        let report = cadence
            .report(t0 + CADENCE_REPORT_INTERVAL)
            .expect("report");
        assert!(report.contains("4 new frames shown"));
        assert!(report.contains("1 shown again"));
        assert!(report.contains("1 it made never shown"));
        assert_eq!(cadence.new, 0);
        assert_eq!(cadence.last, Some(5000));
    }
}
