//! Input Stage modal state, guided wizard stepping, and device-ownership queries.

use std::collections::HashMap;
use std::time::Instant;

use eframe::egui::Color32;

use crate::input_widgets::{stage_device_for_kbm, stage_device_for_pad};
use peerparty_input::input_hub::{self, KbmDeviceInfo, KbmKind};
use peerparty_input::pad::DeviceInfo;
use peerparty_input::stage::{StageDevice, assign_device_to_instance};
use peerparty_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding, SplitScreen,
};
use peerparty_rt::store::GameOptions;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::input_stage::kbm_label;
#[cfg(test)]
use peerparty_ui_kit::input_stage::{owner_of_kbm, owner_of_pad};
use peerparty_ui_kit::theme::{ACCENT_HI, GOOD, TEXT2, TEXT3, WARN};

pub(super) struct ModalHeaderArgs<'a> {
    pub(super) opts: &'a mut GameOptions,
    pub(super) count: usize,
    pub(super) kbm: &'a [KbmDeviceInfo],
    pub(super) profiles: &'a mut Vec<InstanceInputs>,
    pub(super) changed: &'a mut bool,
    pub(super) closed: &'a mut bool,
    pub(super) wizard_ui_acted: &'a mut bool,
}

/// Guided "Press to Assign All" walkthrough state.
#[derive(Clone, Debug, Default)]
pub(super) struct WizardState {
    pub(super) slot: usize,
    pub(super) kbm_seen_active: HashMap<u64, bool>,
    pub(super) last_pad_id: Option<String>,
    pub(super) pad_armed: bool,
}

/// Interactive Input Stage modal state held on `App` while open.
#[derive(Clone, Copy, Debug)]
pub(super) enum StagePhase {
    Open { opened_at: Instant },
    Closing { at: Instant },
}

/// Interactive Input Stage modal state held on the launcher while open.
pub struct InputStage {
    /// Canonical key of the game being configured.
    pub game_key: String,
    /// Display name of the game being configured.
    pub game_name: String,
    pub(super) selected: Option<StageDevice>,
    pub(super) wizard: Option<WizardState>,
    pub(super) show_monitor: bool,
    /// Snapshot of player count when opened.
    pub(super) count: usize,
    pub(super) phase: StagePhase,
    /// Moves controller/keyboard focus into the modal's primary control on open or recovery.
    pub(super) focus_first: bool,
    /// Frame-rate-independent vertical scroll velocity (points/sec) from right stick.
    pub pad_scroll_vel: f32,
}

impl InputStage {
    /// Opens a new Input Stage modal for `game_key` with `count` player slots.
    pub fn open(game_key: String, game_name: String, count: usize) -> InputStage {
        input_hub::ensure_kbm_monitor();
        InputStage {
            game_key,
            game_name,
            selected: None,
            wizard: None,
            show_monitor: false,
            count: count.clamp(2, SplitScreen::MAX_INSTANCES as usize),
            phase: StagePhase::Open {
                opened_at: Instant::now(),
            },
            focus_first: true,
            pad_scroll_vel: 0.0,
        }
    }

    /// Requests focus on the modal's primary control on the next frame.
    pub fn request_focus_first(&mut self) {
        self.focus_first = true;
    }

    /// Starts the closing transition if the modal is currently open.
    pub fn begin_close(&mut self) {
        if matches!(self.phase, StagePhase::Open { .. }) {
            self.phase = StagePhase::Closing { at: Instant::now() };
        }
    }

    /// Returns `true` while the closing animation is active.
    pub fn is_closing(&self) -> bool {
        matches!(self.phase, StagePhase::Closing { .. })
    }

    /// Returns `true` while the guided assignment wizard is active.
    pub fn wizard_active(&self) -> bool {
        self.wizard.is_some()
    }

    /// Advances the guided wizard to the next player slot, or finishes it on the last slot.
    /// Returns `true` if a wizard was active.
    pub fn advance_wizard(&mut self, count: usize) -> bool {
        let Some(wiz) = self.wizard.as_mut() else {
            return false;
        };
        let total = count
            .clamp(2, SplitScreen::MAX_INSTANCES as usize)
            .max(self.count);
        if wiz.slot + 1 >= total {
            self.wizard = None;
        } else {
            wiz.slot += 1;
            wiz.last_pad_id = None;
            wiz.pad_armed = false;
        }
        true
    }

