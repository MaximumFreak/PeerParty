//! The session window drawing the copies' frames itself (compositor.rs), from the shared
//! textures their hooks copy each frame into (`protocol::frame_ring`, hook/src/video/
//! capture.rs).
//!
//! A thread of its own owns a Direct3D 11 device on the adapter the copies render on and
//! a flip-model swap chain on the session's window. It sleeps until a copy publishes a
//! frame (the session's frame event) or the panes change, waits for the swap chain to have
//! room (frame latency 1), takes each copy's newest finished frame (`RingHeader::take`),
//! has the GPU wait for its content fence, draws it scaled into the copy's pane, presents
//! with vsync, and signals each copy's release fence after. The CPU never waits for a
//! copy, and a copy never waits for it.
//!
//! A pane whose copy's shared textures fail to open here (another adapter or a graphics
//! device failure) reports its failure through `failed` so the window can fall back to a
//! DWM thumbnail for that pane alone; `live` says which panes this draws.
//!
//! Colour: each copy's frames come with the colour space its game set (`SurfaceMsg::
//! color_space`): sRGB, scRGB (linear float) or HDR10 (PQ-encoded BT.2020). On a monitor
//! Windows runs in HDR, the swap chain is 16-bit float scRGB: SDR panes are decoded to
//! linear light at Windows' SDR white level (the "SDR content brightness" slider), scRGB
//! ones go as they are, HDR10 ones are decoded from PQ to nits and BT.709 primaries, so
//! mixed panes all look as they would on their own and Windows maps the result to the
//! display. On an SDR monitor the swap chain is 8-bit sRGB: SDR panes go as they are and
//! HDR ones are tone-mapped down (`roll_off`). Which one the monitor is gets looked at
//! again when the window moves to another and once a second (HDR turned on or off, the
//! SDR white level moved).

mod display;
mod draw;
mod pane;
mod render_loop;
mod renderer;
#[cfg(test)]
mod tests;
mod types;

use peerparty_base::sync::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use render_loop::{pack_size_override, run};
pub use types::{
    FULL_UV, PaneDraw, PaneToast, RingBlock, SharedSurface, StageTransform, WakeHandle,
};
use types::{Handle, Shared, UiLayers, system_proc, token, wide};

/// Resolves an exported function pointer from a DLL in System32.
pub fn system_proc_pub(dll: &str, name: &std::ffi::CStr) -> Option<usize> {
    system_proc(dll, name)
}

/// Creates a DXGI 1.1 factory (`CreateDXGIFactory1` from System32) for adapter LUID lookup.
pub fn dxgi_factory_pub()
-> Option<peerparty_base::com::ComPtr<peerparty_base::com::dxgi::IDXGIFactory1>> {
    display::factory()
}

/// Returns the DXGI adapter LUID that owns `surface`'s shared textures, if GPU-backed.
pub fn shared_surface_luid(surface: &SharedSurface) -> Option<peerparty_base::com::dxgi::Luid> {
    let h = surface.textures[0];
    if h.is_null() {
        return None;
    }
    display::luid_of(h)
}

/// The drawing thread of one session window.
pub struct Gpu {
    shared: Arc<Shared>,
    wake: Arc<WakeHandle>,
    _frames: Arc<Handle>,
    /// The frame event's name, for the copies' hooks (`HostMsg::Capture`).
    pub event_name: String,
    thread: Option<JoinHandle<()>>,
    /// `stop` gave up waiting for the thread.
    left_running: bool,
}

impl Gpu {
    /// The thread for window `hwnd`. Nothing is made on the GPU until a copy's textures
    /// come.
    pub fn start(hwnd: HWND) -> Option<Gpu> {
        Gpu::start_inner(hwnd, true)
    }

    #[cfg(test)]
    fn start_for_test(hwnd: HWND) -> Option<Gpu> {
        Gpu::start_inner(hwnd, false)
    }

