//! Pure Input Stage device descriptors and per-instance assignment/preset helpers
//! shared between the launcher Input Stage modal and the in-game `ShellUi` Inputs tab.

use peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE;
use peerparty_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding,
};

use crate::input_hub::{KbmDeviceInfo, KbmKind};
use crate::pad::DevicePin;

/// A physical device on the Input Stage dock that can be assigned to any instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageDevice {
    /// A physical keyboard device.
    Keyboard {
        /// Stable Raw Input / evdev device key.
        key: u64,
        /// Human-readable device label.
        label: String,
    },
    /// A physical mouse device.
    Mouse {
        /// Stable Raw Input / evdev device key.
        key: u64,
        /// Human-readable device label.
        label: String,
    },
    /// A physical game controller device.
    Pad {
        /// Pin identifying this controller across reconnections.
        pin: DevicePin,
        /// Serialized token key used for persisted name overrides.
        token: String,
        /// Human-readable device label.
        label: String,
    },
}

impl StageDevice {
    /// Returns the `(persisted_key, display_label)` pair for naming overrides.
    pub fn name_entry(&self) -> (String, String) {
        match self {
            StageDevice::Keyboard { key, label } => (format!("kb:{key:016x}"), label.clone()),
            StageDevice::Mouse { key, label } => (format!("mouse:{key:016x}"), label.clone()),
            StageDevice::Pad { token, label, .. } => (token.clone(), label.clone()),
        }
    }
}

/// Pure helper: assigns `dev` to instance `target`, deduplicating it from all other
/// instances while keeping Keyboard, Mouse, and Controller slots completely independent.
pub fn assign_device_to_instance(
    profiles: &mut [InstanceInputs],
    target: usize,
    dev: &StageDevice,
) {
    if target >= profiles.len() {
        return;
    }
    match dev {
        StageDevice::Keyboard { key, .. } | StageDevice::Mouse { key, .. } => {
            let is_kb = matches!(dev, StageDevice::Keyboard { .. });
            for (i, p) in profiles.iter_mut().enumerate() {
                if i != target {
                    let (this, other) = if is_kb {
                        (&mut p.keyboard, p.mouse)
                    } else {
                        (&mut p.mouse, p.keyboard)
                    };
                    if *this == KbmDeviceBinding::Pinned(*key) {
                        *this = KbmDeviceBinding::None;
                        if p.mode != InstanceInputMode::WatchOnly
                            && other == KbmDeviceBinding::None
                            && p.pads.is_empty()
                        {
                            *p = InstanceInputs::auto();
                        }
                    }
                }
            }
            let Some(dest_profile) = profiles.get_mut(target) else {
                return;
            };
            let dest = if is_kb {
                &mut dest_profile.keyboard
            } else {
                &mut dest_profile.mouse
            };
            *dest = KbmDeviceBinding::Pinned(*key);
            dest_profile.mode = InstanceInputMode::Custom;
        }
        StageDevice::Pad { pin, .. } => {
            for (i, p) in profiles.iter_mut().enumerate() {
                if i != target {
                    let was_single_pad_only = p.pads.len() == 1
                        && p.keyboard == KbmDeviceBinding::Shared
                        && p.mouse == KbmDeviceBinding::Shared;
                    let before = p.pads.len();
                    p.pads.retain(
                        |b| !matches!(b, PadPortBinding::Pinned(existing) if existing == pin),
                    );
                    if p.pads.len() != before
                        && p.pads.is_empty()
                        && p.mode != InstanceInputMode::WatchOnly
                        && (was_single_pad_only
                            || (p.keyboard == KbmDeviceBinding::None
                                && p.mouse == KbmDeviceBinding::None))
                    {
                        *p = InstanceInputs::auto();
                    }
                }
            }
            let Some(dest) = profiles.get_mut(target) else {
                return;
            };
            dest.mode = InstanceInputMode::Custom;
            if dest
                .pads
                .iter()
                .any(|b| matches!(b, PadPortBinding::Pinned(existing) if existing == pin))
            {
                return;
            }
            if let Some(slot) = dest
                .pads
                .iter_mut()
                .find(|b| matches!(b, PadPortBinding::Auto | PadPortBinding::AnyPad))
            {
                *slot = PadPortBinding::Pinned(*pin);
            } else if dest.pads.len() < MAX_PADS_PER_INSTANCE {
                dest.pads.push(PadPortBinding::Pinned(*pin));
            }
        }
    }
}