    /// Steps through the modal's staged Esc/B hierarchy (wizard -> selected device -> close).
    /// Returns `true` when the modal itself should begin closing.
    pub fn dismiss_step(&mut self) -> bool {
        if self.wizard.take().is_some() {
            return false;
        }
        if self.selected.take().is_some() {
            return false;
        }
        true
    }
}

/// Compact human-readable device summary chips for a game card or Layout Studio pill.
pub fn profile_chips(
    profile: &InstanceInputs,
    names: &HashMap<String, String>,
    pads: &[DeviceInfo],
    kbm: &[KbmDeviceInfo],
) -> Vec<(Icon, String, Color32)> {
    if profile.mode == InstanceInputMode::WatchOnly {
        return vec![(
            Icon::Hidden,
            t!("input_stage.watch_only").to_string(),
            TEXT3,
        )];
    }
    if profile.is_auto() {
        return vec![(Icon::Bolt, t!("game.input_auto").to_string(), ACCENT_HI)];
    }
    let mut chips = Vec::new();
    match profile.keyboard {
        KbmDeviceBinding::Pinned(key) => {
            let label = kbm_label(key, KbmKind::Keyboard, kbm, names);
            chips.push((Icon::Keyboard, label, ACCENT_HI));
        }
        KbmDeviceBinding::Shared
            if profile.mouse == KbmDeviceBinding::Shared && profile.pads.is_empty() =>
        {
            chips.push((Icon::Keyboard, t!("game.input_kbm").to_string(), TEXT2));
            return chips;
        }
        KbmDeviceBinding::Shared => {
            chips.push((
                Icon::Keyboard,
                t!("input_stage.kb_shared").to_string(),
                TEXT2,
            ));
        }
        KbmDeviceBinding::None => {}
    }
    match profile.mouse {
        KbmDeviceBinding::Pinned(key) => {
            let label = kbm_label(key, KbmKind::Mouse, kbm, names);
            chips.push((Icon::Mouse, label, ACCENT_HI));
        }
        KbmDeviceBinding::Shared => {
            chips.push((
                Icon::Mouse,
                t!("input_stage.mouse_shared").to_string(),
                TEXT2,
            ));
        }
        KbmDeviceBinding::None => {}
    }
    for port in &profile.pads {
        match port {
            PadPortBinding::Auto => {
                chips.push((Icon::Gamepad, t!("game.input_auto").to_string(), TEXT2));
            }
            PadPortBinding::AnyPad => {
                chips.push((Icon::Gamepad, t!("game.input_any_pad").to_string(), TEXT2));
            }
            PadPortBinding::Pinned(pin) => {
                let tok = pin.to_token();
                let (label, col) = match pads.iter().find(|d| d.id == tok) {
                    Some(dev) => (dev.label.clone(), GOOD),
                    None => (names.get(&tok).cloned().unwrap_or(tok), WARN),
                };
                chips.push((Icon::Gamepad, label, col));
            }
        }
    }
    if chips.is_empty() {
        chips.push((
            Icon::Hidden,
            t!("input_stage.watch_only").to_string(),
            TEXT3,
        ));
    }
    chips
}

pub(super) struct GuidedWizardStepArgs<'a> {
    pub(super) o: &'a mut GameOptions,
    pub(super) kbm: &'a [KbmDeviceInfo],
    pub(super) active_pad: Option<&'a DeviceInfo>,
    pub(super) wizard_ui_acted: bool,
    pub(super) wizard_banner_hovered: bool,
    pub(super) closed: bool,
    pub(super) profiles: &'a mut [InstanceInputs],
    pub(super) changed: &'a mut bool,
}

