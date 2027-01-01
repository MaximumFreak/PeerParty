//! A split-screen copy's frames for the session's compositor (`protocol::frame_ring`).
//!
//! When the session asks (`HostMsg::Capture`, with its ring block and frame event), each
//! frame the game presents is copied on the GPU into one of three shared textures, after
//! the overlay is drawn into it, and the copy's slot is published in the ring block; the
//! session's GPU waits on the content fence before drawing it in the copy's pane. The
//! textures and both fences are NT handles in this process, sent in a `surface` (the
//! session duplicates them out of this process) whenever a new set is made: at the first
//! frame, and when the frames change size or format.
//!
//! - Direct3D 11 (`D3d11Capture`): the textures and fences are made on the game's own
//!   device and the copy goes on its immediate context.
//! - Direct3D 12 (`D3d12Capture`): made on the game's device, copied by a small command
//!   list on its direct queue.
//! - Vulkan and OpenGL (vulkan.rs, gl.rs): made on a Direct3D 11 device of PeerParty's own
//!   on the same adapter (`private_device`), and imported into the game's API.
//!
//! Neither side waits for the other on the CPU: a slot whose release the session's GPU
//! hasn't passed yet is not written (`RingHeader::pick`), and that frame isn't copied.

mod cloak;
mod d3d11;
pub(super) mod d3d11_ring;
mod d3d12;
mod link;
mod pace;
mod ring;
mod state;
#[cfg(test)]
pub(crate) mod tests;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use state::STATE;

use crate::log;

pub(crate) use cloak::{clear_cloak, sync_cloak};
pub use d3d11::D3d11Capture;
pub(in crate::video) use d3d11_ring::DeferredRingReport;
pub use d3d11_ring::{D3d11Ring, private_device};
pub use d3d12::{D3d12Capture, D3d12Frames};
pub use link::{compositor_live, dmabuf_active, pace_active, pacing_wanted, pixel_dir};
#[cfg(test)]
pub use link::{published, sync_active};
pub use pace::pace;
#[cfg(test)]
use ring::send_surface;
pub(super) use ring::{
    RingSlotSnapshot, SlotWaitInfo, announce_surface, clear_surface_for, is_slot_busy_for,
    report_ring_handles, retire, ring_slot_snapshot, slot_wait_info_for,
};
pub use ring::{has_free_slot, pick, publish};
#[cfg(test)]
use state::wide;
pub use state::{Kind, enabled, epoch, next_generation, pixels, typeless};

/// Whether this copy is a session's whose frames will be wanted, from its start (its
/// `InstanceSpec`): Vulkan's device and swap chains are made ready for it as they're made.
pub fn wanted() -> bool {
    enabled() || crate::window::compositor_capture()
}

/// The session's `HostMsg::Capture`, for shared textures.
#[cfg(test)]
pub fn configure(on: bool, ring: Option<&str>, event: Option<&str>) {
    configure_as(on, ring, event, None, false);
}

/// Installs a new ring link (or `None` to disable), resetting pacing, frame-time
/// stats, and reported surfaces. Returns `(was_enabled, new_epoch)`.
fn apply_link(link: Option<Arc<state::Link>>, pixels: bool) -> (bool, u64) {
    let ok = link.is_some();
    STATE.atomics.pixels.store(pixels, Ordering::Release);
    crate::sys::lock(&STATE.link).replace(link);
    pace::PACE.reset();
    // A new setup gets new sets: none of the old ones is drawn or reported again.
    STATE.atomics.current.store(0, Ordering::Release);
    STATE.atomics.current_at.store(0, Ordering::Release);
    crate::sys::lock(&STATE.reported).clear();
    let epoch = STATE.atomics.epoch.fetch_add(1, Ordering::AcqRel) + 1;
    let was = STATE.atomics.enabled.swap(ok, Ordering::AcqRel);
    if !ok {
        cloak::sync_cloak(0);
    }
    (was, epoch)
}

/// The session's `HostMsg::Capture`.
pub fn configure_as(
    on: bool,
    ring: Option<&str>,
    event: Option<&str>,
    pace: Option<&str>,
    pixels: bool,
) {
    let link = if on {
        ring.and_then(|r| link::open_link(r, event, pace))
            .map(Arc::new)
    } else {
        None
    };
    let ok = link.is_some();
    let (was, epoch) = apply_link(link, on && pixels);
    if was && ok {
        log!(
            "video: the session set up the frames again (setup {epoch}): new textures are made and reported at the next frame"
        );
    }
    if was != ok || on != ok {
        log!(
            "video: frames for the session's window {}",
            match (on, ok) {
                (true, true) if pixels => "on (pixels in a file)",
                (true, true) => "on (shared textures)",
                (true, false) => "asked for, but its block couldn't be opened",
                _ => "off",
            }
        );
    }
}

/// Resets all session-scoped capture, pacing, and DWM-cloak state for test isolation.
/// Monotonic `generation` and `epoch` counters are preserved (with `epoch` incremented)
/// so in-flight capture objects detect the reset.
#[cfg(test)]
pub(crate) fn reset() {
    apply_link(None, false);
    cloak::CLOAK.reset();
    super::reset_higher_layer();
}
