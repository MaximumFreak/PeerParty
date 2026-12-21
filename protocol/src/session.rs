//! More than one copy of a game on one screen: what the launcher tells each copy about
//! its place (`InstanceSpec`, in `PEERPARTY_INSTANCE` as JSON), and how a screen is cut
//! into panes for them.

use crate::json::{Json, json_obj};

/// The most panes a layout makes or a spec lists.
pub const MAX_PANES: usize = 16;

/// Marks a key message (`WM_KEYDOWN` and the rest) a session's window posted to a copy's
/// window, in one of the `lParam` bits Windows leaves reserved (25). The session's window
/// already turned the key into its `WM_CHAR`, which it posts too, so the copy's hook
/// keeps the game's `TranslateMessage` from making a second one from the key.
pub const FORWARDED_KEY: isize = 1 << 25;
/// The longest identity override kept.
const MAX_IDENTITY: usize = 256;

/// One copy of the game in a session (0 is the first).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InstanceId(pub u32);

/// A pane of the screen, in screen pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PaneRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PaneRect {
    pub fn to_json(&self) -> Json {
        json_obj! { "x" => self.x, "y" => self.y, "width" => self.width, "height" => self.height }
    }

    pub fn from_json(v: &Json) -> Option<PaneRect> {
        Some(PaneRect {
            x: v.get_i32("x")?,
            y: v.get_i32("y")?,
            width: v.get_u32("width")?,
            height: v.get_u32("height")?,
        })
    }
}

/// Fixed-point denominator for `NormRect` coordinates (0..=10_000 = 0.00%..=100.00%).
pub const NORM_SCALE: u16 = 10_000;
/// Minimum normalized width or height of an interactive pane (10% of the window).
pub const NORM_MIN: u16 = 1_000;

/// A resolution-independent rectangle in `[0, NORM_SCALE]` of a monitor's client area.
/// Stored as integer basis points so layouts stay exact (`Eq`/`Hash`), free of NaN,
/// and scale seamlessly across 1080p, 1440p, 4K, and ultrawide displays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NormRect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl NormRect {
    pub const FULL: NormRect = NormRect {
        x: 0,
        y: 0,
        w: NORM_SCALE,
        h: NORM_SCALE,
    };

    /// Clamps `x, y, w, h` inside `[0, NORM_SCALE]` with at least `NORM_MIN` extent.
    pub fn clamped(x: u16, y: u16, w: u16, h: u16) -> NormRect {
        let w = w.clamp(NORM_MIN, NORM_SCALE);
        let h = h.clamp(NORM_MIN, NORM_SCALE);
        let x = x.min(NORM_SCALE - w);
        let y = y.min(NORM_SCALE - h);
        NormRect { x, y, w, h }
    }

    /// Converts normalized float coordinates (`0.0..=1.0`) to a clamped `NormRect`.
    pub fn from_f32(x: f32, y: f32, w: f32, h: f32) -> NormRect {
        let to_u = |v: f32| (v.clamp(0.0, 1.0) * f32::from(NORM_SCALE)).round() as u16;
        let x0 = to_u(x);
        let y0 = to_u(y);
        let x1 = to_u(x + w).max(x0.saturating_add(NORM_MIN)).min(NORM_SCALE);
        let y1 = to_u(y + h).max(y0.saturating_add(NORM_MIN)).min(NORM_SCALE);
        Self::clamped(x0, y0, x1 - x0, y1 - y0)
    }

    pub fn right(self) -> u16 {
        self.x.saturating_add(self.w).min(NORM_SCALE)
    }

    pub fn bottom(self) -> u16 {
        self.y.saturating_add(self.h).min(NORM_SCALE)
    }

    /// Resolves to physical client pixels using edge rounding so adjacent panes sharing a
    /// normalized edge share the exact same pixel boundary with zero 1 px seams.
    pub fn to_pane_rect(self, screen_w: u32, screen_h: u32) -> PaneRect {
        let px = |v: u16, total: u32| {
            ((u64::from(total) * u64::from(v) + u64::from(NORM_SCALE) / 2) / u64::from(NORM_SCALE))
                as u32
        };
        let x0 = px(self.x, screen_w);
        let y0 = px(self.y, screen_h);
        let x1 = px(self.right(), screen_w);
        let y1 = px(self.bottom(), screen_h);
        PaneRect {
            x: x0 as i32,
            y: y0 as i32,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }

    pub fn to_json(&self) -> Json {
        json_obj! { "x" => self.x, "y" => self.y, "w" => self.w, "h" => self.h }
    }

    pub fn from_json(v: &Json) -> Option<NormRect> {
        Some(Self::clamped(
            v.get_u16("x")?,
            v.get_u16("y")?,
            v.get_u16("w")?,
            v.get_u16("h")?,
        ))
    }
}

/// How a pane's game frames map into its destination rect on the compositor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PaneFit {
    /// Preserve aspect ratio with letterbox or pillarbox bars.
    #[default]
    Fit,
    /// Scale to fill the pane completely, cropping overflow evenly (zero black bars).
    Fill,
    /// Stretch edge-to-edge across the pane.
    Stretch,
}

impl PaneFit {
    pub fn as_str(self) -> &'static str {
        match self {
            PaneFit::Fit => "fit",
            PaneFit::Fill => "fill",
            PaneFit::Stretch => "stretch",
        }
    }

    pub fn parse(s: &str) -> Option<PaneFit> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "fit" => PaneFit::Fit,
            "fill" | "crop" => PaneFit::Fill,
            "stretch" => PaneFit::Stretch,
            _ => return None,
        })
    }

    pub fn next(self) -> PaneFit {
        match self {
            PaneFit::Fit => PaneFit::Fill,
            PaneFit::Fill => PaneFit::Stretch,
            PaneFit::Stretch => PaneFit::Fit,
        }
    }
}

/// What aspect ratio the game is told to render at inside its pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VirtualAspect {
    /// Match the pane's physical pixel dimensions.
    #[default]
    MatchPane,
    /// Lock the game's virtual screen to a fixed aspect ratio inside the pane so games
    /// with fixed-aspect HUDs stay legible in tall or narrow panes.
    Ratio { num: u16, den: u16 },
}

impl VirtualAspect {
    /// Standard aspect presets cycled in the live layout editor.
    pub const PRESETS: [VirtualAspect; 5] = [
        VirtualAspect::MatchPane,
        VirtualAspect::Ratio { num: 16, den: 9 },
        VirtualAspect::Ratio { num: 16, den: 10 },
        VirtualAspect::Ratio { num: 4, den: 3 },
        VirtualAspect::Ratio { num: 21, den: 9 },
    ];

    pub fn label(self) -> String {
        match self {
            VirtualAspect::MatchPane => "match".into(),
            VirtualAspect::Ratio { num, den } => format!("{num}:{den}"),
        }
    }

