use peerparty_protocol::session::{LayoutPreset, PaneFit, PaneRect, VirtualAspect};

/// The presets `cycle_layout` goes through, in order (for 3 copies, the 2+1 and 1+2
/// layouts come first so no quarter sits empty). When 2+ monitors are active, `MultiMonitor`
/// joins the cycle so `Ctrl+Alt+L` flips seamlessly between split-screen and one-per-screen.
pub const CYCLE: [LayoutPreset; 3] = [
    LayoutPreset::Horizontal,
    LayoutPreset::Vertical,
    LayoutPreset::Grid2x2,
];
pub const CYCLE_MULTI: [LayoutPreset; 4] = [
    LayoutPreset::Horizontal,
    LayoutPreset::Vertical,
    LayoutPreset::Grid2x2,
    LayoutPreset::MultiMonitor,
];
pub const CYCLE_3: [LayoutPreset; 5] = [
    LayoutPreset::TopTwo,
    LayoutPreset::BottomTwo,
    LayoutPreset::Horizontal,
    LayoutPreset::Vertical,
    LayoutPreset::Grid2x2,
];
pub const CYCLE_3_MULTI: [LayoutPreset; 6] = [
    LayoutPreset::TopTwo,
    LayoutPreset::BottomTwo,
    LayoutPreset::Horizontal,
    LayoutPreset::Vertical,
    LayoutPreset::Grid2x2,
    LayoutPreset::MultiMonitor,
];

/// An empty pane: a copy not shown.
pub const HIDDEN: PaneRect = PaneRect {
    x: 0,
    y: 0,
    width: 0,
    height: 0,
};

/// Fits a `src_w x src_h` source image inside `pane` while preserving aspect ratio
/// (centered letterbox or pillarbox). Fills `pane` edge-to-edge when aspect ratios match
/// within 1% or source size is unknown.
pub fn fit_aspect(pane: PaneRect, src_w: u32, src_h: u32) -> PaneRect {
    if pane.width == 0 || pane.height == 0 || src_w == 0 || src_h == 0 {
        return pane;
    }
    let lhs = u64::from(src_w) * u64::from(pane.height);
    let rhs = u64::from(pane.width) * u64::from(src_h);
    if lhs.abs_diff(rhs) * 100 <= lhs.max(rhs) {
        return pane;
    }
    let (w, h) = if lhs > rhs {
        let h = ((u64::from(pane.width) * u64::from(src_h) + u64::from(src_w) / 2)
            / u64::from(src_w))
        .clamp(1, u64::from(pane.height)) as u32;
        (pane.width, h)
    } else {
        let w = ((u64::from(pane.height) * u64::from(src_w) + u64::from(src_h) / 2)
            / u64::from(src_h))
        .clamp(1, u64::from(pane.width)) as u32;
        (w, pane.height)
    };
    PaneRect {
        x: pane.x.saturating_add(((pane.width - w) / 2) as i32),
        y: pane.y.saturating_add(((pane.height - h) / 2) as i32),
        width: w,
        height: h,
    }
}

/// Picks the effective `(width, height)` aspect source for a pane: the hook's reported
/// backbuffer viewport when known, else the window's client rect, else DWM's reported
/// thumbnail source size.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn effective_source_size(
    client: (u32, u32),
    dwm_src: (u32, u32),
    viewport: Option<(u32, u32)>,
) -> (u32, u32) {
    if let Some((w, h)) = viewport.filter(|&(w, h)| w > 0 && h > 0) {
        return (w, h);
    }
    if client.0 > 0 && client.1 > 0 {
        return client;
    }
    dwm_src
}

