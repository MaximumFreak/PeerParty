//! Composable per-instance input binding types for split-screen sessions.

use peerparty_protocol::session::{ANY_KEYBOARD, InputAssignment};

/// How a single physical keyboard or mouse is routed to a split-screen instance.
/// Keyboard and Mouse are completely independent so players can either pair them on
/// one instance OR split them across different instances (e.g., Keyboard 1 in Instance 1
/// and Mouse 1 in Instance 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KbmDeviceBinding {
    /// No device of this kind reaches this instance (blocks focus-stealing).
    None,
    /// Follows shared focus (click-to-focus / Ctrl+Alt+1..9) when not pinned elsewhere.
    #[default]
    Shared,
    /// Dedicated to one specific physical device (`kbm_device_key`).
    Pinned(u64),
}

/// One controller port inside a split-screen instance (`port 0` = P1 in-game, etc.).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PadPortBinding {
    /// Claims next unused controller on press (or boot pre-seated when unambiguous).
    #[default]
    Auto,
    /// Explicit controller seat (pre-seated at boot whenever unambiguous).
    AnyPad,
    /// Pinned to a specific physical controller (`xinput:N`, `wgi:HEX`, `hid:HEX`).
    Pinned(crate::DevicePin),
}

/// Top-level input mode for one split-screen instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InstanceInputMode {
    /// Zero-config default: 1 dynamic pad seat + shared KB/M while focused.
    #[default]
    Auto,
    /// Explicitly composed bindings (`keyboard`, `mouse`, `pads`).
    Custom,
    /// Watch-only copy (all input blocked).
    WatchOnly,
}

/// Complete composable input profile for one split-screen instance: independent keyboard
/// binding, independent mouse binding, and `0..=8` ordered controller ports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceInputs {
    /// Top-level input mode for the instance.
    pub mode: InstanceInputMode,
    /// Keyboard routing policy for the instance.
    pub keyboard: KbmDeviceBinding,
    /// Mouse routing policy for the instance.
    pub mouse: KbmDeviceBinding,
    /// Ordered controller port bindings (`port 0` = P1 in-game).
    pub pads: Vec<PadPortBinding>,
}

impl Default for InstanceInputs {
    fn default() -> Self {
        Self::auto()
    }
}