pub(super) fn step_guided_wizard(stage: &mut InputStage, args: GuidedWizardStepArgs<'_>) {
    let GuidedWizardStepArgs {
        o,
        kbm,
        active_pad,
        wizard_ui_acted,
        wizard_banner_hovered,
        closed,
        profiles,
        changed,
    } = args;
    let Some(wiz) = stage.wizard.as_mut() else {
        return;
    };
    for dev in kbm {
        let was = wiz
            .kbm_seen_active
            .insert(dev.key, dev.active)
            .unwrap_or(false);
        let skip = wizard_ui_acted
            || closed
            || (dev.kind == KbmKind::Mouse && wizard_banner_hovered)
            || (dev.kind == KbmKind::Keyboard && dev.last_activity == "Esc");
        if dev.active && !was && !skip {
            let sd = stage_device_for_kbm(dev);
            assign_device_to_instance(profiles, wiz.slot, &sd);
            let (tok, lbl) = sd.name_entry();
            o.remember_input_name(&tok, &lbl);
            *changed = true;
        }
    }
    if !wiz.pad_armed {
        if active_pad.is_none() {
            wiz.pad_armed = true;
        }
    } else if !wizard_ui_acted
        && !closed
        && let Some(dev) = active_pad
        && wiz.last_pad_id.as_deref() != Some(dev.id.as_str())
        && let Some(sd) = stage_device_for_pad(dev)
    {
        assign_device_to_instance(profiles, wiz.slot, &sd);
        o.remember_input_name(&dev.id, &dev.label);
        wiz.last_pad_id = Some(dev.id.clone());
        wiz.pad_armed = false;
        *changed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_kbm(key: u64, kind: KbmKind, label: &str, active: bool, last: &str) -> KbmDeviceInfo {
        let prefix = match kind {
            KbmKind::Keyboard => "kb",
            KbmKind::Mouse => "mouse",
        };
        KbmDeviceInfo {
            key,
            token: format!("{prefix}:{key:016x}"),
            kind,
            label: label.into(),
            badge: "USB".into(),
            active,
            last_activity: last.into(),
        }
    }

    #[test]
    fn open_clamps_count_and_dismiss_step_follows_hierarchy() {
        let mut stage = InputStage::open("k".into(), "Game".into(), 1);
        assert_eq!(stage.count, 2);
        assert!(stage.focus_first);
        assert!(!stage.is_closing());
        assert!(!stage.wizard_active());

        // With wizard and selection both active, dismiss_step clears wizard first,
        // then selection, and only on the third call signals closing.
        stage.wizard = Some(WizardState::default());
        stage.selected = Some(StageDevice::Keyboard {
            key: 0x10,
            label: "KB".into(),
        });
        assert!(stage.wizard_active());
        assert!(!stage.dismiss_step());
        assert!(!stage.wizard_active());
        assert!(stage.selected.is_some());

        assert!(!stage.dismiss_step());
        assert!(stage.selected.is_none());

        assert!(stage.dismiss_step());

        stage.begin_close();
        assert!(stage.is_closing());
        // Calling begin_close again keeps it in Closing.
        stage.begin_close();
        assert!(stage.is_closing());
    }

    #[test]
    fn advance_wizard_steps_slots_disarms_pad_and_finishes_on_last_slot() {
        let mut stage = InputStage::open("k".into(), "Game".into(), 3);
        assert!(!stage.advance_wizard(3));

        stage.wizard = Some(WizardState {
            slot: 0,
            kbm_seen_active: HashMap::new(),
            last_pad_id: Some("xi:0".into()),
            pad_armed: true,
        });
        assert!(stage.advance_wizard(3));
        let wiz = stage.wizard.as_ref().expect("wizard active on slot 1");
        assert_eq!(wiz.slot, 1);
        assert!(wiz.last_pad_id.is_none());
        assert!(!wiz.pad_armed);

        assert!(stage.advance_wizard(3));
        assert_eq!(stage.wizard.as_ref().expect("slot 2").slot, 2);

        // Advancing past the last slot finishes the wizard.
        assert!(stage.advance_wizard(3));
        assert!(!stage.wizard_active());
    }

    #[test]
    fn step_guided_wizard_edge_triggers_kbm_skips_esc_and_arms_pad() {
        let mut stage = InputStage::open("k".into(), "Game".into(), 2);
        stage.wizard = Some(WizardState {
            slot: 1,
            kbm_seen_active: HashMap::new(),
            last_pad_id: None,
            pad_armed: false,
        });
        let mut opts = GameOptions::default();
        let mut profiles = vec![InstanceInputs::auto(), InstanceInputs::auto()];
        let mut changed = false;

        // Pressing Esc on a keyboard must not assign it.
        let esc_kb = vec![test_kbm(0xAA, KbmKind::Keyboard, "KB A", true, "Esc")];
        step_guided_wizard(
            &mut stage,
            GuidedWizardStepArgs {
                o: &mut opts,
                kbm: &esc_kb,
                active_pad: None,
                wizard_ui_acted: false,
                wizard_banner_hovered: false,
                closed: false,
                profiles: &mut profiles,
                changed: &mut changed,
            },
        );
        assert!(!changed);
        assert_eq!(owner_of_kbm(&profiles, KbmKind::Keyboard, 0xAA), None);
        // Active pad was None so pad_armed is now true.
        assert!(stage.wizard.as_ref().expect("wizard").pad_armed);

        // Mouse activity while hovering the wizard banner is ignored.
        let mouse = vec![test_kbm(0xBB, KbmKind::Mouse, "Mouse B", true, "LMB")];
        step_guided_wizard(
            &mut stage,
            GuidedWizardStepArgs {
                o: &mut opts,
                kbm: &mouse,
                active_pad: None,
                wizard_ui_acted: false,
                wizard_banner_hovered: true,
                closed: false,
                profiles: &mut profiles,
                changed: &mut changed,
            },
        );
        assert!(!changed);

        // Fresh keyboard key press assigns to wizard slot 1 and records friendly name.
        let kb = vec![test_kbm(0xCC, KbmKind::Keyboard, "Desk KB", true, "Space")];
        step_guided_wizard(
            &mut stage,
            GuidedWizardStepArgs {
                o: &mut opts,
                kbm: &kb,
                active_pad: None,
                wizard_ui_acted: false,
                wizard_banner_hovered: false,
                closed: false,
                profiles: &mut profiles,
                changed: &mut changed,
            },
        );
        assert!(changed);
        assert_eq!(owner_of_kbm(&profiles, KbmKind::Keyboard, 0xCC), Some(1));

        // Held key on next frame does not re-trigger.
        changed = false;
        step_guided_wizard(
            &mut stage,
            GuidedWizardStepArgs {
                o: &mut opts,
                kbm: &kb,
                active_pad: None,
                wizard_ui_acted: false,
                wizard_banner_hovered: false,
                closed: false,
                profiles: &mut profiles,
                changed: &mut changed,
            },
        );
        assert!(!changed);

        // Armed pad press assigns pad to slot 1 and disarms until released.
        let pad = DeviceInfo {
            id: "xi:0".into(),
            label: "Pad 1".into(),
            badge: "XInput 1".into(),
            kind: peerparty_input::pad::DeviceKind::Gamepad,
            style: peerparty_input::pad::Style::Xbox,
            active: true,
        };
        step_guided_wizard(
            &mut stage,
            GuidedWizardStepArgs {
                o: &mut opts,
                kbm: &[],
                active_pad: Some(&pad),
                wizard_ui_acted: false,
                wizard_banner_hovered: false,
                closed: false,
                profiles: &mut profiles,
                changed: &mut changed,
            },
        );
        assert!(changed);
        assert_eq!(owner_of_pad(&profiles, "xi:0"), Some((1, 0)));
        assert!(!stage.wizard.as_ref().expect("wizard").pad_armed);
    }

    #[test]
    fn kbm_label_prefers_live_then_remembered_then_hex_fallback() {
        let live = vec![test_kbm(
            0x1234_5678,
            KbmKind::Keyboard,
            "Live KB",
            false,
            "",
        )];
        let mut names = HashMap::new();
        names.insert("mouse:00000000deadbeef".into(), "Saved Mouse".into());

        assert_eq!(
            kbm_label(0x1234_5678, KbmKind::Keyboard, &live, &names),
            "Live KB"
        );
        assert_eq!(
            kbm_label(0xdeadbeef, KbmKind::Mouse, &live, &names),
            "Saved Mouse"
        );
        assert_eq!(
            kbm_label(0xabcd_0000_0000_0001, KbmKind::Keyboard, &live, &names),
            "Keyboard #abcd"
        );
    }
}
