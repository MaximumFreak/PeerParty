//! Unix PipeWire per-display audio routing helpers.

use peerparty_protocol::ipc::HostMsg;
use peerparty_sys::audio;

use crate::compositor::CompositorWindow;
use crate::{AudioState, SessionHost};

pub(crate) fn configure_session_audio(
    host: &mut SessionHost,
    audio_per_display: bool,
    audio_outputs: &[String],
    total: usize,
) {
    let targets: Vec<audio::SlotAudioTarget> = (0..total)
        .map(|slot| {
            let raw = audio_outputs.get(slot).map(String::as_str).unwrap_or("");
            audio::SlotAudioTarget::from_token(raw, audio_per_display)
        })
        .collect();
    host.audio
        .get_mut()
        .configure_routing(audio_per_display, targets);
    for (i, inst) in host.instances.iter().enumerate() {
        let mon_name = host
            .compositor
            .as_ref()
            .and_then(|c| c.pane_monitor_name(i))
            .map(str::to_string);
        let lpid = inst.launch_pid();
        host.audio.get_mut().register_slot(i, lpid, mon_name);
    }
}

pub(crate) fn register_audio_slot(
    audio_state: &mut AudioState,
    compositor: Option<&CompositorWindow>,
    seat_idx: usize,
    launch_pid: u32,
) {
    let mon_name = compositor
        .and_then(|c| c.pane_monitor_name(seat_idx))
        .map(str::to_string);
    audio_state
        .get_mut()
        .register_slot(seat_idx, launch_pid, mon_name);
}

pub(crate) fn take_audio_fallback_toast(audio_mixer: &mut audio::AudioMixer) -> Option<String> {
    audio_mixer.take_fallback_toast()
}

pub(crate) fn sync_audio_monitors(
    audio_state: &mut AudioState,
    compositor: Option<&CompositorWindow>,
    total: usize,
) {
    if let Some(c) = compositor {
        let mons: Vec<Option<String>> = (0..total)
            .map(|i| c.pane_monitor_name(i).map(str::to_string))
            .collect();
        audio_state.get_mut().update_slot_monitors(mons);
    }
}

pub(crate) fn set_audio_per_display(host: &mut SessionHost, on: bool) {
    host.audio.get_mut().set_per_display(on);
    host.sync_audio_monitors();
}

pub(crate) fn cycle_player_audio_sink(host: &mut SessionHost, i: usize) {
    let next = host.audio.get_mut().cycle_slot_target(i);
    let lbl = host.audio.slot_output_label(i);
    if let Some(inst) = host.instances.get(i) {
        inst.send(&HostMsg::Note {
            text: format!("session: player {} audio output -> {lbl} ({next:?})", i + 1),
        });
    }
}

pub(crate) fn shell_audio_state(
    audio_state: &AudioState,
    total_players: usize,
) -> (bool, Vec<audio::AudioSinkOption>, Vec<String>) {
    (
        audio_state.per_display_enabled(),
        audio_state.available_sinks(),
        (0..total_players)
            .map(|i| audio_state.slot_output_label(i))
            .collect(),
    )
}

pub(crate) fn pane_audio_output_label(
    audio_state: &AudioState,
    compositor: Option<&CompositorWindow>,
    i: usize,
) -> Option<String> {
    (audio_state.per_display_enabled() || compositor.is_some_and(|c| c.monitors().len() > 1))
        .then(|| audio_state.slot_output_label(i))
}