    pub fn parse(s: &str) -> Option<VirtualAspect> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("match") || s.eq_ignore_ascii_case("auto") || s.is_empty() {
            return Some(VirtualAspect::MatchPane);
        }
        let (a, b) = s.split_once(':')?;
        let num: u16 = a.parse().ok()?;
        let den: u16 = b.parse().ok()?;
        (num >= 1 && den >= 1 && num <= 64 && den <= 64)
            .then_some(VirtualAspect::Ratio { num, den })
    }

    pub fn next(self) -> VirtualAspect {
        let i = Self::PRESETS
            .iter()
            .position(|&a| a == self)
            .map_or(0, |i| (i + 1) % Self::PRESETS.len());
        Self::PRESETS[i]
    }

    /// Computes the `(width, height)` the game is told to render at for a physical `pane`
    /// inside a `screen_w x screen_h` monitor. In `Fill` mode with an explicit ratio,
    /// scales up to cover the pane (clamped to the monitor) so cropped frames stay sharp.
    pub fn size_for(
        self,
        pane: PaneRect,
        fit: PaneFit,
        screen_w: u32,
        screen_h: u32,
    ) -> (u32, u32) {
        if pane.width == 0 || pane.height == 0 {
            return (pane.width, pane.height);
        }
        let VirtualAspect::Ratio { num, den } = self else {
            return (pane.width, pane.height);
        };
        let (num, den) = (u64::from(num.max(1)), u64::from(den.max(1)));
        let (pw, ph) = (u64::from(pane.width), u64::from(pane.height));
        let (mw, mh) = (
            u64::from(screen_w.max(pane.width)),
            u64::from(screen_h.max(pane.height)),
        );
        let lhs = pw * den;
        let rhs = ph * num;
        let (mut w, mut h) = if fit == PaneFit::Fill {
            // Cover the pane at `num:den`, then fit inside monitor bounds so the
            // contained game window never exceeds the monitor.
            let (cw, ch) = if lhs >= rhs {
                (pw, (pw * den + num / 2) / num)
            } else {
                ((ph * num + den / 2) / den, ph)
            };
            if cw > mw || ch > mh {
                if mw * den <= mh * num {
                    (mw, (mw * den + num / 2) / num)
                } else {
                    ((mh * num + den / 2) / den, mh)
                }
            } else {
                (cw, ch)
            }
        } else if lhs >= rhs {
            // Pane is wider than target aspect: match pane height.
            ((ph * num + den / 2) / den, ph)
        } else {
            // Pane is taller than target aspect: match pane width.
            (pw, (pw * den + num / 2) / num)
        };
        // Even dimensions avoid chroma/swapchain alignment quirks in D3D/Vulkan engines.
        w = (w & !1).max(2).min(mw);
        h = (h & !1).max(2).min(mh);
        (w as u32, h as u32)
    }
}

/// Minimum supported manual/auto render scale percentage (`33%` = 1/3, which maps
/// 4K `3840x2160` panes cleanly to `1280x720` for low-power handheld APUs).
pub const MIN_RENDER_SCALE: u8 = 33;

/// Sentinel `render_scale` value enabling per-pane automatic performance scaling on
/// high-resolution displays (e.g. 4K TVs driven by a low-power handheld APU).
pub const RENDER_SCALE_AUTO: u8 = 1;

/// Per-pane target pixel budget used by `RENDER_SCALE_AUTO` for `players` simultaneous
/// copies on a low-power handheld APU (`~1.05M px` for 1 player so 1280x800 stays native;
/// `~580k px` for 2 players so 1280x800 targets 75% `[960x600]` and 1080p targets 50%
/// `[960x540]` for clean CAS upscaling and low APU memory bandwidth; `~450k px` for 3+ players).
pub fn auto_low_power_pixel_budget(players: usize) -> u64 {
    match players {
        0 | 1 => 1_050_000,
        2 => 580_000,
        _ => 450_000,
    }
}

/// Chooses an automatic render-scale percentage (`MIN_RENDER_SCALE..=100`) for a pane of
/// `(width, height)` with `players` active copies so low-power / handheld GPUs balance
/// pixel load across simultaneous copies and let the compositor upscale them with CAS.
pub fn auto_low_power_render_scale_for(width: u32, height: u32, players: usize) -> u8 {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 {
        return 100;
    }
    let target_px = auto_low_power_pixel_budget(players);
    if pixels <= target_px {
        return 100;
    }
    // Pick the highest clean step whose scaled pixel count fits within ~110% of the
    // per-pane handheld budget (at 2P: 1280x800 -> 75% [960x600], 1080p -> 50%
    // [960x540], 1440p -> 40% [1024x576], 4K -> 33% [1280x720]).
    let budget = target_px * 11 / 10;
    for pct in [85u8, 75, 67, 60, 50, 40, MIN_RENDER_SCALE] {
        let scaled = if pct == MIN_RENDER_SCALE {
            pixels / 9
        } else {
            pixels * u64::from(pct) * u64::from(pct) / 10_000
        };
        if scaled <= budget {
            return pct;
        }
    }
    MIN_RENDER_SCALE
}

/// Chooses an automatic render-scale percentage (`MIN_RENDER_SCALE..=100`) for a 2-player
/// pane of `(width, height)`.
pub fn auto_low_power_render_scale(width: u32, height: u32) -> u8 {
    auto_low_power_render_scale_for(width, height, 2)
}

/// Resolves a configured `scale_pct` (`RENDER_SCALE_AUTO`, `0`, or `MIN_RENDER_SCALE..=100`)
/// into an effective percentage (`MIN_RENDER_SCALE..=100`) for a pane of `(width, height)`
/// with `players` simultaneous copies.
pub fn resolve_render_scale_for(width: u32, height: u32, scale_pct: u8, players: usize) -> u8 {
    if scale_pct == RENDER_SCALE_AUTO {
        auto_low_power_render_scale_for(width, height, players)
    } else if scale_pct == 0 || scale_pct >= 100 {
        100
    } else {
        scale_pct.clamp(MIN_RENDER_SCALE, 100)
    }
}

/// Scales a pane's virtual render dimensions by `scale_pct` (`RENDER_SCALE_AUTO`,
/// `MIN_RENDER_SCALE..=100`; `0` or `>= 100` keeps native even pixels) for `players`
/// simultaneous copies. Results are rounded to even pixels and kept above a safe minimum
/// floor so games never receive degenerate swapchain sizes.
pub fn scale_dimensions_for(width: u32, height: u32, scale_pct: u8, players: usize) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let effective = resolve_render_scale_for(width, height, scale_pct, players);
    if effective >= 100 {
        // Keep even dimensions even at 100% so off-by-1 fractional-scale rounding
        // never hands an odd swapchain height to D3D/Vulkan engines.
        return (
            (width & !1).max(width.min(2)),
            (height & !1).max(height.min(2)),
        );
    }
    let min_w = width.min(320) & !1;
    let min_h = height.min(200) & !1;
    let (mut w, mut h) = if effective == MIN_RENDER_SCALE {
        // Treat 33% as exact 1/3 so 3840x2160 resolves to exact 1280x720 (3x integer upscale).
        (
            ((u64::from(width) + 1) / 3) as u32,
            ((u64::from(height) + 1) / 3) as u32,
        )
    } else {
        let pct = u64::from(effective);
        (
            ((u64::from(width) * pct + 50) / 100) as u32,
            ((u64::from(height) * pct + 50) / 100) as u32,
        )
    };
    w = (w & !1).clamp(min_w, width);
    h = (h & !1).clamp(min_h, height);
    (w.max(width.min(2)), h.max(height.min(2)))
}

