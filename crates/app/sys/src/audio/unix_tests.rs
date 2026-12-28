use super::sync::{
    can_restore_default_sink, desired_p1_default_pin, needs_mute_sync, resolve_desired_sinks,
};
use super::*;
use crate::audio::AudioMixer;

#[test]
fn unix_unmute_and_follow_pid_keep_stream_sync_active() {
    let mut m = AudioMixer::new();
    // Mute and then unmute the sole slot with SystemDefault target:
    // pending_unmute must stay set so sync_streams_once does not skip unmuting.
    assert!(m.toggle_slot(0, 0));
    assert!(m.is_slot_muted(0, 0));
    assert!(!m.toggle_slot(0, 0));
    assert!(!m.is_slot_muted(0, 0));
    {
        let g = m.router.state.0.lock();
        assert!(g.slots[0].pending_unmute);
        assert!(needs_mute_sync(
            &g.slots,
            &g.legacy_muted_pids,
            &g.legacy_unmute_pids
        ));
    }

    // Legacy PID handoff via follow_pid must reject a foreign PID outside old_pid's
    // Linux process tree/PGID, and unmuting old_pid must record legacy_unmute_pids.
    let old_pid = 0x7FFF_FFFD;
    let new_pid = 0x7FFF_FFFC;
    m.set_muted(old_pid, true);
    assert!(!m.follow_pid(old_pid, new_pid));
    {
        let g = m.router.state.0.lock();
        assert!(g.legacy_muted_pids.contains(&old_pid));
        assert!(!g.legacy_muted_pids.contains(&new_pid));
    }
    m.set_muted(old_pid, false);
    {
        let g = m.router.state.0.lock();
        assert!(!g.legacy_muted_pids.contains(&old_pid));
        assert!(g.legacy_unmute_pids.contains(&old_pid));
        assert!(needs_mute_sync(
            &g.slots,
            &g.legacy_muted_pids,
            &g.legacy_unmute_pids
        ));
    }
}

#[test]
fn follow_pid_preserves_slot_launch_pid_and_legacy_mute_for_foreign_pid() {
    let mut m = AudioMixer::new();
    let host_pid = std::process::id();
    let foreign_pid = 0x7FFF_FFFB;
    m.router.state.0.lock().slots.push(SlotState {
        launch_pid: host_pid,
        ..SlotState::default()
    });
    m.set_muted(host_pid, true);
    assert!(!m.follow_pid(host_pid, foreign_pid));
    assert!(m.is_muted(host_pid));
    assert!(!m.is_muted(foreign_pid));
    let g = m.router.state.0.lock();
    assert_eq!(g.slots[0].launch_pid, host_pid);
    assert!(g.legacy_muted_pids.contains(&host_pid));
    assert!(!g.legacy_muted_pids.contains(&foreign_pid));
}

