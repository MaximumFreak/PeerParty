//! More than one copy of a game on one screen: what the launcher tells each copy about
//! its place (`InstanceSpec`, in `PEERPARTY_INSTANCE` as JSON), and how a screen is cut
//! into panes for them.

use crate::json::{Json, json_obj};

mod layout;

pub use layout::{ANY_KEYBOARD, InputAssignment, InputDeviceKind, InstanceSpec, LayoutPreset};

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
    /// Left edge in screen pixels.
    pub x: i32,
    /// Top edge in screen pixels.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl PaneRect {
    /// Serializes this rectangle as JSON.
    pub fn to_json(&self) -> Json {
        json_obj! { "x" => self.x, "y" => self.y, "width" => self.width, "height" => self.height }
    }

    /// Parses a [`PaneRect`] from JSON.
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
    /// Left edge in basis points (`0..=NORM_SCALE`).
    pub x: u16,
    /// Top edge in basis points (`0..=NORM_SCALE`).
    pub y: u16,
    /// Width in basis points (`NORM_MIN..=NORM_SCALE`).
    pub w: u16,
    /// Height in basis points (`NORM_MIN..=NORM_SCALE`).
    pub h: u16,
}

impl NormRect {
    /// Full-monitor rectangle covering `0..=NORM_SCALE` on both axes.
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

    /// Right edge (`x + w`) clamped to `NORM_SCALE`.
    pub fn right(self) -> u16 {
        self.x.saturating_add(self.w).min(NORM_SCALE)
    }

    /// Bottom edge (`y + h`) clamped to `NORM_SCALE`.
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

    /// Serializes this normalized rectangle as JSON.
    pub fn to_json(&self) -> Json {
        json_obj! { "x" => self.x, "y" => self.y, "w" => self.w, "h" => self.h }
    }

    /// Parses and clamps a [`NormRect`] from JSON.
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
    /// Wire name for this fit mode.
    pub fn as_str(self) -> &'static str {
        match self {
            PaneFit::Fit => "fit",
            PaneFit::Fill => "fill",
            PaneFit::Stretch => "stretch",
        }
    }

    /// Parses a fit mode name (`fit`, `fill`/`crop`, `stretch`).
    pub fn parse(s: &str) -> Option<PaneFit> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("fit") {
            Some(PaneFit::Fit)
        } else if s.eq_ignore_ascii_case("fill") || s.eq_ignore_ascii_case("crop") {
            Some(PaneFit::Fill)
        } else if s.eq_ignore_ascii_case("stretch") {
            Some(PaneFit::Stretch)
        } else {
            None
        }
    }

    /// Cycles to the next fit mode (`Fit -> Fill -> Stretch -> Fit`).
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
    Ratio {
        /// Horizontal aspect ratio component.
        num: u16,
        /// Vertical aspect ratio component.
        den: u16,
    },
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

    /// Display/wire label (`"match"` or `"num:den"`).
    pub fn label(self) -> String {
        match self {
            VirtualAspect::MatchPane => "match".into(),
            VirtualAspect::Ratio { num, den } => format!("{num}:{den}"),
        }
    }

    /// Parses an aspect ratio label (`"match"`, `"auto"`, empty, or `"num:den"`).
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

    /// Cycles to the next preset in [`VirtualAspect::PRESETS`].
    pub fn next(self) -> VirtualAspect {
        let i = Self::PRESETS
            .iter()
            .position(|&a| a == self)
            .map_or(0, |i| (i + 1) % Self::PRESETS.len());
        Self::PRESETS.get(i).copied().unwrap_or(self)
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
    /// Normalized rectangle within the output monitor.
    pub rect: NormRect,
    /// How game frames fit within `rect`.
    pub fit: PaneFit,
    /// Virtual aspect ratio reported to the game.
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
    /// Creates a default [`PaneSlot`] for `rect` on monitor 0.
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

    /// Serializes this slot as JSON.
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

    /// Parses a [`PaneSlot`] from JSON.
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
            use std::fmt::Write as _;
            let _ = write!(s, ",m{}", self.monitor);
        }
        match self.rotation & 3 {
            1 => s.push_str(",r90"),
            2 => s.push_str(",r180"),
            3 => s.push_str(",r270"),
            _ => {}
        }
        s
    }

    /// Parses a compact wire-encoded [`PaneSlot`] string.
    pub fn decode(s: &str) -> Option<PaneSlot> {
        let mut parts = s.split(',');
        let x: u16 = parts.next()?.parse().ok()?;
        let y: u16 = parts.next()?.parse().ok()?;
        let w: u16 = parts.next()?.parse().ok()?;
        let h: u16 = parts.next()?.parse().ok()?;
        let fit = match parts.next() {
            Some(s) => PaneFit::parse(s)?,
            None => PaneFit::default(),
        };
        let aspect = match parts.next() {
            Some(s) => VirtualAspect::parse(s)?,
            None => VirtualAspect::default(),
        };
        let z = match parts.next() {
            Some(s) => s.parse::<u8>().ok()?,
            None => 0,
        };
        let mut keep_picture = false;
        let mut monitor = 0u8;
        let mut rotation = 0u8;
        let mut flag_count = 0usize;
        for flag in parts {
            flag_count += 1;
            if flag_count > 3 {
                return None;
            }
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

#[cfg(test)]
mod tests;