/// Scales a pane's virtual render dimensions by `scale_pct` for a 2-player session.
pub fn scale_dimensions(width: u32, height: u32, scale_pct: u8) -> (u32, u32) {
    scale_dimensions_for(width, height, scale_pct, 2)
}

/// One pane in a resolution-independent custom layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PaneSlot {
    pub rect: NormRect,
    pub fit: PaneFit,
    pub aspect: VirtualAspect,
    /// Draw & hit-test order for overlapping Picture-in-Picture panes (higher is on top).
    pub z: u8,
    /// The pane is its game's picture, and keeps the picture's shape when resized: its
    /// game draws one shape whatever its pane's (Layout Studio's Trim bars and Fit
    /// pictures), so a pane of another shape only gets black bars.
    pub keep_picture: bool,
    /// 0-based output monitor index in the session's monitor list (`0` = primary/session
    /// monitor, `1` = second monitor, etc.).
    pub monitor: u8,
    /// Clockwise 90-degree rotation inside the pane (`0` = 0°, `1` = 90° CW, `2` = 180°,
    /// `3` = 270° CW), for sideways laptops, tablets, and tabletop play without rotating
    /// the OS display.
    pub rotation: u8,
}

impl PaneSlot {
    pub fn new(rect: NormRect) -> PaneSlot {
        PaneSlot {
            rect,
            fit: PaneFit::Fit,
            aspect: VirtualAspect::MatchPane,
            z: 0,
            keep_picture: false,
            monitor: 0,
            rotation: 0,
        }
    }

    /// A pane on a specific 0-based monitor index.
    pub fn on_monitor(rect: NormRect, monitor: u8) -> PaneSlot {
        PaneSlot {
            monitor,
            ..Self::new(rect)
        }
    }

    /// True when rotated 90° or 270° (virtual width and height swap so the game renders
    /// natively in the rotated orientation without stretching).
    pub fn is_quarter_turn(self) -> bool {
        (self.rotation & 3) % 2 == 1
    }

    /// Rotation in clockwise degrees (`0`, `90`, `180`, or `270`).
    pub fn rotation_degrees(self) -> u16 {
        u16::from(self.rotation & 3) * 90
    }

    /// Advances clockwise by 90° (`0 -> 1 -> 2 -> 3 -> 0`).
    pub fn rotate_cw(&mut self) {
        self.rotation = (self.rotation + 1) & 3;
    }

    /// Maps normalized screen-space pane coordinates `(u, v)` in `0..=1` to source game
    /// UV coordinates under `rotation` (`0..=3` clockwise 90° turns).
    pub fn rotate_uv(u: f32, v: f32, rotation: u8) -> (f32, f32) {
        match rotation & 3 {
            1 => (v, 1.0 - u),
            2 => (1.0 - u, 1.0 - v),
            3 => (1.0 - v, u),
            _ => (u, v),
        }
    }

    /// Maps screen-space relative mouse delta `(dx, dy)` into game-space delta under
    /// `rotation` (`0..=3` clockwise 90° turns).
    pub fn rotate_delta(dx: i32, dy: i32, rotation: u8) -> (i32, i32) {
        match rotation & 3 {
            1 => (dy, dx.saturating_neg()),
            2 => (dx.saturating_neg(), dy.saturating_neg()),
            3 => (dy.saturating_neg(), dx),
            _ => (dx, dy),
        }
    }

    /// Virtual `(width, height)` the game renders at for physical pane `(pane_w, pane_h)`
    /// inside monitor `(mon_w, mon_h)`, swapping dimensions when rotated 90° or 270°.
    pub fn virtual_size_for(self, pane_w: u32, pane_h: u32, mon_w: u32, mon_h: u32) -> (u32, u32) {
        if self.is_quarter_turn() {
            let p = PaneRect {
                x: 0,
                y: 0,
                width: pane_h,
                height: pane_w,
            };
            self.aspect.size_for(p, self.fit, mon_h, mon_w)
        } else {
            let p = PaneRect {
                x: 0,
                y: 0,
                width: pane_w,
                height: pane_h,
            };
            self.aspect.size_for(p, self.fit, mon_w, mon_h)
        }
    }

    pub fn to_json(&self) -> Json {
        let mut fields = vec![
            ("rect", self.rect.to_json()),
            ("fit", Json::str(self.fit.as_str())),
            ("aspect", Json::str(self.aspect.label())),
            ("z", Json::u64(self.z.into())),
        ];
        if self.keep_picture {
            fields.push(("keep_picture", Json::Bool(true)));
        }
        if self.monitor > 0 {
            fields.push(("monitor", Json::u64(self.monitor.into())));
        }
        if (self.rotation & 3) != 0 {
            fields.push(("rotation", Json::u64(u64::from(self.rotation & 3))));
        }
        Json::obj(fields)
    }

    pub fn from_json(v: &Json) -> Option<PaneSlot> {
        Some(PaneSlot {
            rect: NormRect::from_json(v.get("rect"))?,
            fit: v
                .get_str("fit")
                .and_then(PaneFit::parse)
                .unwrap_or_default(),
            aspect: v
                .get_str("aspect")
                .and_then(VirtualAspect::parse)
                .unwrap_or_default(),
            z: v.get_u8("z").unwrap_or(0),
            keep_picture: v.get_bool("keep_picture").unwrap_or(false),
            monitor: v.get_u8("monitor").unwrap_or(0),
            rotation: v.get_u64("rotation").map(|n| (n & 3) as u8).unwrap_or(0),
        })
    }

    /// Compact shell-safe wire encoding (`x,y,w,h,fit,aspect,z`, with optional `,p` for
    /// keep-picture, `,m<N>` when on monitor `N > 0`, and `,r90`/`,r180`/`,r270` when rotated).
    pub fn encode(&self) -> String {
        let mut s = format!(
            "{},{},{},{},{},{},{}",
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            self.fit.as_str(),
            self.aspect.label(),
            self.z
        );
        if self.keep_picture {
            s.push_str(",p");
        }
        if self.monitor > 0 {
            s.push_str(&format!(",m{}", self.monitor));
        }
        match self.rotation & 3 {
            1 => s.push_str(",r90"),
            2 => s.push_str(",r180"),
            3 => s.push_str(",r270"),
            _ => {}
        }
        s
    }

