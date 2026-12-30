//! Controller polling, HID/WGI/evdev/Steam Deck hidraw drivers, Windows low-level
//! keyboard/mouse hooks, and multi-instance Raw Input / SHM routing modularized from `app`.

#![deny(clippy::undocumented_unsafe_blocks)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

#[cfg(windows)]
pub mod input;
pub mod input_hub;
pub mod linux_pads;
pub mod pad;
mod pad_common;
/// Shared gamepad types and button bitmasks used by `pad` and `wgi_pads`.
pub use pad::types as pad_types;
pub mod stage;
pub mod steamdeck_hid;
#[cfg(windows)]
pub mod wake;
pub mod wgi_pads;

#[cfg(windows)]
pub use wake::WakeHandle;

/// Input event captured while the overlay or shell UI is active.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    /// Keyboard press or release with virtual-key code `vk`.
    Key {
        /// Windows virtual-key code (`VK_*`).
        vk: u32,
        /// `true` for key down, `false` for key up.
        down: bool,
    },
    /// Relative mouse movement delta in pixels.
    Move {
        /// Horizontal delta in pixels.
        dx: i32,
        /// Vertical delta in pixels.
        dy: i32,
    },
    /// Absolute screen cursor position in pixels.
    Pos {
        /// Horizontal coordinate in pixels.
        x: i32,
        /// Vertical coordinate in pixels.
        y: i32,
    },
    /// Primary or secondary mouse button transition.
    Button {
        /// `true` for left button, `false` for right button.
        left: bool,
        /// `true` for button down, `false` for button up.
        down: bool,
    },
    /// Mouse wheel scroll delta in notches.
    Wheel(f32),
}
