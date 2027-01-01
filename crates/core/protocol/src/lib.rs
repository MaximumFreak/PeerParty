//! What the app (peerparty.exe), the hook in the game and the LAN core agree on,
//! in one crate both sides build from:
//!
//! - `env`: the `PEERPARTY_*` variables and how their values read.
//! - `catalog`: the online services, PeerParty's layers, the hook's front ends and the
//!   anti-cheat file names.
//! - `json`: the JSON the pipe and the services' REST bodies use, 64-bit ids exact.
//! - `ipc`: the messages on the pipe, notices with codes, and line framing.
//! - `shm`: the overlay frame block's header and its sequence lock.
//! - `frame_ring`: which of a split-screen copy's shared frame textures the compositor
//!   may draw and which the game's hook may write.
//! - `input_shm`: one copy's virtual input block (controller, keyboard, mouse, wheel),
//!   under the same kind of sequence lock.
//! - `transport`: where the control connection and the frame block are (named pipes and
//!   mappings, or loopback TCP with a token and a file), as environment strings.
//! - `session`: copies of a game sharing one screen.
//! - `saves`: where players 2–16 keep their saves, and which paths are whose.
//! - `icon_art`: the procedural PeerParty brand icon shared by `app/build.rs` and UI crates.
//! - `detect`: static multiplayer SDK filename classification and `CompatInfo`.
//!
//! No dependencies and no OS calls: it builds for the x64 and x86 hooks and for Linux
//! alike.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod catalog;
pub mod detect;
pub mod env;
pub mod frame_ring;
pub mod game_key;
pub mod icon_art;
pub mod input_shm;
pub mod ipc;
pub mod json;
pub mod saves;
pub mod session;
pub mod shm;
pub mod transport;

pub(crate) const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

pub(crate) fn encode_hex(bytes: &[u8], lut: &[u8; 16]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        if let Some(&hi) = lut.get((b >> 4) as usize) {
            out.push(hi as char);
        }
        if let Some(&lo) = lut.get((b & 0x0f) as usize) {
            out.push(lo as char);
        }
    }
    out
}

pub use catalog::{
    ANTICHEAT_PATTERNS, FRONTS, LAYERS, LayerEntry, SDKS, SdkEntry, is_anticheat_name,
};
pub use detect::{CompatInfo, DetectedSdk, classify_sdk_filename};
pub use env::{SdkMode, env_bool, parse_bool, parse_list, parse_mode};
pub use input_shm::{
    InputHeader, InputMode, InputSnapshot, VirtualKeyboard, VirtualMouse, VirtualPad, VirtualWheel,
};
pub use ipc::{HookMsg, HostMsg, InviteBlock, Notice, NoticeCode, SurfaceMsg, read_line_capped};
pub use json::Json;
pub use session::{InputAssignment, InstanceId, InstanceSpec, LayoutPreset, PaneRect};
pub use shm::FrameHeader;
pub use transport::{IpcEndpoint, ShmBacking};