/// Computes `(dest_rect, uv_rect)` for drawing a `src_w x src_h` frame inside `pane`
/// according to `fit`:
/// - `Fit`: letterboxed/pillarboxed inside `pane` with full UVs `[0, 0, 1, 1]`.
/// - `Fill`: fills `pane` edge-to-edge with centered crop UVs (zero black bars, zero stretch).
/// - `Stretch`: fills `pane` edge-to-edge with full UVs.
pub fn compute_fit(pane: PaneRect, src_w: u32, src_h: u32, fit: PaneFit) -> (PaneRect, [f32; 4]) {
    const FULL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    if pane.width == 0 || pane.height == 0 || src_w == 0 || src_h == 0 {
        return (pane, FULL);
    }
    match fit {
        PaneFit::Fit => (fit_aspect(pane, src_w, src_h), FULL),
        PaneFit::Stretch => (pane, FULL),
        PaneFit::Fill => {
            let lhs = u64::from(src_w) * u64::from(pane.height);
            let rhs = u64::from(pane.width) * u64::from(src_h);
            if lhs.abs_diff(rhs) * 100 <= lhs.max(rhs) {
                return (pane, FULL);
            }
            if lhs > rhs {
                // Source is wider than pane: crop left and right equally.
                let keep = (rhs as f64 / lhs as f64).clamp(0.05, 1.0) as f32;
                let pad = (1.0 - keep) * 0.5;
                (pane, [pad, 0.0, 1.0 - pad, 1.0])
            } else {
                // Source is taller than pane: crop top and bottom equally.
                let keep = (lhs as f64 / rhs as f64).clamp(0.05, 1.0) as f32;
                let pad = (1.0 - keep) * 0.5;
                (pane, [0.0, pad, 1.0, 1.0 - pad])
            }
        }
    }
}

/// Computes the centered active content sub-rectangle `(eff_w, eff_h, uv_rect)` inside a
/// `src_w x src_h` frame when an explicit `VirtualAspect::Ratio` is selected.
///
/// Games that ignore virtual display resize requests (e.g. fixed-aspect exclusive fullscreen
/// engines) often keep submitting frames at the pane's raw dimensions with internal black
/// letterbox/pillarbox bars painted into the backbuffer. Cropping to the centered `num:den`
/// region first strips those internal bars so `PaneFit::Fill` (Crop/Zoom) and `Stretch`
/// operate on the actual game picture instead of no-oping when `src == pane`.
pub fn active_aspect_uv(src_w: u32, src_h: u32, aspect: VirtualAspect) -> (u32, u32, [f32; 4]) {
    const FULL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    if src_w == 0 || src_h == 0 {
        return (src_w, src_h, FULL);
    }
    let VirtualAspect::Ratio { num, den } = aspect else {
        return (src_w, src_h, FULL);
    };
    if num == 0 || den == 0 {
        return (src_w, src_h, FULL);
    }
    let lhs = u64::from(src_w) * u64::from(den);
    let rhs = u64::from(src_h) * u64::from(num);
    if lhs.abs_diff(rhs) * 100 <= lhs.max(rhs) {
        return (src_w, src_h, FULL);
    }
    if lhs > rhs {
        // Source is wider than target ratio (pillarboxed inside source): crop left/right.
        let eff_w = ((u64::from(src_h) * u64::from(num) + u64::from(den) / 2) / u64::from(den))
            .clamp(1, u64::from(src_w)) as u32;
        let keep = (eff_w as f64 / src_w as f64).clamp(0.05, 1.0) as f32;
        let pad = (1.0 - keep) * 0.5;
        (eff_w, src_h, [pad, 0.0, 1.0 - pad, 1.0])
    } else {
        // Source is taller than target ratio (letterboxed inside source): crop top/bottom.
        let eff_h = ((u64::from(src_w) * u64::from(den) + u64::from(num) / 2) / u64::from(num))
            .clamp(1, u64::from(src_h)) as u32;
        let keep = (eff_h as f64 / src_h as f64).clamp(0.05, 1.0) as f32;
        let pad = (1.0 - keep) * 0.5;
        (src_w, eff_h, [0.0, pad, 1.0, 1.0 - pad])
    }
}

/// Computes `(dest_rect, uv_rect)` for a `src_w x src_h` frame inside `pane` with
/// clockwise 90° `rotation` (`0..=3`), swapping effective source dimensions and UV crop
/// axes on 90°/270° turns so Fill/Fit behave naturally on rotated panes.
pub fn compute_fit_rotated(
    pane: PaneRect,
    src_w: u32,
    src_h: u32,
    fit: PaneFit,
    rotation: u8,
) -> (PaneRect, [f32; 4]) {
    if (rotation & 3) % 2 == 1 {
        let (dest, uv) = compute_fit(pane, src_h, src_w, fit);
        (dest, [uv[1], uv[0], uv[3], uv[2]])
    } else {
        compute_fit(pane, src_w, src_h, fit)
    }
}