#[test]
fn p1_default_pin_drops_when_split_routing_disabled_and_offline_sink_falls_back_to_default() {
    use crate::linux_audio_map::{AudioSink, DisplayAudioRoute};

    let snap = LiveAudioSnapshot {
        default_sink: Some("tv-hdmi".into()),
        sinks: vec![
            AudioSink {
                index: 1,
                name: "deck-speakers".into(),
                description: "Built-in Speakers".into(),
                active_port_available: true,
                ..AudioSink::default()
            },
            AudioSink {
                index: 2,
                name: "tv-hdmi".into(),
                description: "HDMI TV".into(),
                active_port_available: true,
                ..AudioSink::default()
            },
            AudioSink {
                index: 3,
                name: "bt-headset".into(),
                description: "BT Headset".into(),
                active_port_available: false,
                ..AudioSink::default()
            },
        ],
        routes: vec![
            DisplayAudioRoute {
                connector: "eDP-1".into(),
                sink_name: Some("deck-speakers".into()),
                sink_index: Some(1),
                ..DisplayAudioRoute::default()
            },
            DisplayAudioRoute {
                connector: "DP-1".into(),
                sink_name: Some("tv-hdmi".into()),
                sink_index: Some(2),
                ..DisplayAudioRoute::default()
            },
        ],
        ..LiveAudioSnapshot::default()
    };

    let split_slots = vec![
        SlotState {
            monitor_name: Some("eDP-1".into()),
            target: SlotAudioTarget::FollowDisplay,
            ..SlotState::default()
        },
        SlotState {
            monitor_name: Some("DP-1".into()),
            target: SlotAudioTarget::FollowDisplay,
            ..SlotState::default()
        },
    ];
    assert_eq!(
        desired_p1_default_pin(&split_slots, &snap, true).as_deref(),
        Some("deck-speakers")
    );

    // Disabling per-display sets slots to SystemDefault with restore_default=true;
    // P1 pin must clear so the original default sink is restored before moving streams.
    let restored_slots = vec![
        SlotState {
            target: SlotAudioTarget::SystemDefault,
            restore_default: true,
            ..SlotState::default()
        },
        SlotState {
            target: SlotAudioTarget::SystemDefault,
            restore_default: true,
            ..SlotState::default()
        },
    ];
    assert_eq!(desired_p1_default_pin(&restored_slots, &snap, true), None);
    let restored_desired = resolve_desired_sinks(&restored_slots, &snap);
    assert_eq!(restored_desired[0].target, Some((2, "tv-hdmi".into())));
    assert_eq!(restored_desired[1].target, Some((2, "tv-hdmi".into())));

    // An offline pinned sink must actively target the system default sink so streams
    // move off an unavailable port, and mark pinned_available=false with a fallback toast.
    let offline_slots = vec![SlotState {
        target: SlotAudioTarget::Sink("bt-headset".into()),
        ..SlotState::default()
    }];
    let offline_desired = resolve_desired_sinks(&offline_slots, &snap);
    assert_eq!(offline_desired[0].target, Some((2, "tv-hdmi".into())));
    assert_eq!(offline_desired[0].label, "Default (Offline)");
    assert!(offline_desired[0].toast.is_some());
    assert!(!offline_desired[0].pinned_available);

    // Once the pinned sink is available again, pinned_available=true lets the caller
    // re-arm disconnect notifications.
    let mut online_snap = snap.clone();
    online_snap.sinks[2].active_port_available = true;
    let online_desired = resolve_desired_sinks(&offline_slots, &online_snap);
    assert_eq!(online_desired[0].target, Some((3, "bt-headset".into())));
    assert!(online_desired[0].toast.is_none());
    assert!(online_desired[0].pinned_available);

    // Restoring a saved default sink must require an available port (not an unplugged
    // sink node that still appears in `pactl list sinks` as unavailable).
    assert!(can_restore_default_sink("tv-hdmi", &snap));
    assert!(!can_restore_default_sink("bt-headset", &snap));
    assert!(!can_restore_default_sink("missing-sink", &snap));

    // When the system default sink is itself unavailable (including when it is the
    // same sink as an offline pinned target), fallback must not route back to it.
    let mut offline_default_snap = snap;
    offline_default_snap.default_sink = Some("bt-headset".into());
    let offline_default_desired = resolve_desired_sinks(&offline_slots, &offline_default_snap);
    assert_eq!(offline_default_desired[0].target, None);
    assert_eq!(offline_default_desired[0].label, "Default (Offline)");
    assert!(offline_default_desired[0].toast.is_some());
    assert!(!offline_default_desired[0].pinned_available);
}

#[test]
fn pactl_event_classification_and_periodic_fallback_polling() {
    assert_eq!(
        classify_pactl_event("Event 'new' on sink-input #42"),
        (false, true)
    );
    assert_eq!(
        classify_pactl_event("Event 'remove' on sink-input #42"),
        (false, false)
    );
    assert_eq!(
        classify_pactl_event("Event 'new' on sink #43"),
        (true, true)
    );
    assert_eq!(
        classify_pactl_event("Event 'remove' on sink #43"),
        (true, true)
    );
    assert_eq!(
        classify_pactl_event("Event 'change' on server #0"),
        (true, true)
    );
    assert_eq!(
        classify_pactl_event("Event 'change' on card #12"),
        (true, true)
    );
    assert_eq!(
        classify_pactl_event("Event 'new' on client #7"),
        (false, false)
    );

    let base = Instant::now();
    assert!(!should_periodic_poll(
        true,
        base,
        base + Duration::from_secs(10)
    ));
    assert!(!should_periodic_poll(
        false,
        base,
        base + Duration::from_secs(1)
    ));
    assert!(should_periodic_poll(
        false,
        base,
        base + Duration::from_secs(2)
    ));
}

