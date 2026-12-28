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

use peerparty_base::sync::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_protocol::ipc::SurfaceMsg;
use peerparty_protocol::session::PaneRect;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use render_loop::{pack_size_override, run};

use peerparty_base::wide_str as wide;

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

/// A function of a DLL in System32 (main.rs `only_system_dlls`). Each DLL is loaded once
/// and stays (the display is looked at every second; loading it each time added a
/// reference every time).
fn system_proc(dll: &str, name: &std::ffi::CStr) -> Option<usize> {
    use std::collections::HashMap;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    static LOADED: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
    let m = {
        let mut l = LOADED.lock();
        let l = l.get_or_insert_with(HashMap::new);
        match l.get(dll) {
            Some(&m) => m,
            None => {
                let wide_dll = wide(dll);
                // SAFETY: `wide_dll` is NUL-terminated and restricts loading to System32.
                let m = unsafe {
                    LoadLibraryExW(
                        wide_dll.as_ptr(),
                        std::ptr::null_mut(),
                        LOAD_LIBRARY_SEARCH_SYSTEM32,
                    )
                } as usize;
                if m == 0 {
                    return None;
                }
                l.insert(dll.to_string(), m);
                m
            }
        }
    };
    // SAFETY: `m` is a loaded System32 module handle and `name` is a valid C string.
    unsafe { GetProcAddress(m as _, name.as_ptr().cast()) }.map(|f| f as usize)
}

/// A random suffix for the names nothing should guess.
fn token() -> String {
    peerparty_base::hex(&peerparty_base::random_array::<8>())
}

// --- What the session and its copies' hooks share -------------------------------------

pub use super::ring::RingBlock;

/// One generation of a copy's textures and fences, duplicated into this process; or of
/// its frames as pixels (`PEERPARTY_COMPOSITOR=pixels`, `ring::pixel_frames`), which the
/// window uploads itself.
pub struct SharedSurface {
    /// Monotonic surface generation counter from the copy's capture hook.
    pub generation: u32,
    /// The copy's process (its log takes the pane's frame counts).
    pub pid: u32,
    textures: [HANDLE; SLOTS],
    content: HANDLE,
    release: HANDLE,
    /// DXGI pixel format of the shared textures or pixel frames.
    pub format: u32,
    /// DXGI color space identifier for the frames.
    pub color_space: u32,
    /// The frames' width and height: what the pane is fitted to.
    pub size: (u32, u32),
    pixels: Option<super::ring::PixelFrames>,
}

// SAFETY: `SharedSurface` owns duplicated OS handles and immutable metadata only.
unsafe impl Send for SharedSurface {}
// SAFETY: Shared references never mutate or close the handles owned by `SharedSurface`.
unsafe impl Sync for SharedSurface {}

impl SharedSurface {
    /// Returns the duplicated shared D3D11 texture handles for all ring slots.
    pub fn texture_handles(&self) -> &[HANDLE; SLOTS] {
        &self.textures
    }

    /// Returns the duplicated `(content, release)` GPU fence handles.
    pub fn fence_handles(&self) -> (HANDLE, HANDLE) {
        (self.content, self.release)
    }

    /// Returns the CPU shared-memory pixel frames backing this surface, if in pixel mode.
    pub fn pixel_frames(&self) -> Option<&super::ring::PixelFrames> {
        self.pixels.as_ref()
    }

    /// The handles of a `surface`, duplicated out of the copy's process `pid`.
    pub fn duplicate(m: &SurfaceMsg) -> Option<SharedSurface> {
        use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE,
        };
        if m.pixels.is_some() {
            let p = super::ring::PixelFrames::open(m)?;
            return Some(SharedSurface {
                generation: m.generation,
                pid: m.pid,
                textures: [std::ptr::null_mut(); SLOTS],
                content: std::ptr::null_mut(),
                release: std::ptr::null_mut(),
                format: m.format,
                color_space: m.color_space,
                size: (m.width, m.height),
                pixels: Some(p),
            });
        }
        // SAFETY: `OpenProcess` with `PROCESS_DUP_HANDLE` is safe for any PID.
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, m.pid) };
        if process.is_null() {
            return None;
        }
        let dup = |h: u64| -> Option<HANDLE> {
            let mut out: HANDLE = std::ptr::null_mut();
            // SAFETY: `process` is valid and `out` is an initialized stack local.
            let ok = unsafe {
                DuplicateHandle(
                    process,
                    h as usize as HANDLE,
                    GetCurrentProcess(),
                    &mut out,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            } != 0;
            (ok && !out.is_null()).then_some(out)
        };
        let mut s = SharedSurface {
            generation: m.generation,
            pid: m.pid,
            textures: [std::ptr::null_mut(); SLOTS],
            content: std::ptr::null_mut(),
            release: std::ptr::null_mut(),
            format: m.format,
            color_space: m.color_space,
            size: (m.width, m.height),
            pixels: None,
        };
        let mut ok = m.textures.len() == SLOTS;
        for (i, h) in m.textures.iter().enumerate().take(SLOTS) {
            match dup(*h) {
                Some(d) => s.textures[i] = d,
                None => ok = false,
            }
        }
        match (dup(m.content), dup(m.release)) {
            (Some(c), Some(r)) => (s.content, s.release) = (c, r),
            (c, r) => {
                ok = false;
                for h in [c, r].into_iter().flatten() {
                    // SAFETY: `h` is a duplicated handle owned exclusively by this branch.
                    unsafe { CloseHandle(h) };
                }
            }
        }
        // SAFETY: `process` is non-null and owned exclusively by this function.
        unsafe { CloseHandle(process) };
        ok.then_some(s)
    }
}