    pub fn decode(s: &str) -> Option<PaneSlot> {
        let parts: Vec<&str> = s.split(',').collect();
        if parts.len() < 4 || parts.len() > 10 {
            return None;
        }
        let x: u16 = parts[0].parse().ok()?;
        let y: u16 = parts[1].parse().ok()?;
        let w: u16 = parts[2].parse().ok()?;
        let h: u16 = parts[3].parse().ok()?;
        let fit = match parts.get(4) {
            Some(s) => PaneFit::parse(s)?,
            None => PaneFit::default(),
        };
        let aspect = match parts.get(5) {
            Some(s) => VirtualAspect::parse(s)?,
            None => VirtualAspect::default(),
        };
        let z = match parts.get(6) {
            Some(s) => s.parse::<u8>().ok()?,
            None => 0,
        };
        let mut keep_picture = false;
        let mut monitor = 0u8;
        let mut rotation = 0u8;
        for &flag in parts.get(7..).unwrap_or(&[]) {
            if flag == "p" {
                keep_picture = true;
            } else if let Some(m) = flag.strip_prefix('m') {
                monitor = m.parse::<u8>().ok()?;
            } else {
                let r = flag.strip_prefix('r')?;
                rotation = match r {
                    "0" => 0,
                    "90" | "1" => 1,
                    "180" | "2" => 2,
                    "270" | "3" => 3,
                    _ => return None,
                };
            }
        }
        Some(PaneSlot {
            rect: NormRect::clamped(x, y, w, h),
            fit,
            aspect,
            z,
            keep_picture,
            monitor,
            rotation,
        })
    }
}

/// How the screen is shared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutPreset {
    /// One copy, the whole screen.
    Single,
    /// Side by side, left to right.
    Horizontal,
    /// One above the other, top to bottom.
    Vertical,
    /// Quarters (more than four copies: the smallest grid that holds them).
    Grid2x2,
    /// Two side by side above, the rest wide underneath (3 copies: 2 + 1).
    TopTwo,
    /// One wide above, the rest side by side underneath (3 copies: 1 + 2).
    BottomTwo,
    /// Spread players evenly across all connected monitors (one full screen per monitor
    /// when `count <= monitors`, splitting each monitor cleanly when `count > monitors`).
    MultiMonitor,
    /// Resolution-independent custom pane slots (with fit, virtual aspect, monitor, and Z-order).
    Slots(Vec<PaneSlot>),
    /// Legacy raw-pixel custom panes, in order.
    Custom(Vec<PaneRect>),
}

/// `NORM_SCALE` cut into `n` parts that add up to it exactly.
fn split_norm(n: u32, i: u32) -> (u16, u16) {
    let at = |k: u32| (u32::from(NORM_SCALE) * k / n.max(1)) as u16;
    (at(i), at(i + 1) - at(i))
}

/// Normalized `cols` by `rows` grid slots.
fn grid_slots(cols: u32, rows: u32, count: usize) -> Vec<PaneSlot> {
    (0..count as u32)
        .map(|i| {
            let (x, w) = split_norm(cols, i % cols);
            let (y, h) = split_norm(rows, i / cols);
            PaneSlot::new(NormRect { x, y, w, h })
        })
        .collect()
}

/// Normalized two-row layout (`top_n` on top, the rest underneath).
fn two_rows_slots(top_n: u32, count: usize) -> Vec<PaneSlot> {
    let n = count as u32;
    if n == 0 {
        return Vec::new();
    }
    if n <= top_n {
        return grid_slots(n, 1, count);
    }
    let (y0, h0) = split_norm(2, 0);
    let (y1, h1) = split_norm(2, 1);
    let bot_n = n - top_n;
    let mut out = Vec::with_capacity(count);
    for i in 0..top_n {
        let (x, w) = split_norm(top_n, i);
        out.push(PaneSlot::new(NormRect { x, y: y0, w, h: h0 }));
    }
    for j in 0..bot_n {
        let (x, w) = split_norm(bot_n, j);
        out.push(PaneSlot::new(NormRect { x, y: y1, w, h: h1 }));
    }
    out
}

impl LayoutPreset {
    /// Picture-in-Picture slots: player 1 full screen (`z = 0`), players 2+ stacked in
    /// neat corner inset windows (`z = 1+`). Adapts inset dimensions when more than 6
    /// insets are present so up to `MAX_PANES` players remain distinct and legible.
    pub fn pip_slots(count: usize) -> Vec<PaneSlot> {
        let count = count.min(MAX_PANES);
        if count == 0 {
            return Vec::new();
        }
        let mut out = vec![PaneSlot::new(NormRect::FULL)];
        let extras = count - 1;
        if extras == 0 {
            return out;
        }
        let pad: u16 = if extras <= 6 { 250 } else { 150 };
        let rows: u16 = if extras <= 6 {
            2
        } else if extras <= 9 {
            3
        } else {
            4
        };
        let cols: u16 = (extras as u16).div_ceil(rows).max(1);
        let max_w = (NORM_SCALE.saturating_sub(pad * (cols + 1)) / cols).max(NORM_MIN);
        let max_h = (NORM_SCALE.saturating_sub(pad * (rows + 1)) / rows).max(NORM_MIN);
        let inset_w: u16 = if extras <= 6 {
            3_200u16.min(max_w)
        } else {
            2_400u16.min(max_w)
        };
        let inset_h: u16 = if extras <= 6 {
            3_200u16.min(max_h)
        } else {
            2_200u16.min(max_h)
        };
        for i in 1..count {
            let idx = (i - 1) as u16;
            let col = idx / rows;
            let row = idx % rows;
            let x = NORM_SCALE
                .saturating_sub(pad + inset_w)
                .saturating_sub(col.saturating_mul(inset_w + pad));
            let y = if rows == 2 {
                if row == 0 {
                    NORM_SCALE.saturating_sub(pad + inset_h)
                } else {
                    pad
                }
            } else {
                // Anchor bottom-to-top along the right edge so the top-left stays clear.
                NORM_SCALE
                    .saturating_sub(pad + inset_h)
                    .saturating_sub(row.saturating_mul(inset_h + pad))
            };
            out.push(PaneSlot {
                rect: NormRect::clamped(x, y, inset_w, inset_h),
                fit: PaneFit::Fit,
                aspect: VirtualAspect::MatchPane,
                z: i.min(255) as u8,
                keep_picture: false,
                monitor: 0,
                rotation: 0,
            });
        }
        out
    }

    /// Distributes `count` copies evenly across `monitors` displays: each monitor hosts
    /// `count / m` (plus 1 for the first `count % m` monitors), tiling cleanly within
    /// each display (1 = Full, 2 = Horizontal, 3 = TopTwo, 4+ = Grid).
    pub fn per_monitor_slots(count: usize, monitors: usize) -> Vec<PaneSlot> {
        let count = count.min(MAX_PANES);
        if count == 0 {
            return Vec::new();
        }
        let m = monitors.clamp(1, count).min(u8::MAX as usize);
        let base = count / m;
        let extra = count % m;
        let mut out = Vec::with_capacity(count);
        for mon in 0..m {
            let group = base + usize::from(mon < extra);
            let local = match group {
                1 => vec![PaneSlot::new(NormRect::FULL)],
                2 => grid_slots(2, 1, 2),
                3 => two_rows_slots(2, 3),
                g => {
                    let cols = if g <= 4 {
                        2
                    } else {
                        (1..).find(|c: &u32| c * c >= g as u32).unwrap_or(1)
                    };
                    let rows = if g <= 4 { 2 } else { (g as u32).div_ceil(cols) };
                    grid_slots(cols, rows, g)
                }
            };
            for mut slot in local {
                slot.monitor = mon as u8;
                out.push(slot);
            }
        }
        out
    }

