use super::*;

#[test]
fn mixer_tracks_mute_and_pid_handoff() {
    let mut m = AudioMixer::new();
    assert!(!m.is_muted(0));
    assert!(!m.toggle(0));
    // Use a non-existent dummy PID so toggling touches no real system audio session.
    let dummy = 0x7FFF_FFFE;
    assert!(m.toggle(dummy));
    assert!(m.is_muted(dummy));
    #[cfg(windows)]
    {
        assert!(m.follow_pid(dummy, dummy - 1));
        assert!(!m.is_muted(dummy));
        assert!(m.is_muted(dummy - 1));
        assert!(!m.toggle(dummy - 1));
        assert!(!m.is_muted(dummy - 1));
    }
    #[cfg(unix)]
    {
        assert!(!m.follow_pid(dummy, dummy - 1));
        assert!(m.is_muted(dummy));
        assert!(!m.is_muted(dummy - 1));
        assert!(!m.toggle(dummy));
        assert!(!m.is_muted(dummy));
    }
}

#[test]
fn slot_audio_target_tokens_round_trip() {
    assert_eq!(
        SlotAudioTarget::from_token("", true),
        SlotAudioTarget::FollowDisplay
    );
    assert_eq!(
        SlotAudioTarget::from_token("", false),
        SlotAudioTarget::SystemDefault
    );
    assert_eq!(
        SlotAudioTarget::from_token("default", true),
        SlotAudioTarget::SystemDefault
    );
    assert_eq!(
        SlotAudioTarget::from_token("display", false),
        SlotAudioTarget::FollowDisplay
    );
    assert_eq!(
        SlotAudioTarget::from_token("bluez_output.AA_BB", false),
        SlotAudioTarget::Sink("bluez_output.AA_BB".into())
    );
}

#[test]
fn async_mute_gate_coalesces_refreshes_and_cancels_stale_pass_on_sync_unmute() {
    let gate = AsyncMuteGate::new();

    // Only one async refresh may be in flight at a time.
    let gen0 = gate.try_begin_async().expect("first async claim succeeds");
    assert!(gate.try_begin_async().is_none());
    assert!(gate.is_current(gen0));

    // A synchronous mute/unmute bumps generation and invalidates the in-flight refresh.
    gate.run_sync(|| {});
    assert!(!gate.is_current(gen0));
    let mut stale_ran = false;
    assert!(!gate.run_async_if_current(gen0, || stale_ran = true));
    assert!(!stale_ran);
    gate.end_async();

    // A fresh async refresh after the sync operation runs normally.
    let gen1 = gate.try_begin_async().expect("new async claim succeeds");
    let mut fresh_ran = false;
    assert!(gate.run_async_if_current(gen1, || fresh_ran = true));
    assert!(fresh_ran);
    gate.end_async();
}