impl Drop for SharedSurface {
    fn drop(&mut self) {
        for h in self
            .textures
            .into_iter()
            .chain([self.content, self.release])
        {
            if !h.is_null() {
                // SAFETY: Each non-null handle is owned by `self` and closed once on drop.
                unsafe { CloseHandle(h) };
            }
        }
    }
}

/// Full-texture UV rectangle `[u0, v0, u1, v1]`.
pub const FULL_UV: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

pub use crate::geometry::StageTransform;

/// Premultiplied BGRA8 corner toast bitmap positioned inside a pane's un-zoomed rect.
pub struct PaneToast {
    /// Horizontal offset in pixels relative to the pane's un-zoomed rect.
    pub x: i32,
    /// Vertical offset in pixels relative to the pane's un-zoomed rect.
    pub y: i32,
    /// Bitmap width in pixels.
    pub width: u32,
    /// Bitmap height in pixels.
    pub height: u32,
    /// Premultiplied BGRA8 pixels (`width * height * 4` bytes).
    pub bgra: Vec<u8>,
}

/// What a pane shows: where, its source UV crop, draw Z-order, clockwise 90° rotation,
/// whether CAS sharpening applies when upscaled, from which ring, which textures, and
/// optional input SHM for multi-mouse GPU virtual cursor rendering.
#[derive(Clone)]
pub struct PaneDraw {
    /// Destination pixel rectangle on the swap chain.
    pub dest: PaneRect,
    /// Un-zoomed display pane rect on this monitor (for positioning per-pane overlays
    /// such as corner toasts inside the pane even before the first game frame arrives).
    pub pane: PaneRect,
    /// Source UV sub-rectangle `[u0, v0, u1, v1]` in `0.0..=1.0` (`FULL_UV` for Fit/Stretch,
    /// centered crop for `PaneFit::Fill`).
    pub uv: [f32; 4],
    /// Draw order (higher draws on top, for Picture-in-Picture overlays).
    pub z: u8,
    /// Clockwise 90-degree rotation (`0` = 0°, `1` = 90° CW, `2` = 180°, `3` = 270° CW).
    pub rotation: u8,
    /// Apply single-pass Contrast Adaptive Sharpening (CAS) when scaling the source up.
    pub sharpen: bool,
    /// Shared frame ring block for this pane's copy, if attached.
    pub ring: Option<Arc<RingBlock>>,
    /// Duplicated shared surface handles or pixel buffer for this pane, if attached.
    pub surface: Option<Arc<SharedSurface>>,
    /// Input shared memory for reading live `FastMouseBlock`, `CursorChannel`, and
    /// `CursorBitmapSlot` when multi-mouse GPU virtual cursors are active.
    pub input: Option<Arc<peerparty_input::input_hub::InputMapping>>,
    /// RGBA player accent color used for the built-in fallback cursor outline.
    pub accent: [u8; 4],
    /// Optional per-pane corner toast drawn inside this pane in Layer 1 (under Shell UI).
    pub toast: Option<Arc<PaneToast>>,
    /// Optional per-pane top-left performance HUD drawn inside this pane in Layer 1.
    pub hud: Option<Arc<PaneToast>>,
    /// True when borrowing another monitor's pane for cross-monitor Live Stage preview:
    /// never mutates ring ownership flags (`FLAG_COMPOSITOR_LIVE`/`FLAG_HIDDEN`/`stop_reading`/`presented`/release fence).
    pub preview: bool,
}

impl PartialEq for PaneDraw {
    fn eq(&self, o: &PaneDraw) -> bool {
        let same = |a: &Option<Arc<RingBlock>>, b: &Option<Arc<RingBlock>>| match (a, b) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_surface = match (&self.surface, &o.surface) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_input = match (&self.input, &o.input) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_toast = match (&self.toast, &o.toast) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_hud = match (&self.hud, &o.hud) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        self.dest == o.dest
            && self.pane == o.pane
            && self.uv == o.uv
            && self.z == o.z
            && self.rotation == o.rotation
            && self.sharpen == o.sharpen
            && self.accent == o.accent
            && self.preview == o.preview
            && same(&self.ring, &o.ring)
            && same_surface
            && same_input
            && same_toast
            && same_hud
    }
}

