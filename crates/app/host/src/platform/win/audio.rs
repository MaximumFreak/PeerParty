//! Windows audio routing no-op hooks (Unix PipeWire per-display routing is Linux-only).

use crate::compositor::CompositorWindow;
use crate::{AudioState, SessionHost};

pub(crate) fn configure_session_audio(
    _host: &mut SessionHost,
    _audio_per_display: bool,
    _audio_outputs: &[String],
    _total: usize,
) {
}

pub(crate) fn register_audio_slot(
    _audio: &mut AudioState,
    _compositor: Option<&CompositorWindow>,
    _seat_idx: usize,
    _launch_pid: u32,
) {
}

pub(crate) fn take_audio_fallback_toast(
    _audio: &mut peerparty_sys::audio::AudioMixer,
) -> Option<String> {
    None
}

pub(crate) fn sync_audio_monitors(
    _audio: &mut AudioState,
    _compositor: Option<&CompositorWindow>,
    _total: usize,
) {
}

pub(crate) fn shell_audio_state(
    _audio: &AudioState,
    _total_players: usize,
) -> (
    bool,
    Vec<peerparty_sys::audio::AudioSinkOption>,
    Vec<String>,
) {
    (false, Vec::new(), Vec::new())
}

pub(crate) fn pane_audio_output_label(
    _audio: &AudioState,
    _compositor: Option<&CompositorWindow>,
    _i: usize,
) -> Option<String> {
    None
}