    fn start_inner(hwnd: HWND, pause_on_occluded: bool) -> Option<Gpu> {
        let event_name = format!(r"Local\peerparty-frames-{}-{}", std::process::id(), token());
        let wide_name = wide(&event_name);
        // Auto-reset: one wake per burst of frames.
        // SAFETY: `wide_name` is NUL-terminated for the duration of `CreateEventW`.
        let frames = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide_name.as_ptr()) };
        // SAFETY: Unnamed auto-reset event creation takes no borrowed pointers.
        let wake = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if frames.is_null() || wake.is_null() {
            for h in [frames, wake] {
                if !h.is_null() {
                    // SAFETY: `h` is owned exclusively by this branch and closed once.
                    unsafe { CloseHandle(h) };
                }
            }
            return None;
        }
        let shared = Arc::new(Shared {
            want: Mutex::new((0, Vec::new())),
            want_rev: std::sync::atomic::AtomicU64::new(0),
            live: Mutex::new(Vec::new()),
            failed: Mutex::new(Vec::new()),
            device_failed: AtomicBool::new(false),
            ui: Mutex::new(UiLayers::default()),
            ui_rev: std::sync::atomic::AtomicU64::new(0),
            stage: Mutex::new((0, None)),
            stage_rev: std::sync::atomic::AtomicU64::new(0),
            sync_interval: AtomicU32::new(1),
            need_transparency: AtomicBool::new(true),
            session_any_visible: AtomicBool::new(false),
            presented_rev: std::sync::atomic::AtomicU64::new(0),
            presented_size: std::sync::atomic::AtomicU64::new(0),
            target_size_override: std::sync::atomic::AtomicU64::new(0),
            composition_active: AtomicBool::new(false),
            state_rev: std::sync::atomic::AtomicU64::new(0),
            hold_frame: AtomicBool::new(false),
            instant_present: AtomicBool::new(false),
            display_changed: AtomicBool::new(false),
            quit: AtomicBool::new(false),
        });
        let (frames, wake) = (Arc::new(Handle(frames)), Arc::new(WakeHandle::new(wake)));
        let (s, f, w, h) = (shared.clone(), frames.clone(), wake.clone(), hwnd as usize);
        let thread = std::thread::Builder::new()
            .name("peerparty-compositor".into())
            .spawn(move || run(h, &s, f.0, w, pause_on_occluded))
            .ok()?;
        Some(Gpu {
            shared,
            wake,
            _frames: frames,
            event_name,
            thread: Some(thread),
            left_running: false,
        })
    }

    /// Sets whether any monitor in the session currently shows a visible pane (so hidden
    /// panes on other monitors still receive `FLAG_HIDDEN` during zoom).
    pub fn set_session_any_visible(&self, any: bool) {
        if self.shared.session_any_visible.swap(any, Ordering::Release) != any {
            // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// The panes to draw, by copy.
    pub fn set(&self, panes: Vec<PaneDraw>) {
        self.shared.hold_frame.store(false, Ordering::Release);
        let mut w = self.shared.want.lock();
        if w.1 != panes {
            w.0 = w.0.wrapping_add(1);
            w.1 = panes;
            self.shared.want_rev.store(w.0, Ordering::Release);
            drop(w);
            // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Sets the DXGI `Present` sync interval (`0` = unsynced, `1` = full refresh,
    /// `2` = 1/2, `3` = 1/3).
    pub fn set_sync_interval(&self, interval: u8) {
        let clamped = u32::from(interval.min(4));
        if self.shared.sync_interval.swap(clamped, Ordering::AcqRel) != clamped {
            // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Wakes the background display probe thread to re-check HDR / SDR white-level
    /// settings immediately after a display configuration change (`WM_DISPLAYCHANGE`).
    pub fn notify_display_changed(&self) {
        self.shared.display_changed.store(true, Ordering::Release);
        // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
        unsafe { SetEvent(self.wake.0) };
    }

    /// Whether DirectComposition transparency is needed for GDI labels or fallback DWM
    /// thumbnails. When false, the compositor uses an opaque HWND flip-model swap chain
    /// so Windows can promote it to Independent Flip (bypassing DWM composition).
    pub fn set_transparency(&self, need: bool) {
        if self.shared.need_transparency.swap(need, Ordering::AcqRel) != need {
            // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Whether pane `i` is drawn here (its thumbnail hidden).
    pub fn live(&self, i: usize) -> bool {
        self.shared.live.lock().get(i).copied().unwrap_or(false)
    }

    /// Whether the GPU device itself failed to initialize.
    pub fn device_failed(&self) -> bool {
        self.shared.device_failed.load(Ordering::Acquire)
    }

    /// Whether pane `i` (or the GPU device itself) failed to open/draw its frames.
    pub fn failed(&self, i: usize) -> bool {
        self.shared.device_failed.load(Ordering::Acquire)
            || self.shared.failed.lock().get(i).copied().unwrap_or(false)
    }

    /// Monotonic revision incremented whenever any pane's `live`, `failed`, or `device_failed`
    /// state changes on the render thread.
    pub fn state_rev(&self) -> u64 {
        self.shared.state_rev.load(Ordering::Acquire)
    }

    /// Queues an `egui` underlay texture delta in-order without waking the render thread
    /// (used by offscreen warm-up passes prior to submitting the first `set_underlay`).
    pub fn queue_underlay_delta(&self, delta: egui::TexturesDelta) {
        if delta.is_empty() {
            return;
        }
        let mut ui = self.shared.ui.lock();
        ui.underlay_deltas.push(delta);
    }

    /// Queues an `egui` overlay texture delta in-order without waking the render thread
    /// (used by offscreen warm-up passes prior to `swap_underlay_to_overlay` or `set_overlay`).
    pub fn queue_overlay_delta(&self, delta: egui::TexturesDelta) {
        if delta.is_empty() {
            return;
        }
        let mut ui = self.shared.ui.lock();
        ui.overlay_deltas.push(delta);
    }

    /// Holds the last presented swap-chain frame without presenting or switching swap chains
    /// while `panes` is empty (used across `morph_to_session` and `reset_for_idle`
    /// handoffs so `SetWindowPos` never races with a half-resized or empty frame).
    pub fn set_hold_frame(&self, hold: bool) {
        self.shared.hold_frame.store(hold, Ordering::Release);
    }

    /// Updates GPU Layer 0 (underlay / launcher shell) and queues any `egui` texture deltas.
    pub fn set_underlay(
        &self,
        layer: Option<super::gpu_egui::EguiLayer>,
        delta: egui::TexturesDelta,
    ) {
        let layer = layer.map(Arc::new);
        let mut ui = self.shared.ui.lock();
        let _prev_underlay = std::mem::replace(&mut ui.underlay, layer);
        if !delta.is_empty() {
            ui.underlay_deltas.push(delta);
        }
        ui.rev = ui.rev.wrapping_add(1);
        self.shared.ui_rev.store(ui.rev, Ordering::Release);
        self.shared.hold_frame.store(false, Ordering::Release);
        drop(ui);
        // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
        unsafe { SetEvent(self.wake.0) };
    }

    /// Atomically installs a DirectComposition `target_size_override` together with a new
    /// Layer 0 (underlay) frame, clears `hold_frame`, and wakes the render thread once so
    /// `ResizeBuffers` never races ahead to present a stale Library frame at the new size.
    pub fn set_underlay_with_size_override(
        &self,
        layer: Option<super::gpu_egui::EguiLayer>,
        delta: egui::TexturesDelta,
        size_override: Option<(u32, u32)>,
    ) {
        let layer = layer.map(Arc::new);
        let mut ui = self.shared.ui.lock();
        let _prev_underlay = std::mem::replace(&mut ui.underlay, layer);
        if !delta.is_empty() {
            ui.underlay_deltas.push(delta);
        }
        ui.rev = ui.rev.wrapping_add(1);
        self.shared.ui_rev.store(ui.rev, Ordering::Release);
        self.shared
            .target_size_override
            .store(pack_size_override(size_override), Ordering::Release);
        self.shared.instant_present.store(true, Ordering::Release);
        self.shared.hold_frame.store(false, Ordering::Release);
        drop(ui);
        // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
        unsafe { SetEvent(self.wake.0) };
    }

    /// Updates GPU Layer 2 (live overlay / Layout Studio / Input Stage) and queues any
    /// `egui` texture deltas.
    pub fn set_overlay(
        &self,
        layer: Option<super::gpu_egui::EguiLayer>,
        delta: egui::TexturesDelta,
    ) {
        let layer = layer.map(Arc::new);
        let mut ui = self.shared.ui.lock();
        let _prev_overlay = std::mem::replace(&mut ui.overlay, layer);
        if !delta.is_empty() {
            ui.overlay_deltas.push(delta);
        }
        ui.rev = ui.rev.wrapping_add(1);
        self.shared.ui_rev.store(ui.rev, Ordering::Release);
        self.shared.hold_frame.store(false, Ordering::Release);
        drop(ui);
        // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
        unsafe { SetEvent(self.wake.0) };
    }

    /// Atomically clears Layer 0 (underlay) and evicts its texture cache while installing
    /// Layer 2 (overlay) and `stage`, releasing `hold_frame` and waking the render thread
    /// once so the handoff completes in a single `Present()` with zero empty/black frame.
    pub fn swap_underlay_to_overlay(
        &self,
        layer: Option<super::gpu_egui::EguiLayer>,
        delta: egui::TexturesDelta,
        stage: Option<StageTransform>,
    ) {
        let layer = layer.map(Arc::new);
        {
            let mut s = self.shared.stage.lock();
            if s.1 != stage {
                s.0 = s.0.wrapping_add(1);
                s.1 = stage;
                self.shared.stage_rev.store(s.0, Ordering::Release);
            }
        }
        let mut ui = self.shared.ui.lock();
        let _prev_underlay = ui.underlay.take();
        for mut d in ui.underlay_deltas.drain(..) {
            d.clear();
        }
        ui.evict_underlay = true;
        let _prev_overlay = std::mem::replace(&mut ui.overlay, layer);
        if !delta.is_empty() {
            ui.overlay_deltas.push(delta);
        }
        ui.rev = ui.rev.wrapping_add(1);
        self.shared.ui_rev.store(ui.rev, Ordering::Release);
        self.shared.hold_frame.store(false, Ordering::Release);
        drop(ui);
        // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
        unsafe { SetEvent(self.wake.0) };
    }

    /// Resets session panes, stage zoom, overlay textures, and sync/transparency flags so
    /// the same persistent `Gpu` and D3D11 device seamlessly return to idle launcher mode.
    pub fn reset_for_idle(&self) {
        {
            let mut w = self.shared.want.lock();
            if !w.1.is_empty() {
                w.0 = w.0.wrapping_add(1);
                w.1.clear();
                self.shared.want_rev.store(w.0, Ordering::Release);
            }
        }
        self.shared
            .session_any_visible
            .store(false, Ordering::Release);
        {
            let mut s = self.shared.stage.lock();
            if s.1.take().is_some() {
                s.0 = s.0.wrapping_add(1);
                self.shared.stage_rev.store(s.0, Ordering::Release);
            }
        }
        let has_underlay = {
            let mut ui = self.shared.ui.lock();
            ui.overlay = None;
            for mut d in ui.overlay_deltas.drain(..) {
                d.clear();
            }
            ui.evict_overlay = true;
            ui.rev = ui.rev.wrapping_add(1);
            self.shared.ui_rev.store(ui.rev, Ordering::Release);
            ui.underlay.is_some()
        };
        self.shared.sync_interval.store(1, Ordering::Release);
        self.shared
            .need_transparency
            .store(false, Ordering::Release);
        self.shared.hold_frame.store(true, Ordering::Release);
        // Do not wake the render thread to present an empty black frame while `underlay` is
        // `None`; the reset and overlay eviction will apply atomically when `shell_win` submits
        // the first Library `set_underlay` frame.
        if has_underlay {
            // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Clears GPU Layer 2 (overlay / Layout Studio) immediately.
    pub fn clear_overlay(&self) {
        let mut ui = self.shared.ui.lock();
        if ui.overlay.take().is_some() {
            ui.rev = ui.rev.wrapping_add(1);
            self.shared.ui_rev.store(ui.rev, Ordering::Release);
            drop(ui);
            // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Sets (or clears) the GPU stage zoom transform mapping Layer 1 game panes into a
    /// zoomed-out frame without resizing the running games.
    pub fn set_stage_transform(&self, stage: Option<StageTransform>) {
        let mut s = self.shared.stage.lock();
        if s.1 != stage {
            s.0 = s.0.wrapping_add(1);
            s.1 = stage;
            self.shared.stage_rev.store(s.0, Ordering::Release);
            drop(s);
            // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// True while the render thread is actively presenting through DirectComposition.
    pub fn is_composition(&self) -> bool {
        self.shared.composition_active.load(Ordering::Acquire)
    }

    /// Clears any active DirectComposition render-size override without spuriously waking
    /// the render thread once `SetWindowPos` has already matched the HWND to that size.
    pub fn clear_target_size_override(&self) {
        self.shared.target_size_override.store(0, Ordering::Release);
    }

    /// Ref-counted Win32 event handle that wakes the compositor thread immediately (e.g.
    /// when a dedicated Raw Input mouse moves a GPU virtual cursor on a static frame).
    pub fn wake_handle(&self) -> Arc<WakeHandle> {
        self.wake.clone()
    }

    /// Current DXGI `Present()` sequence number.
    pub fn present_seq(&self) -> u64 {
        self.shared.presented_rev.load(Ordering::Acquire)
    }

    /// Waits up to `timeout` for the render thread to complete at least one `Present()`
    /// past `after`, ensuring seamless zero-flash window handoffs.
    pub fn wait_for_present(&self, after: u64, timeout: std::time::Duration) {
        let start = std::time::Instant::now();
        let deadline = start + timeout;
        while self.shared.presented_rev.load(Ordering::Acquire) <= after {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            // Yield briefly during the first 4 ms so a VSync-aligned instant Present wakes
            // in sub-millisecond time instead of burning a full 15.6 ms OS timer tick.
            if now.duration_since(start) < std::time::Duration::from_millis(4) {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    /// Waits up to `timeout` for the render thread to complete a `Present()` past `after`
    /// at `size` (when non-zero), pumping inter-thread sent messages so DXGI calls on the
    /// render thread never stall the window thread, and returning early if minimized or
    /// resized again mid-wait.
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque Win32 handle, not a dereferenced pointer"
    )]
    pub fn wait_for_present_size(
        &self,
        hwnd: HWND,
        after: u64,
        size: (u32, u32),
        timeout: std::time::Duration,
    ) {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetClientRect, IsIconic, MSG, PM_NOREMOVE, PeekMessageW,
        };
        let want = if size.0 > 0 && size.1 > 0 {
            ((size.0 as u64) << 32) | (size.1 as u64)
        } else {
            0
        };
        let start = std::time::Instant::now();
        let deadline = start + timeout;
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            // SAFETY: `IsIconic` safely queries any HWND.
            if unsafe { IsIconic(hwnd) } != 0 {
                break;
            }
            // SAFETY: `MSG` is a POD Win32 struct where all-zero is valid.
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            // SAFETY: `msg` is initialized and `PM_NOREMOVE` only peeks queued messages.
            unsafe {
                let _ = PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            }
            let rev = self.shared.presented_rev.load(Ordering::Acquire);
            if rev > after {
                if want == 0 || self.shared.presented_size.load(Ordering::Acquire) == want {
                    break;
                }
                let override_size = if self.shared.composition_active.load(Ordering::Acquire) {
                    self.shared.target_size_override.load(Ordering::Acquire)
                } else {
                    0
                };
                if override_size != 0 {
                    if override_size != want {
                        break;
                    }
                } else {
                    // SAFETY: `RECT` is a POD Win32 struct where all-zero is valid.
                    let mut r: RECT = unsafe { std::mem::zeroed() };
                    // SAFETY: `r` is initialized and `GetClientRect` safely validates `hwnd`.
                    if unsafe { GetClientRect(hwnd, &mut r) } != 0 {
                        let cur = (((r.right - r.left).max(1) as u64) << 32)
                            | ((r.bottom - r.top).max(1) as u64);
                        if cur != want {
                            break;
                        }
                    }
                }
            }
            // Yield briefly during the first 4 ms so a VSync-aligned instant Present wakes
            // in sub-millisecond time instead of burning a full 15.6 ms OS timer tick.
            if now.duration_since(start) < std::time::Duration::from_millis(4) {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Gpu {
    /// Ends the drawing thread, waiting a few seconds at most: whether it has ended (and
    /// no longer draws in the window). Once is enough; later calls say the same.
    pub fn stop(&mut self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        self.shared.quit.store(true, Ordering::Release);
        // SAFETY: `self.wake.0` is a valid event handle owned by `self.wake`.
        unsafe { SetEvent(self.wake.0) };
        let Some(t) = self.thread.take() else {
            return !self.left_running;
        };
        // DXGI may be sending the window a message from that thread: this one (the
        // window's) keeps answering them while it waits, for a few seconds at most.
        let start = std::time::Instant::now();
        while !t.is_finished() && start.elapsed() < std::time::Duration::from_secs(3) {
            // SAFETY: `MSG` is a POD Win32 struct where all-zero is valid.
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            // SAFETY: `msg` is initialized and `PeekMessageW` writes valid Win32 messages into it.
            while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                // SAFETY: `msg` was just returned by `PeekMessageW`.
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if t.is_finished() {
            let _ = t.join();
            return true;
        }
        // Else it's left to finish on its own, with its events.
        eprintln!(
            "peerparty: session: the window's drawing thread hasn't stopped after 3 s; it is left to finish on its own"
        );
        self.left_running = true;
        false
    }
}
