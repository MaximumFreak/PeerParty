//! Layout presets, input assignments, and per-instance specifications.

use crate::json::{Json, json_obj};

use super::{
    InstanceId, MAX_IDENTITY, MAX_PANES, NORM_MIN, NORM_SCALE, NormRect, PaneFit, PaneRect,
    PaneSlot, VirtualAspect,
};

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
            LayoutPreset::Slots(slots) => {
                let mut clamped = false;
                let mut out: Vec<PaneSlot> = (0..count)
                    .map(|i| {
                        let mut s = slots
                            .get(i)
                            .copied()
                            .unwrap_or_else(|| PaneSlot::new(NormRect::FULL));
                        if s.monitor >= max_mon {
                            s.monitor = 0;
                            clamped = true;
                        }
                        s
                    })
                    .collect();
                // If clamping out-of-range monitor indices onto Monitor 0 caused multiple
                // panes to share Monitor 0 (e.g., saved multi-monitor or Companion slots
                // launched with fewer displays), re-tile Monitor 0 so full-screen panes
                // never stack invisibly on top of each other.
                if clamped {
                    let on_zero: Vec<usize> = out
                        .iter()
                        .enumerate()
                        .filter_map(|(i, s)| (s.monitor == 0).then_some(i))
                        .collect();
                    if on_zero.len() >= 2 {
                        let tiled = match on_zero.len() {
                            2 => grid_slots(2, 1, 2),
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
                        for (idx, tile) in on_zero.into_iter().zip(tiled) {
                            out[idx].rect = tile.rect;
                            out[idx].z = tile.z;
                        }
                    }
                }
                out
            }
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

    /// Wire name for this layout preset.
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

    /// Serializes this layout preset as JSON.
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

    /// Parses a [`LayoutPreset`] from JSON.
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
    /// Gamepad or controller.
    Controller,
    /// Keyboard and mouse pair.
    KeyboardMouse,
    /// Racing wheel.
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
    Controller {
        /// Controller index.
        index: u32,
    },
    /// A keyboard and mouse, by device id; `ANY_KEYBOARD`: the PC's keyboards and mice
    /// together, while the copy's pane has the focus.
    KeyboardMouse {
        /// Raw input device identifier (`ANY_KEYBOARD` for all devices).
        device_id: u64,
    },
    /// A wheel, by device id.
    Wheel {
        /// Racing wheel device identifier.
        device_id: u64,
    },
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

    /// Serializes this input assignment as JSON.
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

    /// Parses an [`InputAssignment`] from JSON.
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
    /// Identifier of this game copy within the session.
    pub id: InstanceId,
    /// Its player slot on this PC (0: the first player's identity and saves).
    pub slot: u32,
    /// A name to play under instead of the slot's own.
    pub identity_override: Option<String>,
    /// Where its window goes; None leaves the window alone.
    pub pane: Option<PaneRect>,
    /// The virtual screen width reported to the game (`None`: real width).
    pub virtual_width: Option<u32>,
    /// The virtual screen height reported to the game (`None`: real height).
    pub virtual_height: Option<u32>,
    /// The DPI the game is told (None: the real one).
    pub dpi: Option<u32>,
    /// The game is told it has the focus while another copy has it.
    pub focus_spoof: bool,
    /// Its frames are captured for a compositor (`shm::FLAG_COMPOSITOR_OUT`).
    pub compositor_capture: bool,
    /// Input device assignment routed to this copy.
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

    /// Serializes this instance specification as JSON.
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