    /// Converts this layout into `count` normalized `PaneSlot`s across `monitors` active
    /// displays (clamping any out-of-range slot monitor indices into `0..monitors`).
    pub fn to_slots_for(&self, count: usize, monitors: usize) -> Vec<PaneSlot> {
        let count = count.min(MAX_PANES);
        let max_mon = monitors.max(1).min(u8::MAX as usize) as u8;
        let n = count as u32;
        match self {
            LayoutPreset::Single => vec![PaneSlot::new(NormRect::FULL); count],
            LayoutPreset::Horizontal => grid_slots(n, 1, count),
            LayoutPreset::Vertical => grid_slots(1, n, count),
            LayoutPreset::Grid2x2 => {
                let cols = if count <= 4 {
                    2
                } else {
                    (1..).find(|c: &u32| c * c >= n).unwrap_or(1)
                };
                let rows = if count <= 4 { 2 } else { n.div_ceil(cols) };
                grid_slots(cols, rows, count)
            }
            LayoutPreset::TopTwo => two_rows_slots(2, count),
            LayoutPreset::BottomTwo => two_rows_slots(1, count),
            LayoutPreset::MultiMonitor => Self::per_monitor_slots(count, monitors),
            LayoutPreset::Slots(slots) => (0..count)
                .map(|i| {
                    let mut s = slots
                        .get(i)
                        .copied()
                        .unwrap_or_else(|| PaneSlot::new(NormRect::FULL));
                    if s.monitor >= max_mon {
                        s.monitor = 0;
                    }
                    s
                })
                .collect(),
            LayoutPreset::Custom(_) => vec![PaneSlot::new(NormRect::FULL); count],
        }
    }

    /// Converts this layout into `count` normalized `PaneSlot`s on a single monitor.
    pub fn to_slots(&self, count: usize) -> Vec<PaneSlot> {
        self.to_slots_for(count, 1)
    }

    /// Compact shell-safe string encoding for `LayoutPreset::Slots`:
    /// `slots:x,y,w,h,fit,aspect,z;...`
    pub fn format_slots(slots: &[PaneSlot]) -> String {
        let mut s = String::from("slots:");
        for (i, slot) in slots.iter().take(MAX_PANES).enumerate() {
            if i > 0 {
                s.push(';');
            }
            s.push_str(&slot.encode());
        }
        s
    }

    /// Parses `slots:x,y,w,h,fit,aspect,z;...` into a non-empty `Vec<PaneSlot>`.
    pub fn parse_slots(text: &str) -> Option<Vec<PaneSlot>> {
        let rest = text.trim().strip_prefix("slots:")?;
        if rest.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        for item in rest.split(';') {
            if out.len() >= MAX_PANES {
                return None;
            }
            out.push(PaneSlot::decode(item)?);
        }
        (!out.is_empty()).then_some(out)
    }

    /// The panes for `count` copies on a `screen_w` by `screen_h` screen, one each (at
    /// most `MAX_PANES`). A custom layout with fewer panes than copies gives the rest
    /// the whole screen.
    pub fn compute_panes(&self, screen_w: u32, screen_h: u32, count: usize) -> Vec<PaneRect> {
        let count = count.min(MAX_PANES);
        if let LayoutPreset::Custom(panes) = self {
            let whole = PaneRect {
                x: 0,
                y: 0,
                width: screen_w,
                height: screen_h,
            };
            return (0..count)
                .map(|i| panes.get(i).copied().unwrap_or(whole))
                .collect();
        }
        self.to_slots(count)
            .into_iter()
            .map(|s| s.rect.to_pane_rect(screen_w, screen_h))
            .collect()
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            LayoutPreset::Single => "single",
            LayoutPreset::Horizontal => "horizontal",
            LayoutPreset::Vertical => "vertical",
            LayoutPreset::Grid2x2 => "grid2x2",
            LayoutPreset::TopTwo => "top2",
            LayoutPreset::BottomTwo => "bottom2",
            LayoutPreset::MultiMonitor => "monitors",
            LayoutPreset::Slots(_) => "slots",
            LayoutPreset::Custom(_) => "custom",
        }
    }

    pub fn to_json(&self) -> Json {
        let mut pairs = vec![("kind", Json::str(self.as_str()))];
        match self {
            LayoutPreset::Slots(slots) => pairs.push((
                "slots",
                Json::Arr(slots.iter().map(PaneSlot::to_json).collect()),
            )),
            LayoutPreset::Custom(panes) => pairs.push((
                "panes",
                Json::Arr(panes.iter().map(PaneRect::to_json).collect()),
            )),
            _ => {}
        }
        Json::obj(pairs)
    }

    pub fn from_json(v: &Json) -> Option<LayoutPreset> {
        Some(match v.get("kind").as_str()? {
            "single" => LayoutPreset::Single,
            "horizontal" => LayoutPreset::Horizontal,
            "vertical" => LayoutPreset::Vertical,
            "grid2x2" => LayoutPreset::Grid2x2,
            "top2" => LayoutPreset::TopTwo,
            "bottom2" => LayoutPreset::BottomTwo,
            "monitors" | "multi" | "screens" => LayoutPreset::MultiMonitor,
            "slots" => LayoutPreset::Slots(
                v.get("slots")
                    .as_arr()
                    .iter()
                    .take(MAX_PANES)
                    .map(PaneSlot::from_json)
                    .collect::<Option<_>>()?,
            ),
            "custom" => LayoutPreset::Custom(
                v.get("panes")
                    .as_arr()
                    .iter()
                    .take(MAX_PANES)
                    .map(PaneRect::from_json)
                    .collect::<Option<_>>()?,
            ),
            _ => return None,
        })
    }
}

/// A kind of input device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputDeviceKind {
    Controller,
    KeyboardMouse,
    Wheel,
}

/// `InputAssignment::KeyboardMouse`'s device for every keyboard and mouse together (a
/// split-screen player who plays with the keyboard and mouse, not one of several).
pub const ANY_KEYBOARD: u64 = 0;

/// Which input reaches a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputAssignment {
    /// Everything (one copy, or a player who wants it so).
    All,
    /// Nothing (a copy that's only watched).
    None,
    /// One controller, by its index.
    Controller { index: u32 },
    /// A keyboard and mouse, by device id; `ANY_KEYBOARD`: the PC's keyboards and mice
    /// together, while the copy's pane has the focus.
    KeyboardMouse { device_id: u64 },
    /// A wheel, by device id.
    Wheel { device_id: u64 },
}

impl InputAssignment {
    /// The kind of device it names (None for all or none).
    pub fn kind(&self) -> Option<InputDeviceKind> {
        match self {
            InputAssignment::All | InputAssignment::None => None,
            InputAssignment::Controller { .. } => Some(InputDeviceKind::Controller),
            InputAssignment::KeyboardMouse { .. } => Some(InputDeviceKind::KeyboardMouse),
            InputAssignment::Wheel { .. } => Some(InputDeviceKind::Wheel),
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            InputAssignment::All => json_obj!("kind" => "all"),
            InputAssignment::None => json_obj!("kind" => "none"),
            InputAssignment::Controller { index } => {
                json_obj!("kind" => "controller", "index" => *index)
            }
            InputAssignment::KeyboardMouse { device_id } => {
                json_obj!("kind" => "keyboard_mouse", "device_id" => *device_id)
            }
            InputAssignment::Wheel { device_id } => {
                json_obj!("kind" => "wheel", "device_id" => *device_id)
            }
        }
    }

