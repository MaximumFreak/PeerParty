//! Process-wide capture session state.
//!
//! Leaf module: sibling modules (`cloak`, `link`, `pace`, `ring`) depend downward on
//! `super::state::STATE` rather than upward on `super::STATE`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

use peerparty_base::sync::traced::Mutex;
use peerparty_protocol::ipc::SurfaceMsg;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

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

/// The session's ring block, frame event, and optional pace event, mapped and opened.
pub(super) struct Link {
    pub(super) map: HANDLE,
    pub(super) view: *mut u8,
    pub(super) event: HANDLE,
    /// Auto-reset event signalled by the compositor right after `Present(1, 0)`.
    pub(super) pace: HANDLE,
    /// A ring in a file (`ShmBacking::FileMmap`): its directory, as the session names it
    /// (where pixel files go).
    pub(super) dir: Option<String>,
}

// SAFETY: `Link` owns valid Win32 handles and a mapped view synchronized via `STATE.link`.
unsafe impl Send for Link {}
// SAFETY: Shared access to `RingHeader` uses atomic operations only.
unsafe impl Sync for Link {}

impl Drop for Link {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        // SAFETY: `self` owns `view`, `map`, and any non-null `event`/`pace` handles.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.cast(),
            });
            CloseHandle(self.map);
            if !self.event.is_null() {
                CloseHandle(self.event);
            }
            if !self.pace.is_null() {
                CloseHandle(self.pace);
            }
        }
    }
}

/// Process-local rolling frame-interval window (120 frames ≈ 2 s at 60 FPS) used to
/// compute true 1% Low FPS, worst frame spike, and pacing jitter with ~10 ns per-frame
/// overhead and a single relaxed atomic write to `RingHeader::perf_summary` every 250 ms.
pub(super) struct FrameTimeWindow {
    samples: [u32; 120],
    len: usize,
    cursor: usize,
    last_us: u64,
    last_flush_us: u64,
}

impl FrameTimeWindow {
    pub(super) const fn new() -> Self {
        Self {
            samples: [0; 120],
            len: 0,
            cursor: 0,
            last_us: 0,
            last_flush_us: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.len = 0;
        self.cursor = 0;
        self.last_us = 0;
        self.last_flush_us = 0;
    }

    /// Records one frame present at monotonic timestamp `now_us` and returns
    /// `Some((avg_us, p99_us, max_us, jitter_us))` once every ~250 ms.
    pub(super) fn record(&mut self, now_us: u64) -> Option<(u32, u32, u32, u32)> {
        let prev = self.last_us;
        self.last_us = now_us;
        if prev == 0 || now_us <= prev {
            return None;
        }
        let dt = now_us - prev;
        // Ignore multi-second stalls (loading screen / alt-tab) from polluting steady pacing.
        if !(100..=1_000_000).contains(&dt) {
            return None;
        }
        if let Some(slot) = self.samples.get_mut(self.cursor) {
            *slot = dt as u32;
        }
        self.cursor = (self.cursor + 1) % self.samples.len();
        if self.len < self.samples.len() {
            self.len += 1;
        }
        if self.len < 4 || now_us.saturating_sub(self.last_flush_us) < 250_000 {
            return None;
        }
        self.last_flush_us = now_us;
        let n = self.len;
        let mut sorted = [0u32; 120];
        let (Some(dst), Some(src)) = (sorted.get_mut(..n), self.samples.get(..n)) else {
            return None;
        };
        dst.copy_from_slice(src);
        dst.sort_unstable();
        let sum: u64 = dst.iter().map(|&v| u64::from(v)).sum();
        let avg = (sum / n as u64) as u32;
        // True 1% low = average of worst 1% (at least 1 frame) or 99th percentile.
        let p99_idx = ((n * 99) / 100).min(n.saturating_sub(1));
        let p99 = dst.get(p99_idx).copied().unwrap_or(avg);
        let max = dst.last().copied().unwrap_or(avg);
        // Mean absolute deviation from average (fast, overflow-free, correlates directly with stutter).
        let mad_sum: u64 = dst.iter().map(|&v| u64::from(v.abs_diff(avg))).sum();
        let jitter = (mad_sum / n as u64) as u32;
        Some((avg, p99, max, jitter))
    }
}

/// Active shared-memory ring link paired with its rolling frame-time statistics window.
pub(super) struct LinkState {
    pub(super) link: Option<Arc<Link>>,
    pub(super) frame_window: FrameTimeWindow,
}

impl LinkState {
    const fn new() -> Self {
        Self {
            link: None,
            frame_window: FrameTimeWindow::new(),
        }
    }

    pub(super) fn replace(&mut self, link: Option<Arc<Link>>) {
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
}

pub(super) static STATE: CaptureState = CaptureState::new();

pub(super) const GENERIC_ALL: u32 = 0x1000_0000;

/// D3D11/D3D12 fences return `u64::MAX` from `GetCompletedValue()` when the device has
/// been removed or reset (TDR).
pub(super) fn is_fence_device_removed(completed: u64) -> bool {
    completed == u64::MAX
}

pub(super) use peerparty_base::wide_str as wide;

/// Which `HostMsg::Capture` the current setup is (part of every capture's "made for", so
/// a set made before it is never kept).
pub fn epoch() -> u64 {
    STATE
        .atomics
        .epoch
        .load(std::sync::atomic::Ordering::Acquire)
}

/// Whether the session wants the frames, and has said where they go.
pub fn enabled() -> bool {
    STATE
        .atomics
        .enabled
        .load(std::sync::atomic::Ordering::Acquire)
}

/// Whether the session wants the frames as pixels rather than shared textures.
pub fn pixels() -> bool {
    STATE
        .atomics
        .pixels
        .load(std::sync::atomic::Ordering::Acquire)
}

/// The next generation number.
pub fn next_generation() -> u32 {
    STATE
        .atomics
        .generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
        .wrapping_add(1)
        .max(1)
}

/// What a set of frames is: its size, `DXGI_FORMAT` and colour space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kind {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub color_space: u32,
}

/// The typeless format of a back buffer's format family, so a copy works whichever view
/// format (sRGB or not) the game gave its buffers; the compositor reads it as UNORM.
pub fn typeless(format: u32) -> u32 {
    match format {
        27..=29 => 27,      // R8G8B8A8
        87 | 90 | 91 => 90, // B8G8R8A8
        88 | 92 | 93 => 92, // B8G8R8X8
        23..=25 => 23,      // R10G10B10A2
        9..=14 => 9,        // R16G16B16A16
        f => f,
    }
}

/// The typed format of a typeless one (for resolving multisampled buffers).
pub(super) fn typed(format: u32) -> u32 {
    match format {
        27 => 28,
        90 => 87,
        92 => 88,
        23 => 24,
        9 => 10,
        f => f,
    }
}

pub(super) fn mono_us() -> u64 {
    STATE.start.elapsed().as_micros() as u64 + 1
}

pub(super) fn now_ms() -> u64 {
    STATE.start.elapsed().as_millis() as u64
}
