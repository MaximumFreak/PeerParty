//! Process-wide capture session state.
//!
//! Leaf module: sibling modules (`link`, `pace`, `ring`) depend downward on
//! `super::state::STATE` rather than upward on `super::STATE`.

use peerparty_base::sync::traced::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use peerparty_protocol::ipc::SurfaceMsg;

use super::{cloak, link, pace, ring};

/// Lock-free hot-path flags and counters for the active capture session.
pub(super) struct CaptureAtomics {
    pub(super) enabled: AtomicBool,
    /// The frames go to the session as pixels in a file (`HostMsg::Capture`'s `pixels`).
    pub(super) pixels: AtomicBool,
    /// The last generation handed out (each set of textures takes the next).
    pub(super) generation: AtomicU32,
    /// Counts the session's `HostMsg::Capture`s: each one (a new ring block, or the
    /// frames turned off and on) gets new sets, reported in a new `surface`, whatever
    /// the frames.
    pub(super) epoch: AtomicU64,
    /// The set the session draws: the last one reported (`0`: none yet this setup).
    pub(super) current: AtomicU32,
    /// Monotonic ms timestamp when a frame of `current` was last published.
    pub(super) current_at: AtomicU64,
}

impl CaptureAtomics {
    const fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            pixels: AtomicBool::new(false),
            generation: AtomicU32::new(0),
            epoch: AtomicU64::new(0),
            current: AtomicU32::new(0),
            current_at: AtomicU64::new(0),
        }
    }
}

/// Active shared-memory ring link paired with its rolling frame-time statistics window.
pub(super) struct LinkState {
    pub(super) link: Option<Arc<link::Link>>,
    pub(super) frame_window: ring::FrameTimeWindow,
}

impl LinkState {
    const fn new() -> Self {
        Self {
            link: None,
            frame_window: ring::FrameTimeWindow::new(),
        }
    }

    pub(super) fn replace(&mut self, link: Option<Arc<link::Link>>) {
        self.link = link;
        self.frame_window.reset();
    }
}

/// Process-wide capture session state.
///
/// # Lock ordering
/// All mutexes in `CaptureState` are leaf locks and are never nested with each other
/// or held across blocking waits (`pace()`, `crate::ipc::send()`):
/// 1. `reported` (`"video.capture.reported"`) — recently reported surfaces for `take_over`.
/// 2. `link` (`"video.capture.link"`) — active shared-memory ring/events and rolling
///    frame-time window.
/// 3. `retired` (`"video.capture.retired"`) — recently retired NT handles kept alive for
///    two generations so late `surface` duplications still succeed.
pub(super) struct CaptureState {
    pub(super) atomics: CaptureAtomics,
    pub(super) start: std::sync::LazyLock<std::time::Instant>,
    pub(super) link: Mutex<LinkState>,
    pub(super) reported: Mutex<Vec<SurfaceMsg>>,
    pub(super) retired: Mutex<Vec<Vec<usize>>>,
}

impl CaptureState {
    const fn new() -> Self {
        Self {
            atomics: CaptureAtomics::new(),
            start: std::sync::LazyLock::new(std::time::Instant::now),
            link: Mutex::new("video.capture.link", LinkState::new()),
            reported: Mutex::new("video.capture.reported", Vec::new()),
            retired: Mutex::new("video.capture.retired", Vec::new()),
        }
    }

    /// Installs a new ring link (or `None` to disable), resetting pacing, frame-time
    /// stats, and reported surfaces. Returns `(was_enabled, new_epoch)`.
    pub(super) fn apply_link(&self, link: Option<Arc<link::Link>>, pixels: bool) -> (bool, u64) {
        let ok = link.is_some();
        self.atomics.pixels.store(pixels, Ordering::Release);
        crate::sys::lock(&self.link).replace(link);
        pace::PACE.reset();
        // A new setup gets new sets: none of the old ones is drawn or reported again.
        self.atomics.current.store(0, Ordering::Release);
        self.atomics.current_at.store(0, Ordering::Release);
        crate::sys::lock(&self.reported).clear();
        let epoch = self.atomics.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let was = self.atomics.enabled.swap(ok, Ordering::AcqRel);
        if !ok {
            cloak::sync_cloak(0);
        }
        (was, epoch)
    }

    /// Resets all session-scoped capture state (link, frame-time window, pacing,
    /// reported surfaces, active flags, and DWM cloaking) for teardown or test
    /// isolation. Monotonic `generation` and `epoch` counters are preserved (with
    /// `epoch` incremented) so in-flight capture objects detect the reset.
    #[cfg(test)]
    pub(super) fn reset(&self) {
        self.apply_link(None, false);
        cloak::CLOAK.reset();
        super::super::reset_higher_layer();
    }
}

pub(super) static STATE: CaptureState = CaptureState::new();

pub(super) fn mono_us() -> u64 {
    STATE.start.elapsed().as_micros() as u64 + 1
}

pub(super) fn now_ms() -> u64 {
    STATE.start.elapsed().as_millis() as u64
}