impl InstanceInputs {
    /// Returns the default auto profile (1 dynamic pad seat + shared KB/M while focused).
    pub fn auto() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Auto,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::Auto],
        }
    }

    /// Returns `true` if this profile equals the default [`Self::auto`] profile.
    pub fn is_auto(&self) -> bool {
        self.mode == InstanceInputMode::Auto
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
            && self.pads.as_slice() == [PadPortBinding::Auto]
    }

    /// Returns a custom profile using shared keyboard and mouse with no controller ports.
    pub fn kbm() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: Vec::new(),
        }
    }

    /// Returns a custom profile with one explicit controller port and shared KB/M fallback.
    pub fn controller() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::AnyPad],
        }
    }

    /// Returns a custom profile pinned to a single physical controller `pin`.
    pub fn device(pin: crate::DevicePin) -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::Pinned(pin)],
        }
    }

    /// Returns a watch-only profile that blocks all keyboard, mouse, and controller input.
    pub fn watch_only() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::WatchOnly,
            keyboard: KbmDeviceBinding::None,
            mouse: KbmDeviceBinding::None,
            pads: Vec::new(),
        }
    }

    /// Whether this instance is dedicated to keyboard and/or mouse (shared or pinned) with no pads.
    pub fn is_kbm_only(&self) -> bool {
        self.mode != InstanceInputMode::WatchOnly
            && self.pads.is_empty()
            && (self.keyboard != KbmDeviceBinding::None || self.mouse != KbmDeviceBinding::None)
    }

    /// Whether this instance explicitly pins a physical keyboard or mouse.
    pub fn has_pinned_kbm(&self) -> bool {
        matches!(self.keyboard, KbmDeviceBinding::Pinned(_))
            || matches!(self.mouse, KbmDeviceBinding::Pinned(_))
    }

    /// Whether this instance explicitly claims shared KB/M (classic `kbm` or `kbm+...`).
    pub fn wants_shared_kbm_focus(&self) -> bool {
        self.mode == InstanceInputMode::Custom
            && self.pads.is_empty()
            && (self.keyboard == KbmDeviceBinding::Shared || self.mouse == KbmDeviceBinding::Shared)
    }

    /// Canonical `+`-joined CLI/JSON token representation (identical to legacy single
    /// tokens `"auto"`, `"kbm"`, `"pad"`, `"xinput:0"`, etc. whenever representable).
    pub fn to_token(&self) -> String {
        if self.mode == InstanceInputMode::WatchOnly {
            return "none".into();
        }
        if self.mode == InstanceInputMode::Auto
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
            && self.pads.as_slice() == [PadPortBinding::Auto]
        {
            return "auto".into();
        }
        if self.keyboard == KbmDeviceBinding::Shared && self.mouse == KbmDeviceBinding::Shared {
            match self.pads.as_slice() {
                [] => return "kbm".into(),
                [PadPortBinding::AnyPad] => return "pad".into(),
                [PadPortBinding::Pinned(pin)] => return pin.to_token(),
                _ => {}
            }
        }
        let mut parts: Vec<String> = Vec::new();
        match (self.keyboard, self.mouse) {
            (KbmDeviceBinding::Shared, KbmDeviceBinding::Shared) => parts.push("kbm".into()),
            (KbmDeviceBinding::None, KbmDeviceBinding::None) => {
                parts.push("nokbm".into());
            }
            (kb, ms) => {
                match kb {
                    KbmDeviceBinding::Pinned(k) => parts.push(format!("kb:{k:016x}")),
                    KbmDeviceBinding::Shared => parts.push("kb:shared".into()),
                    KbmDeviceBinding::None => {}
                }
                match ms {
                    KbmDeviceBinding::Pinned(m) => parts.push(format!("mouse:{m:016x}")),
                    KbmDeviceBinding::Shared => parts.push("mouse:shared".into()),
                    KbmDeviceBinding::None => {}
                }
            }
        }
        for p in self
            .pads
            .iter()
            .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
        {
            match *p {
                PadPortBinding::Auto => parts.push("auto".into()),
                PadPortBinding::AnyPad => parts.push("pad".into()),
                PadPortBinding::Pinned(pin) => parts.push(pin.to_token()),
            }
        }
        if parts.is_empty() {
            "nokbm".into()
        } else {
            parts.join("+")
        }
    }

    /// Parses a single or compound `+`-joined token string into `InstanceInputs`.
    pub fn parse(raw: &str) -> Option<InstanceInputs> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.is_empty() || lower == "auto" {
            return Some(InstanceInputs::auto());
        }
        if lower == "none" || lower == "watch" {
            return Some(InstanceInputs::watch_only());
        }
        if !trimmed.contains('+') {
            match lower.as_str() {
                "kbm" | "keyboard" | "mouse" => return Some(InstanceInputs::kbm()),
                "pad" | "controller" | "gamepad" => return Some(InstanceInputs::controller()),
                "nokbm" => {
                    return Some(InstanceInputs {
                        mode: InstanceInputMode::Custom,
                        keyboard: KbmDeviceBinding::None,
                        mouse: KbmDeviceBinding::None,
                        pads: Vec::new(),
                    });
                }
                _ => {}
            }
            if let Some(pin) = crate::DevicePin::parse(trimmed) {
                return Some(InstanceInputs::device(pin));
            }
        }
        let mut kb: Option<KbmDeviceBinding> = None;
        let mut ms: Option<KbmDeviceBinding> = None;
        let mut pads: Vec<PadPortBinding> = Vec::new();
        let mut saw_kbm_part = false;
        let mut saw_nokbm = false;
        let mut pl = lower;
        for part in trimmed.split('+') {
            let p = part.trim();
            pl.clear();
            pl.push_str(p);
            pl.make_ascii_lowercase();
            if pl.is_empty() {
                return None;
            }
            match pl.as_str() {
                "auto" => {
                    if pads.len() >= peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE {
                        return None;
                    }
                    pads.push(PadPortBinding::Auto);
                }
                "pad" | "controller" | "gamepad" => {
                    if pads.len() >= peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE {
                        return None;
                    }
                    pads.push(PadPortBinding::AnyPad);
                }
                "kbm" => {
                    kb = Some(KbmDeviceBinding::Shared);
                    ms = Some(KbmDeviceBinding::Shared);
                    saw_kbm_part = true;
                }
                "nokbm" => {
                    kb = Some(KbmDeviceBinding::None);
                    ms = Some(KbmDeviceBinding::None);
                    saw_nokbm = true;
                }
                "kb:shared" => {
                    kb = Some(KbmDeviceBinding::Shared);
                    saw_kbm_part = true;
                }
                "kb:none" => {
                    kb = Some(KbmDeviceBinding::None);
                    saw_kbm_part = true;
                }
                "mouse:shared" => {
                    ms = Some(KbmDeviceBinding::Shared);
                    saw_kbm_part = true;
                }
                "mouse:none" => {
                    ms = Some(KbmDeviceBinding::None);
                    saw_kbm_part = true;
                }
                _ if pl.starts_with("kb:") => {
                    let hex = pl.strip_prefix("kb:")?;
                    let key = u64::from_str_radix(hex, 16).ok().filter(|&k| k != 0)?;
                    kb = Some(KbmDeviceBinding::Pinned(key));
                    saw_kbm_part = true;
                }
                _ if pl.starts_with("mouse:") => {
                    let hex = pl.strip_prefix("mouse:")?;
                    let key = u64::from_str_radix(hex, 16).ok().filter(|&k| k != 0)?;
                    ms = Some(KbmDeviceBinding::Pinned(key));
                    saw_kbm_part = true;
                }
                _ => {
                    let pin = crate::DevicePin::parse(p)?;
                    if pads.len() >= peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE {
                        return None;
                    }
                    pads.push(PadPortBinding::Pinned(pin));
                }
            }
        }
        // When a user specifies only `kb:<hex>` (split KB/mouse) or only `mouse:<hex>`,
        // the unspecified half defaults to `None` so it doesn't silently stay shared!
        // When only pads were specified (`xinput:0+xinput:1`), KB/M defaults to `Shared`
        // (matching single-pad behavior) unless `nokbm` was explicitly given.
        let (keyboard, mouse) = if saw_kbm_part || saw_nokbm {
            (
                kb.unwrap_or(KbmDeviceBinding::None),
                ms.unwrap_or(KbmDeviceBinding::None),
            )
        } else {
            (
                kb.unwrap_or(KbmDeviceBinding::Shared),
                ms.unwrap_or(KbmDeviceBinding::Shared),
            )
        };
        let mode = if keyboard == KbmDeviceBinding::None
            && mouse == KbmDeviceBinding::None
            && pads.is_empty()
            && !saw_nokbm
        {
            InstanceInputMode::WatchOnly
        } else if keyboard == KbmDeviceBinding::Shared
            && mouse == KbmDeviceBinding::Shared
            && pads.as_slice() == [PadPortBinding::Auto]
        {
            InstanceInputMode::Auto
        } else {
            InstanceInputMode::Custom
        };
        Some(InstanceInputs {
            mode,
            keyboard,
            mouse,
            pads,
        })
    }

    /// Converts back to the canonical `SlotInput` variant (preserving legacy variants
    /// whenever equivalent).
    pub fn into_slot_input(self) -> SlotInput {
        if self.mode == InstanceInputMode::Auto
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
            && self.pads.as_slice() == [PadPortBinding::Auto]
        {
            return SlotInput::Auto;
        }
        if self.mode == InstanceInputMode::Custom
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
        {
            match self.pads.as_slice() {
                [] => return SlotInput::KeyboardMouse,
                [PadPortBinding::AnyPad] => return SlotInput::Controller,
                [PadPortBinding::Pinned(pin)] => return SlotInput::Device(*pin),
                _ => {}
            }
        }
        SlotInput::Custom(Box::new(self))
    }
}

