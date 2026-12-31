//! Shared voice chat engine (WASAPI capture/playback, AEC, Opus codec, device watcher)
//! and voice SDK interception layers (Vivox, Agora, and Odin) for PeerParty.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

#[cfg(windows)]
pub(crate) use peerparty_hook_input as input;
#[cfg_attr(
    not(all(windows, target_arch = "x86_64")),
    expect(unused_imports, reason = "used only on Windows x86_64 targets")
)]
pub(crate) use peerparty_hook_rt::{config, log, log_gap, log_throttled, sys};

#[cfg(windows)]
pub(crate) use peerparty_hook_rt::host::ipc;
pub(crate) use peerparty_hook_rt::host::net;
#[cfg(target_arch = "x86_64")]
pub(crate) use peerparty_hook_rt::host::swap;

/// Narrow voice-backend status callback wired by the Tier 3 composition root.
pub struct VoiceBackendHooks {
    /// Returns whether the external voice backend stand-in is wanted.
    pub wanted: fn() -> bool,
}

static VOICE_BACKEND_HOOKS: std::sync::OnceLock<VoiceBackendHooks> = std::sync::OnceLock::new();

/// Registers the voice-backend status callback from the Tier 3 composition root.
///
/// Only the first registration takes effect; subsequent calls are ignored with a warning log.
pub fn set_voice_backend_hooks(hooks: VoiceBackendHooks) {
    if VOICE_BACKEND_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: hook_voice::set_voice_backend_hooks called more than once; ignoring duplicate"
        );
    }
}

#[cfg_attr(
    not(all(windows, target_arch = "x86_64")),
    expect(dead_code, reason = "used only on Windows x86_64 targets")
)]
pub(crate) mod ugs {
    pub fn wanted() -> bool {
        super::VOICE_BACKEND_HOOKS
            .get()
            .is_some_and(|h| (h.wanted)())
    }
}
#[cfg(windows)]
pub(crate) use peerparty_hook_window as window;

mod voice;

pub use peerparty_hook_rt::host::set_host;
pub use voice::{
    Choice, DEVICE_RATE, Endpoint, Frame, RoomEvent, SOCKET_PREFIX, choose_device, devices_allowed,
    devices_version, in_use, join, joined, leave, members, mic_on, on_event, pan_gains, play_local,
    player_muted, pump, resample, rooms, send_audio, send_data, send_data_to, set_blocked,
    set_data_sending, set_devices, set_filters, set_mic, set_no_play, set_pan, set_player_muted,
    set_receiving, set_sending, set_sending_volume, set_volume, snapshot, take, talking, to_device,
    to_stereo, watch_devices,
};
#[cfg(target_arch = "x86_64")]
pub use voice::{Side, chosen};

/// Vivox voice SDK interception hooks.
pub mod vivox {
    pub use crate::voice::vivox::{attach, looked_up};
}

/// Odin voice SDK interception hooks.
pub mod odin {
    pub use crate::voice::odin::{attach, looked_up};
}

/// Agora voice SDK interception hooks.
pub mod agora {
    pub use crate::voice::agora::{attach, looked_up};
}

#[cfg(feature = "test-util")]
pub use crate::voice::{AUDIO, OPUS, Opus, decode_audio};
