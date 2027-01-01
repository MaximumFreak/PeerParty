//! A copy in a split-screen pane stays windowed. A game set to exclusive fullscreen
//! takes the whole monitor (and may change its mode), which the other panes can't share,
//! and a fullscreen window isn't composed by the desktop any more, so the pane showing
//! it freezes on its last frame. In a pane:
//!
//! - DXGI (Direct3D 10, 11, 12): `SetFullscreenState(TRUE)` succeeds without going
//!   fullscreen, and `GetFullscreenState` then says fullscreen, so the game carries on as
//!   it would there (some games check every frame and try again while it says no).
//!   `ResizeTarget`, which sizes the window or the display mode, leaves both as they
//!   are: the pane sizes the window. A swap chain created fullscreen is created windowed.
//! - Direct3D 9: a device created or reset fullscreen is created or reset windowed.
//!
//! A copy that isn't in a pane gets the real calls.
//!
//! The game's window is kept the size of the frames it draws when they aren't the pane's
//! (and the compositor scales them into the pane), so `GetClientRect`, `WM_MOUSEMOVE`,
//! `GetCursorPos` and `ClipCursor` are in the frames' pixels, which is where a game puts
//! its menus: at once for a swap chain the game asked to be fullscreen (`exclusive_fit`),
//! after brief presentation confirmation (`RESIZE_SETTLE` and `RESIZE_SETTLE_FRAMES`
//! presents) for a windowed swap chain or Direct3D 9 device created or resized at a size
//! of its own, neither its window's nor the pane's (`swapchain_fit`, `note_requested`:
//! so transient blips and pane-resize races never lock the window to a wrong size), and
//! for any other (a borderless or fullscreen window drawn at
//! a lower resolution and stretched, in any graphics API) once its frames have stayed
//! another size than the window for `STRETCH_SETTLE` (`frame_fit`), so a game that
//! follows its window's size is never held to its old one. A game asking for the pane's
//! size again has its window back at the pane's at once.
//!
//! The size a game asks for is never changed under it: its depth buffers, viewports,
//! render targets and interface are made at the size it chose, and a swap chain of
//! another size would leave them a part of the frame (or, with a depth buffer of the
//! old size bound beside it, nothing drawn). Its frames are scaled into the pane instead,
//! and the size it starts at is made the pane's where it comes from: the display modes
//! it's offered and its saved settings (saves/screen_learn.rs).

mod fit;
mod fit_model;
mod output;
mod state;
mod swapchain;
#[cfg(test)]
mod tests;

use crate::sys::detour::DetourSlot;

pub(super) use fit::{has_pending_resize, note_pane_resized, note_swapchain_present};
pub(crate) use fit::{note_presented, note_requested};
pub use output::ModeDesc;
pub(super) use state::cancel_pending_resize;
pub(crate) use state::frame_window_size;
pub use state::{exclusive_wanted, keep_windowed, told};
pub(super) use state::{
    forget_swap, forget_window, note_backbuffer_size, note_d3d9_fullscreen, note_virtual_fullscreen,
};
pub(super) use swapchain::keep_flags;
pub use swapchain::{FullscreenDesc, install_dxgi};

#[cfg(test)]
pub(crate) use fit::{Stretch, SwapchainAction, stretch_decision};
#[cfg(test)]
pub(crate) use fit_model::SwapchainFit;
#[cfg(test)]
pub use output::{ModeDesc1, pane_display_modes, pane_display_modes1};
#[cfg(test)]
pub(crate) use state::{exclusive_size, stretched_size};

pub(super) const S_OK: i32 = 0;

pub(super) fn arm<T>(slot: &'static DetourSlot<T>, addr: usize, detour: T, label: &str) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if addr == 0 {
        return 0;
    }
    // SAFETY: `addr` is a non-zero vtable slot matching function pointer signature `T`.
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    usize::from(
        crate::sys::detour::try_arm(slot.as_once_lock(), target, detour, "video", label, true)
            == crate::sys::detour::Armed::Hooked,
    )
}