/// Like [`compute_fit_rotated`], but first narrows the sampled source region to the
/// centered [`VirtualAspect::Ratio`] rectangle when `aspect` is explicit and differs from
/// `src_w x src_h`.
pub fn compute_fit_rotated_aspect(
    pane: PaneRect,
    src_w: u32,
    src_h: u32,
    fit: PaneFit,
    rotation: u8,
    aspect: VirtualAspect,
) -> (PaneRect, [f32; 4]) {
    let (eff_w, eff_h, active_uv) = active_aspect_uv(src_w, src_h, aspect);
    let (dest, sub_uv) = compute_fit_rotated(pane, eff_w, eff_h, fit, rotation);
    let u_span = active_uv[2] - active_uv[0];
    let v_span = active_uv[3] - active_uv[1];
    let uv = [
        active_uv[0] + sub_uv[0] * u_span,
        active_uv[1] + sub_uv[1] * v_span,
        active_uv[0] + sub_uv[2] * u_span,
        active_uv[1] + sub_uv[3] * v_span,
    ];
    (dest, uv)
}

/// Maps a point `(cx, cy)` in compositor client coordinates inside fitted rect `dest`
/// (sampling source UV rectangle `uv = [u0, v0, u1, v1]` with clockwise 90° `rotation`)
/// to target window client coordinates `(gx, gy)` in `0..src_w` × `0..src_h`.
pub fn map_point_to_source_uv_rotated(
    cx: i32,
    cy: i32,
    dest: PaneRect,
    uv: [f32; 4],
    src_w: u32,
    src_h: u32,
    rotation: u8,
) -> Option<(i32, i32)> {
    if dest.width == 0 || dest.height == 0 || src_w == 0 || src_h == 0 {
        return None;
    }
    let rx = ((f64::from(cx) - f64::from(dest.x)) / f64::from(dest.width)).clamp(0.0, 1.0);
    let ry = ((f64::from(cy) - f64::from(dest.y)) / f64::from(dest.height)).clamp(0.0, 1.0);
    let (ru, rv) = match rotation & 3 {
        1 => (ry, 1.0 - rx),
        2 => (1.0 - rx, 1.0 - ry),
        3 => (1.0 - ry, rx),
        _ => (rx, ry),
    };
    let u = f64::from(uv[0]) + ru * (f64::from(uv[2]) - f64::from(uv[0]));
    let v = f64::from(uv[1]) + rv * (f64::from(uv[3]) - f64::from(uv[1]));
    let gx = (u * f64::from(src_w) + 1e-9)
        .floor()
        .clamp(0.0, f64::from(src_w - 1)) as i32;
    let gy = (v * f64::from(src_h) + 1e-9)
        .floor()
        .clamp(0.0, f64::from(src_h - 1)) as i32;
    Some((gx, gy))
}

/// Maps a point `(cx, cy)` in compositor client coordinates inside fitted rect `dest`
/// (sampling source UV rectangle `uv = [u0, v0, u1, v1]`) to target window client
/// coordinates `(gx, gy)` in `0..src_w` × `0..src_h`.
pub fn map_point_to_source_uv(
    cx: i32,
    cy: i32,
    dest: PaneRect,
    uv: [f32; 4],
    src_w: u32,
    src_h: u32,
) -> Option<(i32, i32)> {
    map_point_to_source_uv_rotated(cx, cy, dest, uv, src_w, src_h, 0)
}

/// Maps a point `(cx, cy)` in compositor client coordinates inside fitted thumbnail rect
/// `dest` to target window client coordinates `(gx, gy)` in `0..src_w` × `0..src_h`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn map_point_to_source(
    cx: i32,
    cy: i32,
    dest: PaneRect,
    src_w: u32,
    src_h: u32,
) -> Option<(i32, i32)> {
    map_point_to_source_uv(cx, cy, dest, [0.0, 0.0, 1.0, 1.0], src_w, src_h)
}

/// True when a DWM fallback thumbnail should be visible. DWM thumbnails are only allowed
/// when explicitly selected (`PEERPARTY_COMPOSITOR=dwm`) or after GPU capture fails for
/// that pane, and are suppressed whenever `stage_transform` is active (zoomed-out shell)
/// because DWM thumbnails composite above DirectComposition (`IDCompositionTarget`).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn dwm_thumbnail_visible(allow_dwm: bool, stage_active: bool, dest: PaneRect) -> bool {
    allow_dwm && !stage_active && dest.width > 0 && dest.height > 0
}

