//! Split screen as one window ("multi-window within a window"): a session's copies of
//! the game shown side by side, in panes of one top-level window the session host owns,
//! cut by a `LayoutPreset` and switched live (`set_layout`, `cycle_layout`, `focus_pane`,
//! `set_zoomed`).
//!
//! Each copy is told its pane (`sync_instances`: its `InstanceSpec`'s pane, and its
//! virtual screen the pane's size, so the game renders at the pane's own aspect), and is
//! shown in it:
//!
//! - On Windows, drawn by the window itself (gpu.rs) from the shared textures the copy's
//!   hook copies each frame into (`HookMsg::Surface`, `set_surface`): Direct3D 11 and 12,
//!   Vulkan and OpenGL games on the same graphics card as the window.
//! - Only when GPU frame capture fails for a pane (another adapter, handle duplication
//!   or device failure) or when the user explicitly selects `PEERPARTY_COMPOSITOR=dwm`,
//!   through a DWM thumbnail of the copy's window (`DwmRegisterThumbnail`, from dwmapi.dll
//!   in System32 only), which needs nothing from the game's graphics. Panes waiting for
//!   their first GPU frame never register a DWM thumbnail.
//! - Elsewhere, the layout alone, with the same API: under Gamescope the copies' frames
//!   come to this window through their hooks (not yet), since nothing shows over a game
//!   there.
//!
//! Panes are in physical pixels of the window's client area, which follows its monitor:
//! a 4K screen at 200% has 3840 x 2160 of them, and `MonitorBounds::scale` says how many
//! per point. Zooming shows the focused copy on the whole window and tells it so: its
//! pane (and so its resolution) is the whole window until the zoom ends, as a layout
//! change would; the others keep theirs, hidden.

use peerparty_gfx::geometry;
mod input_sync;
mod layout;
mod monitors;
mod overlay;
mod quality;
mod surface;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_ext;
#[cfg(test)]
mod tests_monitors;
mod types;
/// Windows compositor backend (Win32 windows, DWM, cursor, and swap-chain presentation).
#[cfg(windows)]
pub mod win;

#[cfg(test)]
use crate::instance::InstanceConn;
use geometry::HIDDEN;
#[cfg(test)]
use peerparty_protocol::session::{LayoutPreset, PaneSlot};
#[cfg(any(windows, test))]
use peerparty_protocol::session::{PaneFit, PaneRect};

pub use geometry::compute_fit_rotated_aspect;
#[cfg(any(windows, test))]
pub use geometry::effective_source_size;
#[cfg(any(windows, unix))]
pub use geometry::map_point_to_source_uv_rotated;
#[cfg(test)]
pub use geometry::{compute_fit, fit_aspect, map_point_to_source, map_point_to_source_uv};
pub use input_sync::PointerUpdate;
pub use peerparty_rt::display::{MonitorBounds, MonitorInfo};
pub use types::CompositorWindow;