#[derive(Default)]
struct UiLayers {
    rev: u64,
    underlay: Option<Arc<super::gpu_egui::EguiLayer>>,
    underlay_deltas: Vec<egui::TexturesDelta>,
    evict_underlay: bool,
    overlay: Option<Arc<super::gpu_egui::EguiLayer>>,
    overlay_deltas: Vec<egui::TexturesDelta>,
    evict_overlay: bool,
}

impl Drop for UiLayers {
    fn drop(&mut self) {
        for mut d in self.underlay_deltas.drain(..) {
            d.clear();
        }
        for mut d in self.overlay_deltas.drain(..) {
            d.clear();
        }
    }
}

struct Shared {
    /// The panes wanted, and a count of changes.
    want: Mutex<(u64, Vec<PaneDraw>)>,
    /// Which panes the thread draws.
    live: Mutex<Vec<bool>>,
    /// Which panes failed to open their shared surface on this GPU device.
    failed: Mutex<Vec<bool>>,
    /// Whether the GPU device itself failed to initialize for the copies' adapter.
    device_failed: AtomicBool,
    /// GPU `egui` UI layers: Layer 0 (underlay / shell) and Layer 2 (overlay / Layout Studio).
    ui: Mutex<UiLayers>,
    /// Optional GPU stage zoom transform (zoom-out shell frame without resizing games).
    stage: Mutex<(u64, Option<StageTransform>)>,
    /// DXGI `Present` sync interval (`0` = unsynced / tearing when supported, `1` = full
    /// refresh, `2` = 1/2, `3` = 1/3).
    sync_interval: AtomicU32,
    /// Whether DirectComposition transparency is needed so GDI pane labels or fallback
    /// DWM thumbnails underneath the swap chain remain visible. False switches to an
    /// opaque HWND flip-model swap chain for Independent Flip and tearing support.
    need_transparency: AtomicBool,
    /// Whether ANY monitor in the session currently has a visible pane (used so zooming a
    /// pane on Monitor 1 still marks Monitor 2's hidden panes `FLAG_HIDDEN`).
    session_any_visible: AtomicBool,
    /// Monotonic counter incremented after each successful DXGI `Present()`.
    presented_rev: std::sync::atomic::AtomicU64,
    /// Packed `(width << 32) | height` of the swap chain at the latest `Present()`.
    presented_size: std::sync::atomic::AtomicU64,
    /// Optional packed `(width << 32) | height` render-size override (`0` = none) used to
    /// pre-render and commit a DirectComposition swap chain at its target fullscreen size
    /// before `SetWindowPos` grows the HWND.
    target_size_override: std::sync::atomic::AtomicU64,
    /// True while the render thread is actively presenting through DirectComposition
    /// (`r.composition && r.dcomp_dev != 0`).
    composition_active: AtomicBool,
    /// Monotonic counter incremented whenever `live`, `failed`, or `device_failed` changes.
    state_rev: std::sync::atomic::AtomicU64,
    /// When true (during `reset_for_idle`), hold the last presented frame instead of
    /// clearing to black when `panes.is_empty() && !has_ui`.
    hold_frame: AtomicBool,
    /// One-shot hint to present the next DirectComposition frame with `sync_interval = 0`
    /// (`Present(0, 0)` + `Commit()`) so a VSync-aligned fullscreen morph commits the new
    /// surface and `SetWindowPos` within the same DWM composition frame.
    instant_present: AtomicBool,
    quit: AtomicBool,
}

struct Handle(HANDLE);
// SAFETY: `Handle` owns a Win32 event handle that may be transferred across threads.
unsafe impl Send for Handle {}
// SAFETY: Win32 event handles are safe to share across threads for signaling/waiting.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is non-null, owned by `self`, and closed once on drop.
            unsafe { CloseHandle(self.0) };
        }
    }
}

pub use peerparty_input::wake::WakeHandle;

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
            live: Mutex::new(Vec::new()),
            failed: Mutex::new(Vec::new()),
            device_failed: AtomicBool::new(false),
            ui: Mutex::new(UiLayers::default()),
            stage: Mutex::new((0, None)),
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
            quit: AtomicBool::new(false),
        });
        let (frames, wake) = (Arc::new(Handle(frames)), Arc::new(WakeHandle::new(wake)));
        let (s, f, w, h) = (shared.clone(), frames.clone(), wake.clone(), hwnd as usize);
        let thread = std::thread::Builder::new()
            .name("peerparty-compositor".into())
            .spawn(move || run(h, &s, f.0, w.0, pause_on_occluded))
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
            w.0 += 1;
            w.1 = panes;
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
            }
        }
        self.shared
            .session_any_visible
            .store(false, Ordering::Release);
        {
            let mut s = self.shared.stage.lock();
            if s.1.take().is_some() {
                s.0 = s.0.wrapping_add(1);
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