/// Returns `true` when the union of opaque axis-aligned destination rectangles `rects`
/// completely covers every pixel of `(0, 0, size.0, size.1)` with zero gaps.
///
/// Uses a zero-allocation stack-backed Y-strip sweep (supporting up to 16 non-empty
/// clipped rectangles) and returns `false` conservatively when `size` is empty, `rects` is
/// empty, more than 16 clipped rectangles are provided, or any pixel remains uncovered.
pub fn panes_cover_viewport(rects: impl IntoIterator<Item = PaneRect>, size: (u32, u32)) -> bool {
    const MAX_RECTS: usize = 16;
    if size.0 == 0 || size.1 == 0 {
        return false;
    }
    let w = i64::from(size.0);
    let h = i64::from(size.1);

    let mut clipped = [(0i64, 0i64, 0i64, 0i64); MAX_RECTS];
    let mut n = 0usize;
    for r in rects {
        if r.width == 0 || r.height == 0 {
            continue;
        }
        let x0 = i64::from(r.x).clamp(0, w);
        let y0 = i64::from(r.y).clamp(0, h);
        let x1 = (i64::from(r.x) + i64::from(r.width)).clamp(0, w);
        let y1 = (i64::from(r.y) + i64::from(r.height)).clamp(0, h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        if x0 == 0 && y0 == 0 && x1 == w && y1 == h {
            return true;
        }
        if n == MAX_RECTS {
            return false;
        }
        clipped[n] = (x0, y0, x1, y1);
        n += 1;
    }
    if n == 0 {
        return false;
    }

    let mut ys = [0i64; MAX_RECTS * 2 + 2];
    ys[0] = 0;
    ys[1] = h;
    let mut yn = 2usize;
    for &(_, y0, _, y1) in &clipped[..n] {
        ys[yn] = y0;
        ys[yn + 1] = y1;
        yn += 2;
    }
    ys[..yn].sort_unstable();
    let mut unique_yn = 1usize;
    for i in 1..yn {
        if ys[i] != ys[unique_yn - 1] {
            ys[unique_yn] = ys[i];
            unique_yn += 1;
        }
    }

    let mut xs = [(0i64, 0i64); MAX_RECTS];
    for strip in ys[..unique_yn].windows(2) {
        let (ya, yb) = (strip[0], strip[1]);
        let mut xn = 0usize;
        for &(x0, y0, x1, y1) in &clipped[..n] {
            if y0 <= ya && y1 >= yb {
                xs[xn] = (x0, x1);
                xn += 1;
            }
        }
        if xn == 0 {
            return false;
        }
        xs[..xn].sort_unstable_by_key(|&(x0, _)| x0);
        let mut covered = 0i64;
        for &(x0, x1) in &xs[..xn] {
            if x0 > covered {
                return false;
            }
            covered = covered.max(x1);
            if covered >= w {
                break;
            }
        }
        if covered < w {
            return false;
        }
    }
    true
}

/// Returns `true` when D3D11 `draw_layered` can safely skip `ClearRenderTargetView`:
/// only on an opaque HWND flip swap chain (`!dcomp_active`, never on DirectComposition
/// where transparent alpha clears are needed for fallback DWM thumbnails / GDI labels),
/// with no Layer 0 underlay, no active zoom-out stage transform, and opaque drawn panes
/// covering every pixel of `size`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn should_skip_d3d11_clear(
    dcomp_active: bool,
    has_underlay: bool,
    has_stage: bool,
    rects: impl IntoIterator<Item = PaneRect>,
    size: (u32, u32),
) -> bool {
    crate::frame_plan::should_skip_clear(!dcomp_active, has_underlay, has_stage, rects, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PaneRect {
        PaneRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn panes_cover_viewport_empty_and_zero_size() {
        assert!(!panes_cover_viewport([], (1920, 1080)));
        assert!(!panes_cover_viewport([rect(0, 0, 1920, 1080)], (0, 1080)));
        assert!(!panes_cover_viewport([rect(0, 0, 1920, 1080)], (1920, 0)));
        assert!(!panes_cover_viewport([rect(0, 0, 0, 1080)], (1920, 1080)));
    }

    #[test]
    fn panes_cover_viewport_single_fullscreen_and_oversized() {
        assert!(panes_cover_viewport([rect(0, 0, 1920, 1080)], (1920, 1080)));
        assert!(panes_cover_viewport(
            [rect(-10, -20, 1940, 1120)],
            (1920, 1080)
        ));
        assert!(!panes_cover_viewport(
            [rect(0, 0, 1919, 1080)],
            (1920, 1080)
        ));
        assert!(!panes_cover_viewport(
            [rect(1, 0, 1919, 1080)],
            (1920, 1080)
        ));
    }

    #[test]
    fn panes_cover_viewport_2p_horizontal_and_vertical() {
        // 2P side-by-side (vertical split)
        assert!(panes_cover_viewport(
            [rect(0, 0, 960, 1080), rect(960, 0, 960, 1080)],
            (1920, 1080)
        ));
        // 2P top-and-bottom (horizontal split)
        assert!(panes_cover_viewport(
            [rect(0, 0, 1920, 540), rect(0, 540, 1920, 540)],
            (1920, 1080)
        ));
        // 1px center seam gap
        assert!(!panes_cover_viewport(
            [rect(0, 0, 959, 1080), rect(960, 0, 960, 1080)],
            (1920, 1080)
        ));
        assert!(!panes_cover_viewport(
            [rect(0, 0, 1920, 539), rect(0, 540, 1920, 540)],
            (1920, 1080)
        ));
    }

    #[test]
    fn panes_cover_viewport_3p_and_4p_grid() {
        // 3P TopTwo
        assert!(panes_cover_viewport(
            [
                rect(0, 0, 960, 540),
                rect(960, 0, 960, 540),
                rect(0, 540, 1920, 540),
            ],
            (1920, 1080)
        ));
        // 3P BottomTwo
        assert!(panes_cover_viewport(
            [
                rect(0, 0, 1920, 540),
                rect(0, 540, 960, 540),
                rect(960, 540, 960, 540),
            ],
            (1920, 1080)
        ));
        // 4P 2x2 grid
        assert!(panes_cover_viewport(
            [
                rect(0, 0, 960, 540),
                rect(960, 0, 960, 540),
                rect(0, 540, 960, 540),
                rect(960, 540, 960, 540),
            ],
            (1920, 1080)
        ));
        // 3P in 2x2 grid with empty bottom-right quadrant
        assert!(!panes_cover_viewport(
            [
                rect(0, 0, 960, 540),
                rect(960, 0, 960, 540),
                rect(0, 540, 960, 540),
            ],
            (1920, 1080)
        ));
    }

    #[test]
    fn panes_cover_viewport_overlapping_and_out_of_bounds_clamping() {
        // Overlapping panes that together cover viewport, with out-of-bounds edges
        assert!(panes_cover_viewport(
            [
                rect(-50, -50, 1100, 1200),
                rect(900, 0, 1100, 600),
                rect(900, 500, 1100, 700),
            ],
            (1920, 1080)
        ));
        // Completely off-screen rects do not cover
        assert!(!panes_cover_viewport(
            [rect(-500, 0, 500, 1080), rect(1920, 0, 500, 1080)],
            (1920, 1080)
        ));
        // Interior hole surrounded by 4 strips
        assert!(!panes_cover_viewport(
            [
                rect(0, 0, 100, 40),
                rect(0, 60, 100, 40),
                rect(0, 40, 40, 20),
                rect(60, 40, 40, 20),
            ],
            (100, 100)
        ));
        // Letterboxed 2P panes leave black bars top/bottom
        assert!(!panes_cover_viewport(
            [rect(0, 100, 960, 880), rect(960, 100, 960, 880)],
            (1920, 1080)
        ));
    }

    #[test]
    fn panes_cover_viewport_conservative_above_stack_cap() {
        // 17 thin horizontal strips exceed MAX_RECTS (16) -> conservatively returns false.
        let strips = (0..17).map(|i| rect(0, i * 10, 100, 10));
        assert!(!panes_cover_viewport(strips, (100, 170)));
    }

    #[test]
    fn should_skip_d3d11_clear_respects_dcomp_underlay_stage_and_coverage() {
        let full = [rect(0, 0, 960, 1080), rect(960, 0, 960, 1080)];
        let partial = [rect(0, 0, 960, 1080)];

        // Opaque HWND flip, no underlay, no stage, full coverage -> skip clear
        assert!(should_skip_d3d11_clear(
            false,
            false,
            false,
            full,
            (1920, 1080)
        ));
        // DirectComposition MUST never skip clear (transparent alpha needed for DWM/GDI)
        assert!(!should_skip_d3d11_clear(
            true,
            false,
            false,
            full,
            (1920, 1080)
        ));
        // Underlay present -> must clear
        assert!(!should_skip_d3d11_clear(
            false,
            true,
            false,
            full,
            (1920, 1080)
        ));
        // Stage transform active -> must clear
        assert!(!should_skip_d3d11_clear(
            false,
            false,
            true,
            full,
            (1920, 1080)
        ));
        // Partial coverage -> must clear
        assert!(!should_skip_d3d11_clear(
            false,
            false,
            false,
            partial,
            (1920, 1080)
        ));
    }
}