/// What a split-screen player plays with (`--inputs auto,kbm,pad,xinput:0+xinput:1,kb:...,mouse:...`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SlotInput {
    /// A controller, the first one used that no other player has; the keyboard and
    /// mouse too while their pane has the focus. A player who has been playing with the
    /// keyboard and mouse is passed over by a controller while another player has none.
    #[default]
    Auto,
    /// The keyboard and mouse, never a controller.
    KeyboardMouse,
    /// Any controller; pre-seated at boot when unambiguous; the keyboard and mouse only
    /// while their pane has the focus.
    Controller,
    /// A specific pinned physical controller, wheel, or flight stick (`xinput:N`, `wgi:ID`, `hid:ID`).
    Device(crate::DevicePin),
    /// Composable multi-device profile: independent keyboard/mouse bindings (including
    /// split KB & mouse), 0..=8 controller ports per instance, or watch-only (`none`).
    Custom(Box<InstanceInputs>),
}

impl SlotInput {
    /// Parses a `--inputs` token into a [`SlotInput`].
    pub fn named(name: &str) -> Option<SlotInput> {
        InstanceInputs::parse(name).map(InstanceInputs::into_slot_input)
    }

    /// Formats this input binding as a canonical `--inputs` CLI token.
    pub fn to_arg(&self) -> String {
        match self {
            SlotInput::Auto => "auto".into(),
            SlotInput::KeyboardMouse => "kbm".into(),
            SlotInput::Controller => "pad".into(),
            SlotInput::Device(pin) => pin.to_token(),
            SlotInput::Custom(p) => p.to_token(),
        }
    }

