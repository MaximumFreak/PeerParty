use super::*;
use crate::state::SESSION_KEYS;

#[test]
fn next_step_due_never_pushes_unexpired_deadline_forward_when_open() {
    let t0 = Instant::now();
    let due = t0 + Duration::from_millis(20);
    let early_wake = t0 + Duration::from_millis(5);
    // An early wake with open=true and a 33ms wait must keep the 20ms deadline
    // instead of pushing it out to t0+38ms and starving tick()/CLOSE_WAIT.
    assert_eq!(next_step_due(due, early_wake, true, 33), due);
    // A shorter animation wait (8ms -> t0+13ms) still tightens the deadline.
    assert_eq!(
        next_step_due(due, early_wake, true, 8),
        early_wake + Duration::from_millis(8)
    );
    // Once expired, the deadline advances from `now`.
    let expired = t0 + Duration::from_millis(25);
    assert_eq!(
        next_step_due(due, expired, true, 33),
        expired + Duration::from_millis(33)
    );
    // When closed, unexpired deadlines remain untouched even for shorter waits.
    assert_eq!(next_step_due(due, early_wake, false, 4), due);
}

#[test]
fn classify_step_routes_event_driven_pad_and_kbm_wakeups() {
    // Closed, early wake on HID/evdev pad change, controller-only -> PadOnly.
    assert_eq!(
        classify_step(StepInputs {
            input: StepInputChanges {
                pad: true,
                ..StepInputChanges::default()
            },
            ..StepInputs::default()
        }),
        StepFastPath::PadOnly
    );
    // Closed, early wake on HID/evdev pad change, KBM also active -> PadAndKbm.
    assert_eq!(
        classify_step(StepInputs {
            overlay: StepOverlay {
                has_unblocked_kbm: true,
                ..StepOverlay::default()
            },
            input: StepInputChanges {
                pad: true,
                ..StepInputChanges::default()
            },
            ..StepInputs::default()
        }),
        StepFastPath::PadAndKbm
    );
    // Closed, mouse move only -> KbmOnly.
    assert_eq!(
        classify_step(StepInputs {
            overlay: StepOverlay {
                has_unblocked_kbm: true,
                ..StepOverlay::default()
            },
            ..StepInputs::default()
        }),
        StepFastPath::KbmOnly
    );
    // Home/Guide transition -> FullTick so overlay/shell opens immediately.
    assert_eq!(
        classify_step(StepInputs {
            input: StepInputChanges {
                pad: true,
                home: true,
                ..StepInputChanges::default()
            },
            ..StepInputs::default()
        }),
        StepFastPath::FullTick
    );
    // Incoming HookMsg over IPC -> FullTick immediately even before `due` elapses.
    assert_eq!(
        classify_step(StepInputs {
            timing: StepTiming {
                hook_msg_changed: true,
                ..StepTiming::default()
            },
            ..StepInputs::default()
        }),
        StepFastPath::FullTick
    );
    // Overlay open + pad changed -> FullTick so overlay/shell responds immediately.
    assert_eq!(
        classify_step(StepInputs {
            overlay: StepOverlay {
                open: true,
                has_unblocked_kbm: true,
                ..StepOverlay::default()
            },
            input: StepInputChanges {
                pad: true,
                ..StepInputChanges::default()
            },
            ..StepInputs::default()
        }),
        StepFastPath::FullTick
    );
    // Overlay open + no pad change + unblocked KBM on another monitor -> KbmOnly.
    assert_eq!(
        classify_step(StepInputs {
            overlay: StepOverlay {
                open: true,
                has_unblocked_kbm: true,
                ..StepOverlay::default()
            },
            ..StepInputs::default()
        }),
        StepFastPath::KbmOnly
    );
    // Due elapsed -> FullTick.
    assert_eq!(
        classify_step(StepInputs {
            timing: StepTiming {
                due_elapsed: true,
                ..StepTiming::default()
            },
            input: StepInputChanges {
                pad: true,
                ..StepInputChanges::default()
            },
            ..StepInputs::default()
        }),
        StepFastPath::FullTick
    );
}

#[test]
fn active_hotkeys_collects_enabled_vks_on_stack() {
    let hotkeys = [(true, 0x09), (false, 0x72), (true, 0x70), (false, 0x71)];
    let (buf, len) = active_hotkeys(true, hotkeys);
    assert_eq!(&buf[..len], &[0x09, 0x70]);

    let (buf, len) = active_hotkeys(false, hotkeys);
    assert!(buf[..len].is_empty());
}

#[test]
fn one_copy_keeps_only_the_hud_session_key() {
    use super::session_tick::session_key_acts;
    let acting = |single| {
        (0..SESSION_KEYS.len())
            .filter(|&k| session_key_acts(k, single))
            .count()
    };
    assert_eq!(acting(false), SESSION_KEYS.len());
    assert_eq!(acting(true), 1);
    let hud = SESSION_KEYS.iter().position(|&vk| vk == 0x50).unwrap();
    assert!(session_key_acts(hud, true));
}