#[test]
fn subscribe_backoff_ignores_unrelated_wakeups_and_wakes_on_stop() {
    let state = Arc::new((Mutex::new(SharedState::default()), Condvar::new()));

    // Unrelated notify_all() wakeups (e.g. periodic wake() / UI actions) must not cut
    // the reconnect backoff short.
    let st_wake = Arc::clone(&state);
    let waker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        st_wake.1.notify_all();
    });
    let t0 = Instant::now();
    assert!(!wait_backoff_or_stop(&state, Duration::from_millis(75)));
    let _ = waker.join();
    assert!(t0.elapsed() >= Duration::from_millis(60));

    // Setting stop + notify_all() must wake immediately without waiting out the backoff.
    let st_stop = Arc::clone(&state);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        st_stop.0.lock().stop = true;
        st_stop.1.notify_all();
    });
    let t1 = Instant::now();
    assert!(wait_backoff_or_stop(&state, Duration::from_secs(5)));
    let _ = stopper.join();
    assert!(t1.elapsed() < Duration::from_secs(1));
}

#[test]
fn format_poll_signature_matches_reference_formatting() {
    use crate::linux_audio_map::{AudioSink, DisplayAudioRoute};

    fn reference_sig(snap: &LiveAudioSnapshot) -> String {
        format!(
            "{}|{}|{}",
            snap.default_sink.as_deref().unwrap_or(""),
            snap.sinks
                .iter()
                .map(|s| format!("{}:{}", s.name, s.active_port_available))
                .collect::<Vec<_>>()
                .join(","),
            snap.routes
                .iter()
                .map(|r| format!("{}={}", r.connector, r.sink_name.as_deref().unwrap_or("")))
                .collect::<Vec<_>>()
                .join(",")
        )
    }

    // Empty snapshot
    let empty = LiveAudioSnapshot::default();
    assert_eq!(format_poll_signature(&empty), "||");
    assert_eq!(format_poll_signature(&empty), reference_sig(&empty));

    // Single sink and single route
    let single = LiveAudioSnapshot {
        default_sink: Some("hdmi".into()),
        sinks: vec![AudioSink {
            name: "hdmi".into(),
            active_port_available: true,
            ..AudioSink::default()
        }],
        routes: vec![DisplayAudioRoute {
            connector: "DP-1".into(),
            sink_name: Some("hdmi".into()),
            ..DisplayAudioRoute::default()
        }],
        ..LiveAudioSnapshot::default()
    };
    assert_eq!(format_poll_signature(&single), "hdmi|hdmi:true|DP-1=hdmi");
    assert_eq!(format_poll_signature(&single), reference_sig(&single));

    // Multiple sinks (4) and routes (2), including absent default/sink_name
    let multi = LiveAudioSnapshot {
        default_sink: None,
        sinks: vec![
            AudioSink {
                name: "speakers".into(),
                active_port_available: true,
                ..AudioSink::default()
            },
            AudioSink {
                name: "tv-hdmi".into(),
                active_port_available: false,
                ..AudioSink::default()
            },
            AudioSink {
                name: "usb-dac".into(),
                active_port_available: true,
                ..AudioSink::default()
            },
            AudioSink {
                name: "bt-headset".into(),
                active_port_available: false,
                ..AudioSink::default()
            },
        ],
        routes: vec![
            DisplayAudioRoute {
                connector: "eDP-1".into(),
                sink_name: Some("speakers".into()),
                ..DisplayAudioRoute::default()
            },
            DisplayAudioRoute {
                connector: "HDMI-A-1".into(),
                sink_name: None,
                ..DisplayAudioRoute::default()
            },
        ],
        ..LiveAudioSnapshot::default()
    };
    assert_eq!(
        format_poll_signature(&multi),
        "|speakers:true,tv-hdmi:false,usb-dac:true,bt-headset:false|eDP-1=speakers,HDMI-A-1="
    );
    assert_eq!(format_poll_signature(&multi), reference_sig(&multi));
}
