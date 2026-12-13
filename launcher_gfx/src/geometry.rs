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
#[allow(dead_code)]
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