    pub fn from_json(v: &Json) -> Option<InputAssignment> {
        Some(match v.get_str("kind")? {
            "all" => InputAssignment::All,
            "none" => InputAssignment::None,
            "controller" => InputAssignment::Controller {
                index: v.get_u32("index")?,
            },
            "keyboard_mouse" => InputAssignment::KeyboardMouse {
                device_id: v.get_u64("device_id")?,
            },
            "wheel" => InputAssignment::Wheel {
                device_id: v.get_u64("device_id")?,
            },
            _ => return None,
        })
    }
}

/// One copy's place in a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceSpec {
    pub id: InstanceId,
    /// Its player slot on this PC (0: the first player's identity and saves).
    pub slot: u32,
    /// A name to play under instead of the slot's own.
    pub identity_override: Option<String>,
    /// Where its window goes; None leaves the window alone.
    pub pane: Option<PaneRect>,
    /// The screen size the game is told it has (None: the real one).
    pub virtual_width: Option<u32>,
    pub virtual_height: Option<u32>,
    /// The DPI the game is told (None: the real one).
    pub dpi: Option<u32>,
    /// The game is told it has the focus while another copy has it.
    pub focus_spoof: bool,
    /// Its frames are captured for a compositor (`shm::FLAG_COMPOSITOR_OUT`).
    pub compositor_capture: bool,
    pub input_assignment: InputAssignment,
}

impl InstanceSpec {
    /// A copy that's alone on the screen: no pane, no spoofing, all input.
    pub fn solo(id: InstanceId, slot: u32) -> InstanceSpec {
        InstanceSpec {
            id,
            slot,
            identity_override: None,
            pane: None,
            virtual_width: None,
            virtual_height: None,
            dpi: None,
            focus_spoof: false,
            compositor_capture: false,
            input_assignment: InputAssignment::All,
        }
    }

    pub fn to_json(&self) -> Json {
        json_obj!(
            "id" => self.id.0,
            "slot" => self.slot,
            "identity_override" => self.identity_override.as_deref(),
            "pane" => self.pane.as_ref().map_or(Json::Null, PaneRect::to_json),
            "virtual_width" => self.virtual_width,
            "virtual_height" => self.virtual_height,
            "dpi" => self.dpi,
            "focus_spoof" => self.focus_spoof,
            "compositor_capture" => self.compositor_capture,
            "input_assignment" => self.input_assignment.to_json(),
        )
    }

    /// A spec, or None when its id or slot is missing or a field is malformed. Fields an
    /// older launcher didn't write take `solo`'s values.
    pub fn from_json(v: &Json) -> Option<InstanceSpec> {
        let pane = match v.get("pane") {
            Json::Null => None,
            p => Some(PaneRect::from_json(p)?),
        };
        let input_assignment = match v.get("input_assignment") {
            Json::Null => InputAssignment::All,
            a => InputAssignment::from_json(a)?,
        };
        Some(InstanceSpec {
            id: InstanceId(v.get_u32("id")?),
            slot: v.get_u32("slot")?,
            identity_override: v
                .get_str("identity_override")
                .map(|s| s.chars().take(MAX_IDENTITY).collect()),
            pane,
            virtual_width: v.get_opt_u32("virtual_width")?,
            virtual_height: v.get_opt_u32("virtual_height")?,
            dpi: v.get_opt_u32("dpi")?,
            focus_spoof: v.get_bool("focus_spoof").unwrap_or(false),
            compositor_capture: v.get_bool("compositor_capture").unwrap_or(false),
            input_assignment,
        })
    }