/// Pure helper: removes `dev` from instance `target` without disturbing its other slots.
/// When clearing `dev` leaves no explicit bindings (and not `WatchOnly`), resets the slot
/// cleanly to `InstanceInputs::auto()`.
pub fn unassign_device_from_instance(
    profiles: &mut [InstanceInputs],
    target: usize,
    dev: &StageDevice,
) {
    let Some(p) = profiles.get_mut(target) else {
        return;
    };
    let pads_default = p.pads.is_empty() || p.pads == [PadPortBinding::Auto];
    match dev {
        StageDevice::Keyboard { key, .. } | StageDevice::Mouse { key, .. } => {
            let (this, other) = if matches!(dev, StageDevice::Keyboard { .. }) {
                (&mut p.keyboard, p.mouse)
            } else {
                (&mut p.mouse, p.keyboard)
            };
            if *this == KbmDeviceBinding::Pinned(*key) {
                *this = KbmDeviceBinding::None;
                if p.mode != InstanceInputMode::WatchOnly {
                    if (other == KbmDeviceBinding::None && p.pads.is_empty())
                        || (other == KbmDeviceBinding::Shared && pads_default)
                    {
                        *p = InstanceInputs::auto();
                    } else {
                        p.mode = InstanceInputMode::Custom;
                    }
                }
            }
        }
        StageDevice::Pad { pin, .. } => {
            let before = p.pads.len();
            let was_single_pad_only = p.pads.len() == 1
                && p.keyboard == KbmDeviceBinding::Shared
                && p.mouse == KbmDeviceBinding::Shared;
            p.pads
                .retain(|b| !matches!(b, PadPortBinding::Pinned(existing) if existing == pin));
            if p.pads.len() != before && p.mode != InstanceInputMode::WatchOnly {
                if p.pads.is_empty()
                    && (was_single_pad_only
                        || (p.keyboard == KbmDeviceBinding::None
                            && p.mouse == KbmDeviceBinding::None))
                {
                    *p = InstanceInputs::auto();
                } else {
                    p.mode = InstanceInputMode::Custom;
                }
            }
        }
    }
}

/// Pure helper: applies the "Split KB/M" preset, assigning distinct detected keyboards
/// and mice 1-to-1 across instances (leaving remaining instances as `Auto`).
pub fn apply_preset_split_kbm(count: usize, kbm: &[KbmDeviceInfo]) -> Vec<InstanceInputs> {
    let mut kbs = kbm.iter().filter(|d| d.kind == KbmKind::Keyboard);
    let mut mice = kbm.iter().filter(|d| d.kind == KbmKind::Mouse);
    (0..count)
        .map(|_| {
            let keyboard = kbs
                .next()
                .map_or(KbmDeviceBinding::None, |d| KbmDeviceBinding::Pinned(d.key));
            let mouse = mice
                .next()
                .map_or(KbmDeviceBinding::None, |d| KbmDeviceBinding::Pinned(d.key));
            if keyboard == KbmDeviceBinding::None && mouse == KbmDeviceBinding::None {
                InstanceInputs::auto()
            } else {
                InstanceInputs {
                    keyboard,
                    mouse,
                    pads: Vec::new(),
                    mode: InstanceInputMode::Custom,
                }
            }
        })
        .collect()
}

/// Pure helper: applies the "2 Pads / Player" preset for games with native local co-op
/// inside each split-screen instance.
pub fn apply_preset_two_pads(count: usize) -> Vec<InstanceInputs> {
    (0..count)
        .map(|_| InstanceInputs {
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::AnyPad, PadPortBinding::AnyPad],
            mode: InstanceInputMode::Custom,
        })
        .collect()
}

/// Pure helper: applies the "Controllers Only" preset (no KB/M forwarded to any copy).
pub fn apply_preset_pads_only(count: usize) -> Vec<InstanceInputs> {
    (0..count)
        .map(|_| InstanceInputs {
            keyboard: KbmDeviceBinding::None,
            mouse: KbmDeviceBinding::None,
            pads: vec![PadPortBinding::AnyPad],
            mode: InstanceInputMode::Custom,
        })
        .collect()
}

/// Returns `true` when active (non-watch-only) profiles route multiple distinct mice.
pub fn multi_mouse_in(profiles: &[InstanceInputs]) -> bool {
    let mut first_pinned: Option<u64> = None;
    let mut has_shared = false;
    for p in profiles {
        if p.mode == InstanceInputMode::WatchOnly {
            continue;
        }
        match p.mouse {
            KbmDeviceBinding::Pinned(k) => {
                if let Some(first) = first_pinned {
                    if first != k {
                        return true;
                    }
                } else {
                    if has_shared {
                        return true;
                    }
                    first_pinned = Some(k);
                }
            }
            KbmDeviceBinding::Shared => {
                if first_pinned.is_some() {
                    return true;
                }
                has_shared = true;
            }
            KbmDeviceBinding::None => {}
        }
    }
    false
}
