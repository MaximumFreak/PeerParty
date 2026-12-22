//! Shared voice chat engine (WASAPI capture/playback, AEC, Opus codec, device watcher)
//! and Vivox SDK interception layer for PeerParty.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use peerparty_hook_input as input;
#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(unused_imports, reason = "used only on x86_64 targets")
)]
pub(crate) use peerparty_hook_rt::{config, log, log_gap, log_throttled, sys};

#[cfg(target_arch = "x86_64")]
pub(crate) use peerparty_hook_rt::host::swap;
#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(unused_imports, reason = "used only on x86_64 targets")
)]
pub(crate) use peerparty_hook_rt::host::{ipc, net};

/// Cross-SDK bridge wired by `peerparty_hook` for UGS activation checks.
#[derive(Clone, Copy)]
pub struct UgsBridge {
    pub wanted: fn() -> bool,
}

#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(dead_code, reason = "used only on x86_64 targets")
)]
pub(crate) mod ugs {
    pub fn wanted() -> bool {
        peerparty_hook_rt::host::bridge::<super::UgsBridge>().is_some_and(|b| (b.wanted)())
    }
}
#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(unused_imports, reason = "used only on x86_64 targets")
)]
pub(crate) use peerparty_hook_window as window;

mod voice;

pub use peerparty_hook_rt::host::{HostServices as VoiceHost, set_host};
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

pub mod vivox {
    pub use crate::voice::vivox::{attach, looked_up};
}

pub mod odin {
    pub use crate::voice::odin::{attach, looked_up};
}

pub mod agora {
    pub use crate::voice::agora::{attach, looked_up};
}

#[cfg(feature = "test-util")]
pub use crate::voice::{AUDIO, OPUS, Opus, decode_audio};