    /// The spec in `PEERPARTY_INSTANCE`, if there's a valid one.
    pub fn from_env() -> Option<InstanceSpec> {
        let text = std::env::var(crate::env::INSTANCE).ok()?;
        InstanceSpec::from_json(&Json::parse(&text)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, width: u32, height: u32) -> PaneRect {
        PaneRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn panes_tile_the_screen() {
        assert_eq!(
            LayoutPreset::Single.compute_panes(1920, 1080, 1),
            [r(0, 0, 1920, 1080)]
        );
        assert_eq!(
            LayoutPreset::Horizontal.compute_panes(1920, 1080, 2),
            [r(0, 0, 960, 1080), r(960, 0, 960, 1080)]
        );
        assert_eq!(
            LayoutPreset::Vertical.compute_panes(1920, 1080, 2),
            [r(0, 0, 1920, 540), r(0, 540, 1920, 540)]
        );
        // Odd sizes: the parts still add up to the whole.
        let three = LayoutPreset::Horizontal.compute_panes(1000, 600, 3);
        assert_eq!(
            three,
            [r(0, 0, 333, 600), r(333, 0, 334, 600), r(667, 0, 333, 600)]
        );
        assert_eq!(
            LayoutPreset::Grid2x2.compute_panes(1920, 1080, 4),
            [
                r(0, 0, 960, 540),
                r(960, 0, 960, 540),
                r(0, 540, 960, 540),
                r(960, 540, 960, 540)
            ]
        );
        assert_eq!(
            LayoutPreset::Grid2x2.compute_panes(1920, 1080, 3).len(),
            3,
            "a quarter stays empty"
        );
        assert_eq!(
            LayoutPreset::TopTwo.compute_panes(1920, 1080, 3),
            [r(0, 0, 960, 540), r(960, 0, 960, 540), r(0, 540, 1920, 540)]
        );
        assert_eq!(
            LayoutPreset::BottomTwo.compute_panes(1920, 1080, 3),
            [
                r(0, 0, 1920, 540),
                r(0, 540, 960, 540),
                r(960, 540, 960, 540)
            ]
        );
        assert_eq!(
            LayoutPreset::TopTwo.compute_panes(1920, 1080, 2),
            [r(0, 0, 960, 1080), r(960, 0, 960, 1080)]
        );
        assert_eq!(
            LayoutPreset::BottomTwo.compute_panes(1920, 1080, 2),
            [r(0, 0, 1920, 540), r(0, 540, 1920, 540)]
        );
        let five = LayoutPreset::Grid2x2.compute_panes(900, 900, 5);
        assert_eq!(five.len(), 5);
        assert_eq!(five[4], r(300, 450, 300, 450), "3x2 cells");
        let custom = LayoutPreset::Custom(vec![r(10, 10, 100, 100)]);
        assert_eq!(
            custom.compute_panes(1920, 1080, 2),
            [r(10, 10, 100, 100), r(0, 0, 1920, 1080)]
        );
        assert!(
            LayoutPreset::Horizontal
                .compute_panes(1920, 1080, 0)
                .is_empty()
        );
        assert_eq!(
            LayoutPreset::Horizontal
                .compute_panes(1920, 1080, 1000)
                .len(),
            MAX_PANES
        );
        assert_eq!(
            LayoutPreset::Vertical.compute_panes(0, 0, 2),
            [r(0, 0, 0, 0), r(0, 0, 0, 0)]
        );
        for l in [
            LayoutPreset::Single,
            LayoutPreset::Horizontal,
            LayoutPreset::Vertical,
            LayoutPreset::Grid2x2,
            LayoutPreset::TopTwo,
            LayoutPreset::BottomTwo,
            custom,
        ] {
            assert_eq!(LayoutPreset::from_json(&l.to_json()), Some(l));
        }
        assert_eq!(
            LayoutPreset::from_json(&Json::parse(r#"{"kind":"spiral"}"#).unwrap()),
            None
        );

        // Normalized slots: resolution-independent, zero-seam edge rounding, fit/aspect/z.
        let slots = vec![
            PaneSlot {
                rect: NormRect::clamped(0, 0, 6000, 10_000),
                fit: PaneFit::Fill,
                aspect: VirtualAspect::Ratio { num: 16, den: 9 },
                z: 0,
                keep_picture: false,
                monitor: 0,
                rotation: 0,
            },
            PaneSlot {
                rect: NormRect::clamped(6000, 0, 4000, 10_000),
                fit: PaneFit::Fit,
                aspect: VirtualAspect::MatchPane,
                z: 1,
                keep_picture: true,
                monitor: 0,
                rotation: 0,
            },
        ];
        let preset = LayoutPreset::Slots(slots.clone());
        let p = preset.compute_panes(1920, 1080, 2);
        assert_eq!(
            p[0].x + p[0].width as i32,
            p[1].x,
            "adjacent panes share exact boundary"
        );
        assert_eq!(p[0].width + p[1].width, 1920);
        assert_eq!(LayoutPreset::from_json(&preset.to_json()), Some(preset));
        let wire = LayoutPreset::format_slots(&slots);
        assert_eq!(LayoutPreset::parse_slots(&wire), Some(slots));
        assert_eq!(LayoutPreset::parse_slots("slots:"), None);
        assert_eq!(LayoutPreset::parse_slots("bad"), None);
        let pip = LayoutPreset::pip_slots(3);
        assert_eq!(pip.len(), 3);
        assert_eq!(pip[0].rect, NormRect::FULL);
        assert!(pip[1].z > pip[0].z && pip[2].z > pip[1].z);
        // VirtualAspect sizing: 16:9 inside a tall 960x1080 pane fits to 960x540, and
        // in Fill mode covers up to monitor width (1920x1080).
        let tall = r(0, 0, 960, 1080);
        let aspect169 = VirtualAspect::Ratio { num: 16, den: 9 };
        assert_eq!(
            aspect169.size_for(tall, PaneFit::Fit, 1920, 1080),
            (960, 540)
        );
        assert_eq!(
            aspect169.size_for(tall, PaneFit::Fill, 1920, 1080),
            (1920, 1080)
        );
        assert_eq!(scale_dimensions(1920, 1080, 100), (1920, 1080));
        assert_eq!(scale_dimensions(1920, 1080, 0), (1920, 1080));
        assert_eq!(scale_dimensions(1920, 1080, 75), (1440, 810));
        assert_eq!(scale_dimensions(960, 1080, 50), (480, 540));
        assert_eq!(scale_dimensions(960, 540, 67), (642, 362));
        assert_eq!(
            scale_dimensions(300, 180, 50),
            (300, 180),
            "never shrinks below safe floor when already small"
        );
        assert_eq!(auto_low_power_render_scale_for(1280, 800, 1), 100);
        assert_eq!(
            scale_dimensions_for(1280, 800, RENDER_SCALE_AUTO, 1),
            (1280, 800)
        );
        assert_eq!(auto_low_power_render_scale_for(1920, 1080, 1), 67);
        assert_eq!(auto_low_power_render_scale(3840, 2160), 33);
        assert_eq!(auto_low_power_render_scale(2560, 1440), 40);
        assert_eq!(auto_low_power_render_scale(1920, 1080), 50);
        assert_eq!(auto_low_power_render_scale(1280, 800), 75);
        assert_eq!(auto_low_power_render_scale(960, 540), 100);
        assert_eq!(scale_dimensions(3840, 2160, RENDER_SCALE_AUTO), (1280, 720));
        assert_eq!(scale_dimensions(2560, 1440, RENDER_SCALE_AUTO), (1024, 576));
        assert_eq!(scale_dimensions(1920, 1080, RENDER_SCALE_AUTO), (960, 540));
        assert_eq!(scale_dimensions(1280, 800, RENDER_SCALE_AUTO), (960, 600));
        assert_eq!(scale_dimensions(3840, 2160, 33), (1280, 720));
        assert_eq!(auto_low_power_render_scale_for(1280, 800, 4), 67);
        assert_eq!(
            scale_dimensions_for(1280, 800, RENDER_SCALE_AUTO, 4),
            (858, 536)
        );
        assert_eq!(auto_low_power_render_scale_for(1920, 1080, 4), 40);
        assert_eq!(
            scale_dimensions_for(1920, 1080, RENDER_SCALE_AUTO, 4),
            (768, 432)
        );
        assert_eq!(auto_low_power_render_scale_for(2560, 1440, 4), 33);
        assert_eq!(auto_low_power_render_scale_for(640, 400, 4), 100);
    }

    #[test]
    fn specs_round_trip_and_read_forgivingly() {
        let mut spec = InstanceSpec::solo(InstanceId(1), 1);
        assert_eq!(InstanceSpec::from_json(&spec.to_json()), Some(spec.clone()));
        spec.identity_override = Some("Player Two".into());
        spec.pane = Some(r(-1920, 0, 960, 1080));
        spec.virtual_width = Some(960);
        spec.virtual_height = Some(1080);
        spec.dpi = Some(144);
        spec.focus_spoof = true;
        spec.compositor_capture = true;
        for input in [
            InputAssignment::None,
            InputAssignment::Controller { index: 3 },
            InputAssignment::KeyboardMouse {
                device_id: u64::MAX,
            },
            InputAssignment::Wheel {
                device_id: 76561198012345679,
            },
        ] {
            spec.input_assignment = input;
            let text = spec.to_json().to_string();
            assert_eq!(
                InstanceSpec::from_json(&Json::parse(&text).unwrap()),
                Some(spec.clone()),
                "{text}"
            );
        }
        assert_eq!(
            InputAssignment::Wheel { device_id: 1 }.kind(),
            Some(InputDeviceKind::Wheel)
        );
        assert_eq!(InputAssignment::All.kind(), None);
        // The least a launcher writes.
        assert_eq!(
            InstanceSpec::from_json(&Json::parse(r#"{"id":2,"slot":0}"#).unwrap()),
            Some(InstanceSpec::solo(InstanceId(2), 0))
        );
        for bad in [
            r#"{"slot":0}"#,
            r#"{"id":1,"slot":-1}"#,
            r#"{"id":1,"slot":0,"dpi":"x"}"#,
            r#"{"id":1,"slot":0,"pane":{"x":0}}"#,
            r#"{"id":1,"slot":0,"input_assignment":{"kind":"wheel"}}"#,
            r#"{"id":4294967296,"slot":0}"#,
        ] {
            assert_eq!(
                InstanceSpec::from_json(&Json::parse(bad).unwrap()),
                None,
                "{bad}"
            );
        }
        let long = format!(
            r#"{{"id":1,"slot":0,"identity_override":"{}"}}"#,
            "x".repeat(10_000)
        );
        assert_eq!(
            InstanceSpec::from_json(&Json::parse(&long).unwrap())
                .unwrap()
                .identity_override
                .unwrap()
                .len(),
            MAX_IDENTITY
        );
    }

    #[test]
    fn scale_dimensions_does_not_panic_on_unit_dimensions() {
        assert_eq!(scale_dimensions(1, 1080, 75), (1, 810));
        assert_eq!(scale_dimensions(1920, 1, 75), (1440, 1));
        assert_eq!(scale_dimensions(1, 1, 50), (1, 1));
        assert_eq!(
            scale_dimensions(1280, 801, 100),
            (1280, 800),
            "odd native height snaps to even"
        );
        assert_eq!(scale_dimensions(1, 801, 100), (1, 800));
        assert_eq!(scale_dimensions(0, 0, 100), (0, 0));
    }

    #[test]
    fn multi_monitor_slots_and_wire_format_round_trip() {
        // Legacy slot strings (no ,mN) default to monitor 0.
        let legacy = LayoutPreset::parse_slots(
            "slots:0,0,5000,10000,fit,match,0;5000,0,5000,10000,fill,16:9,1,p",
        )
        .unwrap();
        assert_eq!(legacy[0].monitor, 0);
        assert_eq!(legacy[1].monitor, 0);
        assert!(legacy[1].keep_picture);
        assert!(
            !legacy[0].encode().ends_with(",m0"),
            "monitor 0 omits ,m0 suffix for backward compatibility"
        );

        // Secondary monitor round-trips through both compact wire format and JSON.
        let s1 = PaneSlot {
            rect: NormRect::FULL,
            fit: PaneFit::Fill,
            aspect: VirtualAspect::Ratio { num: 16, den: 9 },
            z: 2,
            keep_picture: true,
            monitor: 1,
            rotation: 0,
        };
        let s2 = PaneSlot::on_monitor(NormRect::clamped(0, 0, 5000, 10_000), 2);
        let wire = LayoutPreset::format_slots(&[s1, s2]);
        assert!(wire.contains(",p,m1") && wire.contains(",m2"), "{wire}");
        assert_eq!(LayoutPreset::parse_slots(&wire), Some(vec![s1, s2]));
        let preset = LayoutPreset::Slots(vec![s1, s2]);
        assert_eq!(LayoutPreset::from_json(&preset.to_json()), Some(preset));
        assert_eq!(
            LayoutPreset::from_json(&LayoutPreset::MultiMonitor.to_json()),
            Some(LayoutPreset::MultiMonitor)
        );

        // Per-monitor distribution: 2p/2m -> 1 full each; 3p/2m -> 2 on m0 + 1 full on m1; 4p/2m -> 2+2.
        let two_two = LayoutPreset::per_monitor_slots(2, 2);
        assert_eq!((two_two[0].monitor, two_two[0].rect), (0, NormRect::FULL));
        assert_eq!((two_two[1].monitor, two_two[1].rect), (1, NormRect::FULL));

        let three_two = LayoutPreset::per_monitor_slots(3, 2);
        assert_eq!(
            three_two.iter().map(|s| s.monitor).collect::<Vec<_>>(),
            vec![0, 0, 1]
        );
        assert_eq!(three_two[2].rect, NormRect::FULL);

        let four_two = LayoutPreset::per_monitor_slots(4, 2);
        assert_eq!(
            four_two.iter().map(|s| s.monitor).collect::<Vec<_>>(),
            vec![0, 0, 1, 1]
        );

        // Clamping when fewer monitors are connected than saved slots reference.
        let clamped = LayoutPreset::Slots(vec![s1, s2]).to_slots_for(2, 2);
        assert_eq!((clamped[0].monitor, clamped[1].monitor), (1, 0));

        // 16-player PiP produces distinct non-colliding inset positions.
        let pip16 = LayoutPreset::pip_slots(16);
        assert_eq!(pip16.len(), 16);
        assert_eq!(pip16[0].rect, NormRect::FULL);
        let uniq: std::collections::HashSet<(u16, u16)> =
            pip16[1..].iter().map(|s| (s.rect.x, s.rect.y)).collect();
        assert_eq!(
            uniq.len(),
            15,
            "all 15 PiP insets should have distinct coordinates"
        );
    }

    #[test]
    fn pane_rotation_wire_json_virtual_size_and_input_mapping() {
        let mut s = PaneSlot::on_monitor(NormRect::clamped(0, 0, 5000, 10_000), 1);
        assert_eq!(s.rotation, 0);
        assert!(!s.is_quarter_turn());
        assert_eq!(s.virtual_size_for(960, 1080, 1920, 1080), (960, 1080));
        s.rotate_cw();
        assert_eq!(
            (s.rotation, s.rotation_degrees(), s.is_quarter_turn()),
            (1, 90, true)
        );
        assert_eq!(s.virtual_size_for(960, 1080, 1920, 1080), (1080, 960));
        let mut fill_16_9 = s;
        fill_16_9.fit = PaneFit::Fill;
        fill_16_9.aspect = VirtualAspect::Ratio { num: 16, den: 9 };
        assert_eq!(
            fill_16_9.virtual_size_for(960, 1080, 1920, 1080),
            (1080, 608)
        );
        let wire = s.encode();
        assert!(wire.ends_with(",m1,r90"), "{wire}");
        assert_eq!(PaneSlot::decode(&wire), Some(s));
        assert_eq!(PaneSlot::from_json(&s.to_json()), Some(s));

        s.rotate_cw();
        assert_eq!(s.rotation_degrees(), 180);
        assert!(!s.is_quarter_turn());
        assert!(s.encode().ends_with(",m1,r180"));
        assert_eq!(PaneSlot::decode(&s.encode()), Some(s));

        s.rotate_cw();
        assert_eq!(s.rotation_degrees(), 270);
        assert!(s.is_quarter_turn());
        assert!(s.encode().ends_with(",m1,r270"));
        assert_eq!(PaneSlot::decode(&s.encode()), Some(s));

        s.rotate_cw();
        assert_eq!(s.rotation, 0);
        assert!(!s.encode().contains(",r"));

        // Screen top-right (1, 0) maps to source top-left (0, 0) under 90° CW rotation.
        assert_eq!(PaneSlot::rotate_uv(1.0, 0.0, 1), (0.0, 0.0));
        assert_eq!(PaneSlot::rotate_uv(0.0, 1.0, 3), (0.0, 0.0));
        assert_eq!(PaneSlot::rotate_uv(1.0, 1.0, 2), (0.0, 0.0));
        // Relative mouse deltas rotate consistently with UV Jacobian.
        assert_eq!(PaneSlot::rotate_delta(10, 4, 1), (4, -10));
        assert_eq!(PaneSlot::rotate_delta(10, 4, 2), (-10, -4));
        assert_eq!(PaneSlot::rotate_delta(10, 4, 3), (-4, 10));
        assert_eq!(
            PaneSlot::rotate_delta(i32::MIN, i32::MIN, 2),
            (i32::MAX, i32::MAX)
        );
    }
}