    /// Expands any `SlotInput` into its unified composable `InstanceInputs` profile.
    pub fn to_profile(&self) -> InstanceInputs {
        match self {
            SlotInput::Auto => InstanceInputs::auto(),
            SlotInput::KeyboardMouse => InstanceInputs::kbm(),
            SlotInput::Controller => InstanceInputs::controller(),
            SlotInput::Device(pin) => InstanceInputs::device(*pin),
            SlotInput::Custom(p) => (**p).clone(),
        }
    }

    /// Whether this player is explicitly assigned one or more controllers (any or pinned).
    pub fn is_controller(&self) -> bool {
        match self {
            SlotInput::Controller | SlotInput::Device(_) => true,
            SlotInput::Custom(p) => p.pads.iter().any(|b| !matches!(b, PadPortBinding::Auto)),
            _ => false,
        }
    }

    /// The copy's input in its spec: player `slot`'s controller seat, or the keyboard
    /// and mouse (`ANY_KEYBOARD`) with no controller.
    pub fn assignment(&self, slot: u32) -> InputAssignment {
        match self {
            SlotInput::KeyboardMouse => InputAssignment::KeyboardMouse {
                device_id: ANY_KEYBOARD,
            },
            SlotInput::Custom(p)
                if p.mode == InstanceInputMode::WatchOnly
                    || (p.pads.is_empty()
                        && p.keyboard == KbmDeviceBinding::None
                        && p.mouse == KbmDeviceBinding::None) =>
            {
                InputAssignment::None
            }
            SlotInput::Custom(p) if p.pads.is_empty() => InputAssignment::KeyboardMouse {
                device_id: match p.keyboard {
                    KbmDeviceBinding::Pinned(k) => k,
                    _ => ANY_KEYBOARD,
                },
            },
            SlotInput::Auto
            | SlotInput::Controller
            | SlotInput::Device(_)
            | SlotInput::Custom(_) => InputAssignment::Controller { index: slot },
        }
    }
}
