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

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN, SLOTS};
use peerparty_protocol::ipc::SurfaceMsg;
use peerparty_protocol::session::PaneRect;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObjectEx};

/// Calls method `slot` of COM object `obj` (stdcall, `this` first).
macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)* $(,)?) => {{
        let obj = $obj as usize;
        let vt = unsafe { *(obj as *const *const usize) };
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*vt.add($slot)) };
        unsafe { f(obj $(, $arg)*) }
    }};
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid(u32, u16, u16, [u8; 8]);

const IID_IDXGIFACTORY1: Guid = Guid(0x770aae78, 0xf26f, 0x4dba, [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87]);
const IID_IDXGIFACTORY2: Guid = Guid(0x50c83a1c, 0xe072, 0x4c48, [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0]);
const IID_IDXGIFACTORY4: Guid = Guid(0x1bc6ea02, 0xef36, 0x464f, [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a]);
const IID_IDXGIADAPTER: Guid = Guid(0x2411e7e1, 0x12ac, 0x4ccf, [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0]);
const IID_IDXGISWAPCHAIN2: Guid = Guid(0xa8be2ac4, 0x199f, 0x4946, [0xb3, 0x31, 0x79, 0x59, 0x9f, 0xb9, 0x8d, 0xe7]);
const IID_ID3D11DEVICE1: Guid = Guid(0xa04bfb29, 0x08ef, 0x43d6, [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86]);
const IID_ID3D11DEVICE5: Guid = Guid(0x8ffde202, 0xa0e7, 0x45df, [0x9e, 0x01, 0xe8, 0x37, 0x80, 0x1b, 0x5e, 0xa0]);
const IID_ID3D11DEVICECONTEXT4: Guid = Guid(0x917600da, 0xf58c, 0x4c33, [0x98, 0xd8, 0x3e, 0x15, 0xb3, 0x90, 0xfa, 0x24]);
const IID_ID3D11FENCE: Guid = Guid(0xaffde9d1, 0x1df7, 0x4bb7, [0x8a, 0x34, 0x0f, 0x46, 0x25, 0x1d, 0xab, 0x80]);
const IID_ID3D11TEXTURE2D: Guid = Guid(0x6f15aaf2, 0xd208, 0x4e89, [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c]);
const IID_IDXGIDEVICE: Guid = Guid(0x54ec77fa, 0x1377, 0x44e6, [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c]);
const IID_IDCOMPOSITIONDEVICE: Guid = Guid(0xc37ea93a, 0xe7aa, 0x450d, [0xb1, 0x6f, 0x97, 0x46, 0xcb, 0x04, 0x07, 0xf3]);

fn release(obj: usize) {
    if obj != 0 {
        vcall!(obj, 2, fn() -> u32);
    }
}

fn query(obj: usize, iid: &Guid) -> usize {
    let mut out = 0usize;
    if obj == 0 || vcall!(obj, 0, fn(*const Guid, *mut usize) -> i32, iid, &mut out) < 0 { 0 } else { out }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub(crate) fn system_proc_pub(dll: &str, name: &std::ffi::CStr) -> Option<usize> {
    system_proc(dll, name)
}

/// A function of a DLL in System32 (main.rs `only_system_dlls`). Each DLL is loaded once
/// and stays (the display is looked at every second; loading it each time added a
/// reference every time).
fn system_proc(dll: &str, name: &std::ffi::CStr) -> Option<usize> {
    use std::collections::HashMap;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    static LOADED: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
    let m = {
        let mut l = LOADED.lock().unwrap_or_else(|e| e.into_inner());
        let l = l.get_or_insert_with(HashMap::new);
        match l.get(dll) {
            Some(&m) => m,
            None => {
                let m = unsafe { LoadLibraryExW(wide(dll).as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) } as usize;
                if m == 0 {
                    return None;
                }
                l.insert(dll.to_string(), m);
                m
            }
        }
    };
    unsafe { GetProcAddress(m as _, name.as_ptr().cast()) }.map(|f| f as usize)
}

/// A random suffix for the names nothing should guess.
fn token() -> String {
    peerparty_core::inet::crypto::random_array::<8>().iter().map(|b| format!("{b:02x}")).collect()
}

// --- What the session and its copies' hooks share -------------------------------------

pub use super::ring::RingBlock;

/// One generation of a copy's textures and fences, duplicated into this process; or of
/// its frames as pixels (`PEERPARTY_COMPOSITOR=pixels`, `ring::pixel_frames`), which the
/// window uploads itself.
pub struct SharedSurface {
    pub generation: u32,
    /// The copy's process (its log takes the pane's frame counts).
    pub pid: u32,
    textures: [HANDLE; SLOTS],
    content: HANDLE,
    release: HANDLE,
    pub format: u32,
    pub color_space: u32,
    /// The frames' width and height: what the pane is fitted to.
    pub size: (u32, u32),
    pixels: Option<super::ring::PixelFrames>,
}

unsafe impl Send for SharedSurface {}
unsafe impl Sync for SharedSurface {}

impl SharedSurface {
    /// The handles of a `surface`, duplicated out of the copy's process `pid`.
    pub fn duplicate(m: &SurfaceMsg) -> Option<SharedSurface> {
        use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};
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
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, m.pid) };
        if process.is_null() {
            return None;
        }
        let dup = |h: u64| -> Option<HANDLE> {
            let mut out: HANDLE = std::ptr::null_mut();
            let ok = unsafe { DuplicateHandle(process, h as usize as HANDLE, GetCurrentProcess(), &mut out, 0, 0, DUPLICATE_SAME_ACCESS) } != 0;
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
                    unsafe { CloseHandle(h) };
                }
            }
        }
        unsafe { CloseHandle(process) };
        ok.then_some(s)
    }
}

impl Drop for SharedSurface {
    fn drop(&mut self) {
        for h in self.textures.into_iter().chain([self.content, self.release]) {
            if !h.is_null() {
                unsafe { CloseHandle(h) };
            }
        }
    }
}

/// Full-texture UV rectangle `[u0, v0, u1, v1]`.
pub const FULL_UV: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Maps Layer 1 game panes from full-monitor coordinates `[0..source_size]` into a
/// zoomed-out stage rectangle `dest_rect` (`[x, y, w, h]` in swap-chain pixels) without
/// ever resizing or sending `WM_SIZE` to running games.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StageTransform {
    pub source_size: (u32, u32),
    pub dest_rect: [f32; 4],
}

impl StageTransform {
    /// Maps a pane's full-monitor destination rect into the zoomed stage viewport.
    pub fn map_rect(&self, d: PaneRect) -> PaneRect {
        let (sw, sh) = (self.source_size.0.max(1) as f32, self.source_size.1.max(1) as f32);
        let sx = self.dest_rect[2].max(1.0) / sw;
        let sy = self.dest_rect[3].max(1.0) / sh;
        let x0 = (self.dest_rect[0] + d.x as f32 * sx).round();
        let y0 = (self.dest_rect[1] + d.y as f32 * sy).round();
        let x1 = (self.dest_rect[0] + (d.x as f32 + d.width as f32) * sx).round();
        let y1 = (self.dest_rect[1] + (d.y as f32 + d.height as f32) * sy).round();
        PaneRect {
            x: x0 as i32,
            y: y0 as i32,
            width: (x1 - x0).max(0.0) as u32,
            height: (y1 - y0).max(0.0) as u32,
        }
    }
}

/// Premultiplied BGRA8 corner toast bitmap positioned inside a pane's un-zoomed rect.
pub struct PaneToast {
    /// Top-left offset in pixels relative to the pane's un-zoomed rect.
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA8 pixels (`width * height * 4` bytes).
    pub bgra: Vec<u8>,
}

/// What a pane shows: where, its source UV crop, draw Z-order, clockwise 90° rotation,
/// whether CAS sharpening applies when upscaled, from which ring, which textures, and
/// optional input SHM for multi-mouse GPU virtual cursor rendering.
#[derive(Clone)]
pub struct PaneDraw {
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
    pub ring: Option<Arc<RingBlock>>,
    pub surface: Option<Arc<SharedSurface>>,
    /// Input shared memory for reading live `FastMouseBlock`, `CursorChannel`, and
    /// `CursorBitmapSlot` when multi-mouse GPU virtual cursors are active.
    pub input: Option<Arc<super::input_hub::InputMapping>>,
    /// RGBA player accent color used for the built-in fallback cursor outline.
    pub accent: [u8; 4],
    /// Optional per-pane corner toast drawn inside this pane in Layer 1 (under Shell UI).
    pub toast: Option<Arc<PaneToast>>,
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
        self.dest == o.dest
            && self.pane == o.pane
            && self.uv == o.uv
            && self.z == o.z
            && self.rotation == o.rotation
            && self.sharpen == o.sharpen
            && self.accent == o.accent
            && same(&self.ring, &o.ring)
            && same_surface
            && same_input
            && same_toast
    }
}

struct UiLayers {
    rev: u64,
    underlay: Option<super::gpu_egui::EguiLayer>,
    underlay_deltas: Vec<eframe::egui::TexturesDelta>,
    evict_underlay: bool,
    overlay: Option<super::gpu_egui::EguiLayer>,
    overlay_deltas: Vec<eframe::egui::TexturesDelta>,
    evict_overlay: bool,
}

impl Default for UiLayers {
    fn default() -> UiLayers {
        UiLayers {
            rev: 0,
            underlay: None,
            underlay_deltas: Vec::new(),
            evict_underlay: false,
            overlay: None,
            overlay_deltas: Vec::new(),
            evict_overlay: false,
        }
    }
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
    /// When true (during `reset_for_launcher`), hold the last presented frame instead of
    /// clearing to black when `panes.is_empty() && !has_ui`.
    hold_frame: AtomicBool,
    quit: AtomicBool,
}

struct Handle(HANDLE);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

/// Ref-counted Win32 auto-reset event handle waking the GPU compositor thread.
/// Closes the handle only once the GPU thread, `Gpu`, and any `DirectRouting` targets drop it.
pub struct WakeHandle(HANDLE);
unsafe impl Send for WakeHandle {}
unsafe impl Sync for WakeHandle {}

impl WakeHandle {
    pub fn signal(&self) {
        if !self.0.is_null() {
            unsafe { SetEvent(self.0) };
        }
    }

    pub fn raw(&self) -> usize {
        self.0 as usize
    }
}

impl Drop for WakeHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// The drawing thread of one session window.
pub struct Gpu {
    shared: Arc<Shared>,
    wake: Arc<WakeHandle>,
    frames: Arc<Handle>,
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
        // Auto-reset: one wake per burst of frames.
        let frames = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide(&event_name).as_ptr()) };
        let wake = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if frames.is_null() || wake.is_null() {
            for h in [frames, wake] {
                if !h.is_null() {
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
            hold_frame: AtomicBool::new(false),
            quit: AtomicBool::new(false),
        });
        let (frames, wake) = (Arc::new(Handle(frames)), Arc::new(WakeHandle(wake)));
        let (s, f, w, h) = (shared.clone(), frames.clone(), wake.clone(), hwnd as usize);
        let thread = std::thread::Builder::new().name("peerparty-compositor".into()).spawn(move || run(h, &s, f.0, w.0, pause_on_occluded)).ok()?;
        Some(Gpu { shared, wake, frames, event_name, thread: Some(thread), left_running: false })
    }

    /// Sets whether any monitor in the session currently shows a visible pane (so hidden
    /// panes on other monitors still receive `FLAG_HIDDEN` during zoom).
    pub fn set_session_any_visible(&self, any: bool) {
        if self.shared.session_any_visible.swap(any, Ordering::Release) != any {
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// The panes to draw, by copy.
    pub fn set(&self, panes: Vec<PaneDraw>) {
        self.shared.hold_frame.store(false, Ordering::Release);
        let mut w = self.shared.want.lock().unwrap_or_else(|e| e.into_inner());
        if w.1 != panes {
            w.0 += 1;
            w.1 = panes;
            drop(w);
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Sets the DXGI `Present` sync interval (`0` = unsynced, `1` = full refresh,
    /// `2` = 1/2, `3` = 1/3).
    pub fn set_sync_interval(&self, interval: u8) {
        let clamped = u32::from(interval.min(4));
        if self.shared.sync_interval.swap(clamped, Ordering::AcqRel) != clamped {
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Whether DirectComposition transparency is needed for GDI labels or fallback DWM
    /// thumbnails. When false, the compositor uses an opaque HWND flip-model swap chain
    /// so Windows can promote it to Independent Flip (bypassing DWM composition).
    pub fn set_transparency(&self, need: bool) {
        if self.shared.need_transparency.swap(need, Ordering::AcqRel) != need {
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Whether pane `i` is drawn here (its thumbnail hidden).
    pub fn live(&self, i: usize) -> bool {
        self.shared.live.lock().unwrap_or_else(|e| e.into_inner()).get(i).copied().unwrap_or(false)
    }

    /// Whether the GPU device itself failed to initialize.
    pub fn device_failed(&self) -> bool {
        self.shared.device_failed.load(Ordering::Acquire)
    }

    /// Whether pane `i` (or the GPU device itself) failed to open/draw its frames.
    pub fn failed(&self, i: usize) -> bool {
        self.shared.device_failed.load(Ordering::Acquire)
            || self.shared.failed.lock().unwrap_or_else(|e| e.into_inner()).get(i).copied().unwrap_or(false)
    }

    /// Queues an `egui` underlay texture delta in-order without waking the render thread
    /// (used by offscreen warm-up passes prior to submitting the first `set_underlay`).
    pub fn queue_underlay_delta(&self, delta: eframe::egui::TexturesDelta) {
        if delta.is_empty() {
            return;
        }
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.underlay_deltas.push(delta);
    }

    /// Queues an `egui` overlay texture delta in-order without waking the render thread
    /// (used by offscreen warm-up passes prior to `swap_underlay_to_overlay` or `set_overlay`).
    pub fn queue_overlay_delta(&self, delta: eframe::egui::TexturesDelta) {
        if delta.is_empty() {
            return;
        }
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.overlay_deltas.push(delta);
    }

    /// Holds the last presented swap-chain frame without presenting or switching swap chains
    /// while `panes` is empty (used across `morph_to_session` and `reset_for_launcher`
    /// handoffs so `SetWindowPos` never races with a half-resized or empty frame).
    pub fn set_hold_frame(&self, hold: bool) {
        self.shared.hold_frame.store(hold, Ordering::Release);
    }

    /// Updates GPU Layer 0 (underlay / launcher shell) and queues any `egui` texture deltas.
    #[allow(dead_code)]
    pub fn set_underlay(&self, layer: Option<super::gpu_egui::EguiLayer>, delta: eframe::egui::TexturesDelta) {
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.underlay = layer;
        if !delta.is_empty() {
            ui.underlay_deltas.push(delta);
        }
        ui.rev = ui.rev.wrapping_add(1);
        self.shared.hold_frame.store(false, Ordering::Release);
        drop(ui);
        unsafe { SetEvent(self.wake.0) };
    }

    /// Updates GPU Layer 2 (live overlay / Layout Studio / Input Stage) and queues any
    /// `egui` texture deltas.
    pub fn set_overlay(&self, layer: Option<super::gpu_egui::EguiLayer>, delta: eframe::egui::TexturesDelta) {
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.overlay = layer;
        if !delta.is_empty() {
            ui.overlay_deltas.push(delta);
        }
        ui.rev = ui.rev.wrapping_add(1);
        self.shared.hold_frame.store(false, Ordering::Release);
        drop(ui);
        unsafe { SetEvent(self.wake.0) };
    }

    /// Atomically clears Layer 0 (underlay) and evicts its texture cache while installing
    /// Layer 2 (overlay) and `stage`, releasing `hold_frame` and waking the render thread
    /// once so the handoff completes in a single `Present()` with zero empty/black frame.
    pub fn swap_underlay_to_overlay(
        &self,
        layer: Option<super::gpu_egui::EguiLayer>,
        delta: eframe::egui::TexturesDelta,
        stage: Option<StageTransform>,
    ) {
        {
            let mut s = self.shared.stage.lock().unwrap_or_else(|e| e.into_inner());
            if s.1 != stage {
                s.0 = s.0.wrapping_add(1);
                s.1 = stage;
            }
        }
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.underlay = None;
        for mut d in ui.underlay_deltas.drain(..) {
            d.clear();
        }
        ui.evict_underlay = true;
        ui.overlay = layer;
        if !delta.is_empty() {
            ui.overlay_deltas.push(delta);
        }
        ui.rev = ui.rev.wrapping_add(1);
        self.shared.hold_frame.store(false, Ordering::Release);
        drop(ui);
        unsafe { SetEvent(self.wake.0) };
    }

    /// Clears GPU Layer 0 (underlay / launcher shell) and evicts its CPU/GPU texture caches
    /// so launcher cover art does not consume RAM/VRAM during gameplay and DWM/GDI fallbacks
    /// can show through once the overlay closes.
    pub fn clear_underlay_and_evict(&self) {
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.underlay = None;
        for mut d in ui.underlay_deltas.drain(..) {
            d.clear();
        }
        ui.evict_underlay = true;
        ui.rev = ui.rev.wrapping_add(1);
        drop(ui);
        unsafe { SetEvent(self.wake.0) };
    }

    /// Resets session panes, stage zoom, overlay textures, and sync/transparency flags so
    /// the same persistent `Gpu` and D3D11 device seamlessly return to idle launcher mode.
    pub fn reset_for_launcher(&self) {
        {
            let mut w = self.shared.want.lock().unwrap_or_else(|e| e.into_inner());
            if !w.1.is_empty() {
                w.0 = w.0.wrapping_add(1);
                w.1.clear();
            }
        }
        self.shared.session_any_visible.store(false, Ordering::Release);
        {
            let mut s = self.shared.stage.lock().unwrap_or_else(|e| e.into_inner());
            if s.1.take().is_some() {
                s.0 = s.0.wrapping_add(1);
            }
        }
        let has_underlay = {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.overlay = None;
            for mut d in ui.overlay_deltas.drain(..) {
                d.clear();
            }
            ui.evict_overlay = true;
            ui.rev = ui.rev.wrapping_add(1);
            ui.underlay.is_some()
        };
        self.shared.sync_interval.store(1, Ordering::Release);
        self.shared.need_transparency.store(false, Ordering::Release);
        self.shared.hold_frame.store(true, Ordering::Release);
        // Do not wake the render thread to present an empty black frame while `underlay` is
        // `None`; the reset and overlay eviction will apply atomically when `shell_win` submits
        // the first Library `set_underlay` frame.
        if has_underlay {
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Clears GPU Layer 2 (overlay / Layout Studio) immediately.
    pub fn clear_overlay(&self) {
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
        if ui.overlay.take().is_some() {
            ui.rev = ui.rev.wrapping_add(1);
            drop(ui);
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// Sets (or clears) the GPU stage zoom transform mapping Layer 1 game panes into a
    /// zoomed-out frame without resizing the running games.
    pub fn set_stage_transform(&self, stage: Option<StageTransform>) {
        let mut s = self.shared.stage.lock().unwrap_or_else(|e| e.into_inner());
        if s.1 != stage {
            s.0 = s.0.wrapping_add(1);
            s.1 = stage;
            drop(s);
            unsafe { SetEvent(self.wake.0) };
        }
    }

    /// True while the render thread is actively presenting through DirectComposition.
    pub fn is_composition(&self) -> bool {
        self.shared.composition_active.load(Ordering::Acquire)
    }

    /// Overrides the DirectComposition swap-chain render size independently of `hwnd`'s
    /// current client rect (used to pre-render and commit a full-screen surface before
    /// `SetWindowPos` expands the window, avoiding a black resize flash).
    pub fn set_target_size_override(&self, size: Option<(u32, u32)>) {
        let packed = pack_size_override(size);
        if self.shared.target_size_override.swap(packed, Ordering::AcqRel) != packed {
            unsafe { SetEvent(self.wake.0) };
        }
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
    #[allow(dead_code)]
    pub fn wait_for_present(&self, after: u64, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        while self.shared.presented_rev.load(Ordering::Acquire) <= after && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Waits up to `timeout` for the render thread to complete a `Present()` past `after`
    /// at `size` (when non-zero), pumping inter-thread sent messages so DXGI calls on the
    /// render thread never stall the window thread, and returning early if minimized or
    /// resized again mid-wait.
    pub fn wait_for_present_size(&self, hwnd: HWND, after: u64, size: (u32, u32), timeout: std::time::Duration) {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, MSG, PM_NOREMOVE, PeekMessageW};
        let want = if size.0 > 0 && size.1 > 0 { ((size.0 as u64) << 32) | (size.1 as u64) } else { 0 };
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if unsafe { IsIconic(hwnd) } != 0 {
                break;
            }
            let mut msg: MSG = unsafe { std::mem::zeroed() };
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
                    let mut r: RECT = unsafe { std::mem::zeroed() };
                    if unsafe { GetClientRect(hwnd, &mut r) } != 0 {
                        let cur = (((r.right - r.left).max(1) as u64) << 32) | ((r.bottom - r.top).max(1) as u64);
                        if cur != want {
                            break;
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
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
        use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
        self.shared.quit.store(true, Ordering::Release);
        unsafe { SetEvent(self.wake.0) };
        let Some(t) = self.thread.take() else { return !self.left_running };
        // DXGI may be sending the window a message from that thread: this one (the
        // window's) keeps answering them while it waits, for a few seconds at most.
        let start = std::time::Instant::now();
        while !t.is_finished() && start.elapsed() < std::time::Duration::from_secs(3) {
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if t.is_finished() {
            let _ = t.join();
            unsafe {
                CloseHandle(self.frames.0);
            }
            return true;
        }
        // Else it's left to finish on its own, with its events.
        eprintln!("peerparty: session: the window's drawing thread hasn't stopped after 3 s; it is left to finish on its own");
        self.left_running = true;
        false
    }
}

// --- The drawing thread ----------------------------------------------------------------

/// Present's answer when the window can't be seen.
const DXGI_STATUS_OCCLUDED: i32 = 0x087A_0001;
/// Present's flag for asking whether it could be seen, presenting nothing.
const DXGI_PRESENT_TEST: u32 = 1;
/// Present's flag allowing tearing / immediate scanout with `sync_interval == 0` on
/// non-DirectComposition flip-model swap chains.
const DXGI_PRESENT_ALLOW_TEARING: u32 = 0x200;
/// Swap chain flag for a frame-latency waitable handle (`IDXGISwapChain2`).
const DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT: u32 = 0x40;
/// Swap chain flag enabling `DXGI_PRESENT_ALLOW_TEARING` on HWND flip-model swap chains.
const DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING: u32 = 0x800;
/// How often an occluded window is asked whether it can be seen again.
const OCCLUDED_RETRY: std::time::Duration = std::time::Duration::from_millis(250);
/// Win32 `WAIT_OBJECT_0`.
const WAIT_OBJECT_0: u32 = 0;
/// Consecutive frame-latency waitable timeouts before resetting the swap chain/device.
const MAX_WAIT_TIMEOUTS: u32 = 5;
/// Present duration above which a stall is logged to the session's hook logs.
const PRESENT_STALL_MS: u128 = 200;

/// Keeps DirectComposition whenever transparency is needed, VSync is active, tearing isn't
/// supported, or the display is HDR scRGB (avoiding Independent Flip / MPO contention with
/// background game swap chains). Only switches to an opaque HWND flip-model swap chain when
/// unsynced tearing is actually requested on an SDR display.
fn want_composition(need_transparency: bool, sync_interval: u32, allow_tearing: bool, hdr: bool) -> bool {
    need_transparency || sync_interval > 0 || !allow_tearing || hdr
}

/// DXGI `Present(sync_interval, flags)` arguments: tearing is only legal when
/// `sync_interval == 0` on an HWND flip-model swap chain created with `ALLOW_TEARING`.
fn present_args(sync_interval: u32, composition: bool, allow_tearing: bool) -> (u32, u32) {
    let interval = sync_interval.min(4);
    let flags = if interval == 0 && !composition && allow_tearing { DXGI_PRESENT_ALLOW_TEARING } else { 0 };
    (interval, flags)
}

const HLSL: &str = r#"
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    V o;
    float2 uv = float2(id & 1, id >> 1);
    o.uv = uv;
    o.pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}
Texture2D t : register(t0);
SamplerState s : register(s0);
cbuffer Pane : register(b0) {
    uint input;      // the frame's values: 0 sRGB-encoded, 1 scRGB (linear), 2 HDR10 (PQ, BT.2020)
    uint output;     // the window's: 0 sRGB-encoded (an SDR display), 1 scRGB (an HDR one)
    float sdr_white; // where SDR white goes on an HDR display, in scRGB (1.0 = 80 nits)
    float hdr_white; // the nits of an HDR frame shown as white on an SDR display
    float4 uv_rect;  // (u0, v0, u1 - u0, v1 - v0) source sub-rectangle
    float2 src_inv;  // (1 / src_w, 1 / src_h) texel step for contrast-adaptive sharpening
    float sharpen;   // 0 = plain bilinear, >0 = CAS sharpening strength when upscaling
    uint rotation;   // 0 = 0°, 1 = 90° CW, 2 = 180°, 3 = 270° CW
};
float3 srgb_decode(float3 e) {
    e = saturate(e);
    return e <= 0.04045 ? e / 12.92 : pow((e + 0.055) / 1.055, 2.4);
}
float3 srgb_encode(float3 c) {
    c = saturate(c);
    return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}
// SMPTE ST 2084's EOTF: PQ code values to nits.
float3 pq_nits(float3 p) {
    float3 e = pow(saturate(p), 1.0 / 78.84375);
    return 10000.0 * pow(max(e - 0.8359375, 0) / (18.8515625 - 18.6875 * e), 1.0 / 0.1593017578125);
}
// Linear BT.2020 to BT.709 primaries (out-of-gamut colour goes negative, which scRGB keeps).
static const float3x3 BT2020_TO_709 = {
     1.660491, -0.587641, -0.072850,
    -0.124550,  1.132900, -0.008349,
    -0.018151, -0.100579,  1.118730 };
// HDR highlights brought under SDR white: untouched to 0.8, then rolled off toward 1.0,
// by the brightest channel so hues don't shift.
float3 roll_off(float3 c) {
    float m = max(max(c.r, c.g), c.b);
    if (m <= 0.8) return c;
    float k = (m - 0.8) / 0.2;
    return c * ((0.8 + 0.2 * k / (1 + k)) / m);
}
// A game's stray NaN pixel black, an infinite one the largest half (by bits: the
// compiler may assume no NaN in float compares).
float3 finite(float3 c) {
    uint3 b = asuint(c) & 0x7fffffff;
    c = b > 0x7f800000 ? 0 : c;
    return clamp(c, -65504.0, 65504.0);
}
// Single-pass 5-tap Contrast Adaptive Sharpening (CAS) bounded strictly inside the
// local [min, max] neighborhood so upscaled panes stay crisp with zero haloing or NaNs,
// and flat areas remain bit-identical. Works on both [0, 1] SDR/PQ and >1 scRGB HDR.
float3 sample_cas(float2 uv) {
    float3 e = finite(t.Sample(s, uv).rgb);
    if (sharpen <= 0.0) return e;
    float2 uv_min = uv_rect.xy + src_inv * 0.5;
    float2 uv_max = max(uv_min, uv_rect.xy + uv_rect.zw - src_inv * 0.5);
    float3 b = finite(t.Sample(s, clamp(uv + float2(0, -src_inv.y), uv_min, uv_max)).rgb);
    float3 d = finite(t.Sample(s, clamp(uv + float2(-src_inv.x, 0), uv_min, uv_max)).rgb);
    float3 f = finite(t.Sample(s, clamp(uv + float2(src_inv.x, 0), uv_min, uv_max)).rgb);
    float3 h = finite(t.Sample(s, clamp(uv + float2(0, src_inv.y), uv_min, uv_max)).rgb);
    float3 mn = min(e, min(min(b, d), min(f, h)));
    float3 mx = max(e, max(max(b, d), max(f, h)));
    float3 peak = max(mx, 1.0);
    float3 amp = saturate(min(max(mn, 0.0), max(peak - mx, 0.0)) / max(mx, 1e-5));
    float3 w = -sqrt(amp) * (sharpen * 0.2);
    return clamp((e + (b + d + f + h) * w) / (1.0 + 4.0 * w), mn, mx);
}
float4 ps(V i) : SV_Target {
    float2 q = i.uv;
    if (rotation == 1) q = float2(i.uv.y, 1.0 - i.uv.x);
    else if (rotation == 2) q = float2(1.0 - i.uv.x, 1.0 - i.uv.y);
    else if (rotation == 3) q = float2(1.0 - i.uv.y, i.uv.x);
    float2 uv = uv_rect.xy + q * uv_rect.zw;
    float3 c = sample_cas(uv);
    if (input == 0) return float4(output == 1 ? srgb_decode(c) * sdr_white : c, 1);
    float3 nits = input == 2 ? mul(BT2020_TO_709, pq_nits(c)) : c * 80.0;
    if (output == 1) return float4(nits / 80.0, 1);
    return float4(srgb_encode(roll_off(max(nits, 0) / hdr_white)), 1);
}
float4 cursor_ps(V i) : SV_Target {
    float4 c = t.Sample(s, i.uv);
    if (input == 1) {
        if (output == 1) {
            if (c.a <= 0.0001) return float4(0, 0, 0, 0);
            float3 straight = saturate(c.rgb / c.a);
            return float4(srgb_decode(straight) * sdr_white * c.a, c.a);
        }
        return c;
    }
    float3 rgb = output == 1 ? srgb_decode(c.rgb) * sdr_white : c.rgb;
    return float4(rgb * c.a, c.a);
}
"#;

/// A pane's `cbuffer Pane` (48 bytes, 16-byte aligned for D3D11).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct PaneParams {
    input: u32,
    output: u32,
    sdr_white: f32,
    hdr_white: f32,
    uv_rect: [f32; 4],
    src_inv: [f32; 2],
    sharpen: f32,
    rotation: u32,
}

/// Default CAS sharpening strength when a pane is scaled up and Sharp upscaling is on.
const CAS_STRENGTH: f32 = 0.6;

/// The nits an HDR frame's white is shown at on an SDR display (BT.2408's reference white).
const HDR_WHITE_NITS: f32 = 203.0;

/// How a frame's values are encoded, for `cbuffer Pane`'s `input`: from its colour space,
/// and its format (a float frame is linear light whatever it said).
fn input_of(format: u32, color_space: u32) -> u32 {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB};
    match (format, color_space) {
        (_, COLOR_SPACE_HDR10) => 2,
        (9 | 10, _) | (_, COLOR_SPACE_SCRGB) => 1,
        _ => 0,
    }
}

fn compile(entry: &std::ffi::CStr, target: &std::ffi::CStr) -> Option<Vec<u8>> {
    type Compile = unsafe extern "system" fn(*const u8, usize, *const i8, usize, usize, *const i8, *const i8, u32, u32, *mut usize, *mut usize) -> i32;
    let f: Compile = unsafe { std::mem::transmute(system_proc("d3dcompiler_47.dll", c"D3DCompile")?) };
    let (mut code, mut errors) = (0usize, 0usize);
    let hr = unsafe { f(HLSL.as_ptr(), HLSL.len(), std::ptr::null(), 0, 0, entry.as_ptr(), target.as_ptr(), 0, 0, &mut code, &mut errors) };
    release(errors);
    if hr < 0 || code == 0 {
        return None;
    }
    // ID3DBlob: GetBufferPointer (3), GetBufferSize (4).
    let p = vcall!(code, 3, fn() -> *const u8);
    let n = vcall!(code, 4, fn() -> usize);
    let out = unsafe { std::slice::from_raw_parts(p, n) }.to_vec();
    release(code);
    Some(out)
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Luid {
    low: u32,
    high: i32,
}

/// The format a typeless shared texture (or a pixel frame) is read as: UNORM, also for
/// an sRGB one, so sRGB-encoded values stay so and the shader decodes them when it needs
/// linear light (an sRGB view would decode them once more).
fn view_format(format: u32) -> u32 {
    match format {
        27 | 29 => 28,
        90 | 91 => 87,
        92 | 93 => 88,
        23 => 24,
        9 => 10,
        f => f,
    }
}

/// A copy's textures opened on the device.
struct Opened {
    surface: Arc<SharedSurface>,
    tex: [usize; SLOTS],
    srv: [usize; SLOTS],
    content: usize,
    /// Last `content` fence value armed with `SetEventOnCompletion` on the session's frame event.
    armed_fence: u64,
    release: usize,
    released: u64,
    /// `cbuffer Pane`'s `input` for its frames.
    input: u32,
    /// Frames as pixels: uploaded into `tex[0]`, and the slot and sequence it holds.
    pixels: bool,
    uploaded: Option<(usize, u32)>,
    /// The slot and sequence last drawn.
    last: Option<(usize, u32)>,
}

impl Drop for Opened {
    fn drop(&mut self) {
        for o in self.srv.into_iter().chain(self.tex).chain([self.content, self.release]) {
            release(o);
        }
    }
}

struct Renderer {
    hwnd: HWND,
    /// The adapter the device is on.
    luid: Luid,
    dev: usize,
    dev1: usize,
    dev5: usize,
    ctx: usize,
    ctx4: usize,
    swap: usize,
    /// True when `swap` is bound through DirectComposition (transparent alpha); false
    /// when `swap` is an opaque HWND flip-model swap chain (Independent Flip eligible).
    composition: bool,
    /// True when DXGI reports `DXGI_FEATURE_PRESENT_ALLOW_TEARING` support on this OS/GPU.
    allow_tearing: bool,
    /// Set if switching to DirectComposition failed so it isn't retried every frame.
    dcomp_failed: bool,
    /// Set if switching to an HWND flip-model swap chain failed so it isn't retried every frame.
    hwnd_flip_failed: bool,
    dcomp_dev: usize,
    dcomp_target: usize,
    dcomp_visual: usize,
    /// Deferred `IDCompositionDevice::Commit()` so freshly created or resized swap chains
    /// are only committed immediately after `Present()` renders a valid frame.
    needs_dcomp_commit: bool,
    waitable: HANDLE,
    rtv: usize,
    size: (u32, u32),
    vs: usize,
    ps: usize,
    cursor_ps: usize,
    /// `cbuffer Pane`, and what it holds now.
    cb: usize,
    params: Option<PaneParams>,
    sampler: usize,
    /// Explicit pipeline states bound on every draw so injected overlays (such as RTSS)
    /// that leave D3D11 blend, rasterizer, scissor, depth, or shader state dirty cannot
    /// cull or black out the compositor's frames.
    blend: usize,
    cursor_blend: usize,
    raster: usize,
    raster_scissor: usize,
    depth: usize,
    /// The window's monitor as last looked at (the swap chain's format follows it), and
    /// what the probe thread last found it shows.
    display: Display,
    monitor: usize,
    probe: Arc<DisplayProbe>,
    /// GPU `egui` mesh/texture painter for Layer 0 (underlay) and Layer 2 (overlay).
    egui: Option<super::gpu_egui::D3d11Egui>,
}

/// What a monitor shows, looked at again once a second on a thread of its own: building
/// a DXGI factory and walking every output, then the display config, took milliseconds
/// on the render thread, a stutter a second on some setups. The thread ends within a
/// second of its renderer.
struct DisplayProbe {
    monitor: std::sync::atomic::AtomicUsize,
    seen: Mutex<Option<(usize, Display)>>,
}

impl DisplayProbe {
    fn start(monitor: usize) -> Arc<DisplayProbe> {
        let p = Arc::new(DisplayProbe { monitor: monitor.into(), seen: Mutex::new(None) });
        let weak = Arc::downgrade(&p);
        let _ = std::thread::Builder::new().name("peerparty-display-probe".into()).spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let Some(p) = weak.upgrade() else { break };
                let m = p.monitor.load(std::sync::atomic::Ordering::Acquire);
                let d = display_of(m);
                *p.seen.lock().unwrap_or_else(|e| e.into_inner()) = Some((m, d));
            }
        });
        p
    }

    /// The newest look at `monitor` since the last call, if there is one.
    fn take(&self, monitor: usize) -> Option<Display> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|(m, _)| *m == monitor).map(|(_, d)| d)
    }
}

unsafe impl Send for Renderer {}

impl Drop for Renderer {
    fn drop(&mut self) {
        if !self.waitable.is_null() {
            unsafe { CloseHandle(self.waitable) };
        }
        if self.dcomp_visual != 0 {
            vcall!(self.dcomp_visual, 15, fn(usize) -> i32, 0); // SetContent(NULL)
        }
        if self.dcomp_target != 0 {
            vcall!(self.dcomp_target, 3, fn(usize) -> i32, 0); // SetRoot(NULL)
        }
        if self.dcomp_dev != 0 {
            vcall!(self.dcomp_dev, 3, fn() -> i32); // Commit
        }
        if self.ctx != 0 {
            vcall!(self.ctx, 110, fn() -> ()); // ClearState
            vcall!(self.ctx, 111, fn() -> ()); // Flush
        }
        for o in [
            self.dcomp_visual,
            self.dcomp_target,
            self.dcomp_dev,
            self.rtv,
            self.swap,
            self.depth,
            self.raster,
            self.raster_scissor,
            self.cursor_blend,
            self.blend,
            self.sampler,
            self.cb,
            self.cursor_ps,
            self.ps,
            self.vs,
            self.ctx4,
            self.ctx,
            self.dev5,
            self.dev1,
            self.dev,
        ] {
            release(o);
        }
    }
}

/// What the window's monitor shows: HDR (Windows runs it in HDR10) or not, and Windows'
/// SDR white level on it in scRGB (1.0 = 80 nits; what SDR content's white is shown at).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Display {
    hdr: bool,
    sdr_white: f32,
}

impl Display {
    const SDR: Display = Display { hdr: false, sdr_white: 1.0 };

    /// The swap chain's format and colour space for it: 16-bit float scRGB on an HDR
    /// display, 8-bit BGRA sRGB otherwise.
    fn swap_format(&self) -> (u32, u32) {
        if self.hdr { (10, peerparty_protocol::frame_ring::COLOR_SPACE_SCRGB) } else { (87, peerparty_protocol::frame_ring::COLOR_SPACE_SRGB) }
    }

    /// `cbuffer Pane` for a pane of frames encoded as `input` with source UV `[u0, v0, u1, v1]`,
    /// source texture dimensions `src_size`, destination pixel rect `dest`, and whether
    /// Contrast Adaptive Sharpening is enabled when upscaling.
    fn params(&self, input: u32, uv: [f32; 4], src_size: (u32, u32), dest: PaneRect, sharpen_on: bool, rotation: u8) -> PaneParams {
        let rot = u32::from(rotation & 3);
        let uv_w = (uv[2] - uv[0]).abs();
        let uv_h = (uv[3] - uv[1]).abs();
        let eff_w = (src_size.0 as f32 * uv_w).round() as u32;
        let eff_h = (src_size.1 as f32 * uv_h).round() as u32;
        let (cmp_w, cmp_h) = if rot % 2 == 1 { (eff_h, eff_w) } else { (eff_w, eff_h) };
        let upscaling = sharpen_on && src_size.0 > 0 && src_size.1 > 0 && (dest.width > cmp_w || dest.height > cmp_h);
        PaneParams {
            input,
            output: u32::from(self.hdr),
            sdr_white: self.sdr_white,
            hdr_white: HDR_WHITE_NITS,
            uv_rect: [uv[0], uv[1], uv[2] - uv[0], uv[3] - uv[1]],
            src_inv: [if src_size.0 > 0 { 1.0 / src_size.0 as f32 } else { 0.0 }, if src_size.1 > 0 { 1.0 / src_size.1 as f32 } else { 0.0 }],
            sharpen: if upscaling { CAS_STRENGTH } else { 0.0 },
            rotation: rot,
        }
    }
}

const IID_IDXGIFACTORY5: Guid = Guid(0x7632e1f5, 0xee65, 0x4dca, [0x87, 0xfd, 0x84, 0xcd, 0x75, 0xf8, 0x83, 0x8d]);
const IID_IDXGIOUTPUT6: Guid = Guid(0x068346e8, 0xaaec, 0x4b84, [0xad, 0xd7, 0x13, 0x7f, 0x51, 0x3f, 0x77, 0xa1]);
const IID_IDXGISWAPCHAIN3: Guid = Guid(0x94d99bdb, 0xf1f8, 0x4ab0, [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1]);

/// Queries `IDXGIFactory5::CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING)`.
fn query_allow_tearing(factory: usize) -> bool {
    let f5 = query(factory, &IID_IDXGIFACTORY5);
    if f5 == 0 {
        return false;
    }
    let mut allow = 0u32;
    // IDXGIFactory5::CheckFeatureSupport is slot 28; DXGI_FEATURE_PRESENT_ALLOW_TEARING = 0.
    let hr = vcall!(f5, 28, fn(u32, *mut u32, u32) -> i32, 0, &mut allow, 4);
    release(f5);
    hr >= 0 && allow != 0
}

/// DXGI_OUTPUT_DESC1.
#[repr(C)]
struct OutputDesc1 {
    device_name: [u16; 32],
    desktop: [i32; 4],
    attached: i32,
    rotation: u32,
    monitor: usize,
    bits_per_color: u32,
    color_space: u32,
    primaries: [f32; 8],
    min_luminance: f32,
    max_luminance: f32,
    max_full_frame_luminance: f32,
}

/// What `monitor` shows, from a fresh factory (an old one's outputs keep the colour space
/// they had when it was made).
fn display_of(monitor: usize) -> Display {
    let Some(f) = factory() else { return Display::SDR };
    let mut found = None;
    'adapters: for a in 0..16u32 {
        let mut adapter = 0usize;
        // IDXGIFactory1::EnumAdapters1 (12); IDXGIAdapter::EnumOutputs (7).
        if vcall!(f, 12, fn(u32, *mut usize) -> i32, a, &mut adapter) < 0 {
            break;
        }
        for o in 0..16u32 {
            let mut output = 0usize;
            if vcall!(adapter, 7, fn(u32, *mut usize) -> i32, o, &mut output) < 0 {
                break;
            }
            let out6 = query(output, &IID_IDXGIOUTPUT6);
            release(output);
            if out6 == 0 {
                continue;
            }
            let mut d: OutputDesc1 = unsafe { std::mem::zeroed() };
            // IDXGIOutput6::GetDesc1 is slot 27.
            let ok = vcall!(out6, 27, fn(*mut OutputDesc1) -> i32, &mut d) >= 0;
            release(out6);
            if ok && d.monitor == monitor {
                found = Some(d);
                release(adapter);
                break 'adapters;
            }
        }
        release(adapter);
    }
    release(f);
    let Some(d) = found else { return Display::SDR };
    // DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020: Windows' HDR mode.
    let hdr = d.color_space == peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
    // 200 nits when Windows won't say: about where it puts SDR content by default.
    let sdr_white = if hdr { sdr_white_level(&d.device_name).unwrap_or(2.5) } else { 1.0 };
    Display { hdr, sdr_white }
}

/// Windows' SDR white level on the display `device` (`\\.\DISPLAY1`), in scRGB.
fn sdr_white_level(device: &[u16; 32]) -> Option<f32> {
    use windows_sys::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    let (mut np, mut nm) = (0u32, 0u32);
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) } != 0 {
        return None;
    }
    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![unsafe { std::mem::zeroed() }; np as usize];
    let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![unsafe { std::mem::zeroed() }; nm as usize];
    if unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), std::ptr::null_mut()) } != 0 {
        return None;
    }
    let name = |n: &[u16]| n.iter().take_while(|c| **c != 0).copied().collect::<Vec<u16>>();
    let want = name(device);
    for p in paths.iter().take(np as usize) {
        let mut source: DISPLAYCONFIG_SOURCE_DEVICE_NAME = unsafe { std::mem::zeroed() };
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source.header.adapterId = p.sourceInfo.adapterId;
        source.header.id = p.sourceInfo.id;
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 || name(&source.viewGdiDeviceName) != want {
            continue;
        }
        let mut white: DISPLAYCONFIG_SDR_WHITE_LEVEL = unsafe { std::mem::zeroed() };
        white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
        white.header.size = std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
        white.header.adapterId = p.targetInfo.adapterId;
        white.header.id = p.targetInfo.id;
        // SDRWhiteLevel: 1000 is 80 nits.
        if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 && white.SDRWhiteLevel > 0 {
            return Some(white.SDRWhiteLevel as f32 / 1000.0);
        }
    }
    None
}

fn monitor_of(hwnd: HWND) -> usize {
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) as usize }
}

fn factory() -> Option<usize> {
    type Create = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let create: Create = unsafe { std::mem::transmute(system_proc("dxgi.dll", c"CreateDXGIFactory1")?) };
    let mut f = 0usize;
    (unsafe { create(&IID_IDXGIFACTORY1, &mut f) } >= 0).then_some(f)
}

/// The first adapter's (where frames read back as pixels are drawn).
fn default_luid() -> Option<Luid> {
    let f = factory()?;
    let mut adapter = 0usize;
    // IDXGIFactory1::EnumAdapters1 (12); IDXGIAdapter1::GetDesc1 (10).
    let ok = vcall!(f, 12, fn(u32, *mut usize) -> i32, 0, &mut adapter) >= 0;
    release(f);
    if !ok {
        return None;
    }
    // DXGI_ADAPTER_DESC1: the LUID comes after the description (128 wide chars), four
    // u32s and three sizes.
    let mut d = [0u8; 128 * 2 + 16 + 3 * 8 + 8 + 4 + 8];
    let ok = vcall!(adapter, 10, fn(*mut u8) -> i32, d.as_mut_ptr()) >= 0;
    release(adapter);
    let at = 128 * 2 + 16 + 3 * std::mem::size_of::<usize>();
    ok.then(|| Luid { low: u32::from_le_bytes(d[at..at + 4].try_into().unwrap()), high: i32::from_le_bytes(d[at + 4..at + 8].try_into().unwrap()) })
}

/// The adapter a shared texture lives on.
fn luid_of(handle: HANDLE) -> Option<Luid> {
    let f = factory()?;
    let f2 = query(f, &IID_IDXGIFACTORY2);
    release(f);
    if f2 == 0 {
        return None;
    }
    let mut l = Luid { low: 0, high: 0 };
    // IDXGIFactory2::GetSharedResourceAdapterLuid is slot 17.
    let hr = vcall!(f2, 17, fn(HANDLE, *mut Luid) -> i32, handle, &mut l);
    release(f2);
    (hr >= 0).then_some(l)
}

impl Renderer {
    /// A device on the adapter `luid` and a swap chain on `hwnd` (starting in
    /// DirectComposition mode so startup labels and fallback thumbnails show through).
    #[cfg_attr(not(test), allow(dead_code))]
    fn new(hwnd: HWND, luid: Luid) -> Option<Renderer> {
        Renderer::new_with_mode(hwnd, luid, true)
    }

    /// A device on the adapter `luid` and a swap chain on `hwnd`, choosing
    /// DirectComposition when `use_composition` is true or an opaque HWND flip-model swap
    /// chain (Independent Flip + tearing eligible) when false.
    fn new_with_mode(hwnd: HWND, luid: Luid, use_composition: bool) -> Option<Renderer> {
        let f = factory()?;
        let f4 = query(f, &IID_IDXGIFACTORY4);
        let f2 = query(f, &IID_IDXGIFACTORY2);
        let allow_tearing = query_allow_tearing(f);
        let mut adapter = 0usize;
        if f4 != 0 {
            // IDXGIFactory4::EnumAdapterByLuid is slot 26.
            vcall!(f4, 26, fn(Luid, *const Guid, *mut usize) -> i32, luid, &IID_IDXGIADAPTER, &mut adapter);
        }
        type Create = unsafe extern "system" fn(usize, u32, usize, u32, *const u32, u32, u32, *mut usize, *mut u32, *mut usize) -> i32;
        let create: Option<Create> = system_proc("d3d11.dll", c"D3D11CreateDevice").map(|p| unsafe { std::mem::transmute(p) });
        let mut r = Renderer {
            hwnd,
            luid,
            dev: 0,
            dev1: 0,
            dev5: 0,
            ctx: 0,
            ctx4: 0,
            swap: 0,
            composition: false,
            allow_tearing,
            dcomp_failed: false,
            hwnd_flip_failed: false,
            dcomp_dev: 0,
            dcomp_target: 0,
            dcomp_visual: 0,
            needs_dcomp_commit: false,
            waitable: std::ptr::null_mut(),
            rtv: 0,
            size: (0, 0),
            vs: 0,
            ps: 0,
            cursor_ps: 0,
            cb: 0,
            params: None,
            sampler: 0,
            blend: 0,
            cursor_blend: 0,
            raster: 0,
            raster_scissor: 0,
            depth: 0,
            display: Display::SDR,
            monitor: monitor_of(hwnd),
            probe: DisplayProbe::start(monitor_of(hwnd)),
            egui: None,
        };
        r.display = display_of(r.monitor);
        let mut fl = 0u32;
        let ok = adapter != 0
            && create.is_some_and(|c| unsafe { c(adapter, 0, 0, 0x20, std::ptr::null(), 0, 7, &mut r.dev, &mut fl, &mut r.ctx) } >= 0)
            && r.setup(f2, use_composition);
        for o in [adapter, f2, f4, f] {
            release(o);
        }
        if !ok {
            eprintln!("peerparty: session: the window can't draw the copies' frames itself; their windows are shown instead");
        }
        ok.then_some(r)
    }

    fn swap_flags(&self) -> u32 {
        let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        if !self.composition && self.allow_tearing {
            flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
        }
        flags
    }

    fn swap_mode_desc(&self) -> &'static str {
        if self.composition {
            "DirectComposition"
        } else if self.allow_tearing {
            "HWND flip (Independent Flip, tearing-capable)"
        } else {
            "HWND flip (Independent Flip)"
        }
    }

    fn setup(&mut self, f2: usize, use_composition: bool) -> bool {
        self.dev1 = query(self.dev, &IID_ID3D11DEVICE1);
        self.dev5 = query(self.dev, &IID_ID3D11DEVICE5);
        self.ctx4 = query(self.ctx, &IID_ID3D11DEVICECONTEXT4);
        if self.dev1 == 0 || self.dev5 == 0 || self.ctx4 == 0 || f2 == 0 {
            return false;
        }
        let (Some(vs), Some(ps), Some(cursor_ps)) = (compile(c"vs", c"vs_4_0"), compile(c"ps", c"ps_4_0"), compile(c"cursor_ps", c"ps_4_0")) else {
            return false;
        };
        let ok = |hr: i32| hr >= 0;
        // D3D11_BUFFER_DESC: 16 bytes, DEFAULT, CONSTANT_BUFFER.
        let cb: [u32; 6] = [std::mem::size_of::<PaneParams>() as u32, 0, 0x4, 0, 0, 0];
        if !ok(vcall!(self.dev, 12, fn(*const u8, usize, usize, *mut usize) -> i32, vs.as_ptr(), vs.len(), 0, &mut self.vs))
            || !ok(vcall!(self.dev, 15, fn(*const u8, usize, usize, *mut usize) -> i32, ps.as_ptr(), ps.len(), 0, &mut self.ps))
            || !ok(vcall!(self.dev, 15, fn(*const u8, usize, usize, *mut usize) -> i32, cursor_ps.as_ptr(), cursor_ps.len(), 0, &mut self.cursor_ps))
            || !ok(vcall!(self.dev, 3, fn(*const u32, usize, *mut usize) -> i32, cb.as_ptr(), 0, &mut self.cb))
        {
            return false;
        }
        // D3D11_BLEND_DESC: opaque overwrite on render target 0, all colour channels on.
        let mut blend = [0u32; 2 + 8 * 8];
        blend[2] = 0; // BlendEnable = FALSE
        blend[3] = 2; // SrcBlend ONE
        blend[4] = 1; // DestBlend ZERO
        blend[5] = 1; // BlendOp ADD
        blend[6] = 2; // SrcBlendAlpha ONE
        blend[7] = 1; // DestBlendAlpha ZERO
        blend[8] = 1; // BlendOpAlpha ADD
        blend[9] = 0xf; // RenderTargetWriteMask ALL
        // Premultiplied alpha blend for GPU virtual cursor quads.
        let mut cursor_blend = [0u32; 2 + 8 * 8];
        cursor_blend[2] = 1; // BlendEnable = TRUE
        cursor_blend[3] = 2; // SrcBlend ONE
        cursor_blend[4] = 6; // DestBlend INV_SRC_ALPHA
        cursor_blend[5] = 1; // BlendOp ADD
        cursor_blend[6] = 2; // SrcBlendAlpha ONE
        cursor_blend[7] = 6; // DestBlendAlpha INV_SRC_ALPHA
        cursor_blend[8] = 1; // BlendOpAlpha ADD
        cursor_blend[9] = 0xf; // RenderTargetWriteMask ALL
        // D3D11_RASTERIZER_DESC: solid, no culling, depth clip on, scissor off.
        let raster: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 0, 0, 0];
        let raster_scissor: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 1, 0, 0];
        // D3D11_DEPTH_STENCIL_DESC: depth and stencil off (valid comparison functions).
        let depth: [u32; 13] = [0, 0, 8, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8];
        // D3D11_SAMPLER_DESC: bilinear, clamped.
        let mut sampler = [0u32; 13];
        sampler[0] = 0x15;
        sampler[1] = 3;
        sampler[2] = 3;
        sampler[3] = 3;
        sampler[5] = 1;
        sampler[6] = 1;
        sampler[12] = f32::MAX.to_bits();
        if !ok(vcall!(self.dev, 20, fn(*const u32, *mut usize) -> i32, blend.as_ptr(), &mut self.blend))
            || !ok(vcall!(self.dev, 20, fn(*const u32, *mut usize) -> i32, cursor_blend.as_ptr(), &mut self.cursor_blend))
            || !ok(vcall!(self.dev, 21, fn(*const u32, *mut usize) -> i32, depth.as_ptr(), &mut self.depth))
            || !ok(vcall!(self.dev, 22, fn(*const u32, *mut usize) -> i32, raster.as_ptr(), &mut self.raster))
            || !ok(vcall!(self.dev, 22, fn(*const u32, *mut usize) -> i32, raster_scissor.as_ptr(), &mut self.raster_scissor))
            || !ok(vcall!(self.dev, 23, fn(*const u32, *mut usize) -> i32, sampler.as_ptr(), &mut self.sampler))
        {
            return false;
        }
        note_external_osd();
        self.egui = super::gpu_egui::D3d11Egui::new(self.dev);
        if !self.attach_swap_chain(f2, use_composition) {
            return false;
        }
        if self.display.hdr {
            eprintln!("peerparty: session: the window's display is in HDR; it draws in scRGB (SDR white {:.0} nits)", self.display.sdr_white * 80.0);
        }
        true
    }

    /// Creates and binds either a premultiplied DirectComposition flip swap chain (when
    /// GDI labels or fallback DWM thumbnails need to show through) or an opaque HWND
    /// flip-model swap chain (allowing Windows Independent Flip and tearing).
    fn attach_swap_chain(&mut self, f2: usize, use_composition: bool) -> bool {
        let (w, h) = client_size(self.hwnd);
        let (w, h) = (w.max(1), h.max(1));
        let (format, space) = self.display.swap_format();
        if use_composition {
            if !self.setup_composition(f2, w, h, format) {
                self.dcomp_failed = true;
                if !self.setup_hwnd_flip(f2, w, h, format, true) {
                    return false;
                }
            }
        } else if !self.setup_hwnd_flip(f2, w, h, format, false) {
            self.hwnd_flip_failed = true;
            if !self.setup_composition(f2, w, h, format) {
                self.dcomp_failed = true;
                return false;
            }
        }
        self.set_color_space(space);
        // No Alt+Enter fullscreen of DXGI's own: the window manages itself.
        vcall!(f2, 8, fn(HWND, u32) -> i32, self.hwnd, 0x1 | 0x2);
        let swap2 = query(self.swap, &IID_IDXGISWAPCHAIN2);
        if swap2 != 0 {
            vcall!(swap2, 31, fn(u32) -> i32, 1); // SetMaximumFrameLatency
            self.waitable = vcall!(swap2, 33, fn() -> HANDLE); // GetFrameLatencyWaitableObject
            release(swap2);
        }
        self.size = (w, h);
        true
    }

    /// Releases the current swap chain (and any DirectComposition visual tree) without
    /// touching the D3D11 device or opened pane textures.
    fn teardown_swap_chain(&mut self) {
        if !self.waitable.is_null() {
            unsafe { CloseHandle(self.waitable) };
            self.waitable = std::ptr::null_mut();
        }
        if self.dcomp_visual != 0 {
            vcall!(self.dcomp_visual, 15, fn(usize) -> i32, 0); // SetContent(NULL)
        }
        if self.dcomp_target != 0 {
            vcall!(self.dcomp_target, 3, fn(usize) -> i32, 0); // SetRoot(NULL)
        }
        if self.dcomp_dev != 0 {
            vcall!(self.dcomp_dev, 3, fn() -> i32); // Commit
            vcall!(self.dcomp_dev, 4, fn() -> i32); // WaitForCommitCompletion
        }
        if self.ctx != 0 {
            vcall!(self.ctx, 110, fn() -> ()); // ClearState
            vcall!(self.ctx, 111, fn() -> ()); // Flush
        }
        for o in [&mut self.dcomp_visual, &mut self.dcomp_target, &mut self.dcomp_dev, &mut self.rtv, &mut self.swap] {
            release(*o);
            *o = 0;
        }
        self.composition = false;
        self.needs_dcomp_commit = false;
        self.size = (0, 0);
    }

    /// Switches between DirectComposition and opaque HWND flip-model swap chain in place
    /// without recreating the D3D11 device or reopening any copy's shared textures.
    /// Returns true if the requested mode is now active.
    fn switch_swap_chain(&mut self, use_composition: bool) -> bool {
        if self.composition == use_composition && self.swap != 0 {
            return true;
        }
        let Some(f) = factory() else { return false };
        let f2 = query(f, &IID_IDXGIFACTORY2);
        release(f);
        if f2 == 0 {
            return false;
        }
        self.teardown_swap_chain();
        let ok = self.attach_swap_chain(f2, use_composition);
        release(f2);
        ok && self.composition == use_composition
    }

    /// Creates an opaque HWND flip-discard swap chain (3 buffers), enabling
    /// `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING` when supported. When `allow_no_tearing_fallback`
    /// is false (switching specifically for unsynced tearing), a tearing rejection fails so
    /// the caller stays on DirectComposition instead of creating a throwaway swap chain.
    fn setup_hwnd_flip(&mut self, f2: usize, w: u32, h: u32, format: u32, allow_no_tearing_fallback: bool) -> bool {
        let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        if self.allow_tearing {
            flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
        }
        // DXGI_SWAP_CHAIN_DESC1: 3 buffers, DXGI_SCALING_STRETCH (0),
        // DXGI_SWAP_EFFECT_FLIP_DISCARD (4), DXGI_ALPHA_MODE_UNSPECIFIED (0).
        let mut desc: [u32; 12] = [w, h, format, 0, 1, 0, 0x20, 3, 0, 4, 0, flags];
        // IDXGIFactory2::CreateSwapChainForHwnd is slot 15.
        let hr = vcall!(f2, 15, fn(usize, HWND, *const u32, usize, usize, *mut usize) -> i32, self.dev, self.hwnd, desc.as_ptr(), 0, 0, &mut self.swap);
        if hr >= 0 && self.swap != 0 {
            self.composition = false;
            return true;
        }
        // Retry without ALLOW_TEARING only when HWND flip is the fallback for missing dcomp.
        if self.allow_tearing {
            self.allow_tearing = false;
            if allow_no_tearing_fallback {
                desc[11] = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
                let hr = vcall!(f2, 15, fn(usize, HWND, *const u32, usize, usize, *mut usize) -> i32, self.dev, self.hwnd, desc.as_ptr(), 0, 0, &mut self.swap);
                if hr >= 0 && self.swap != 0 {
                    self.composition = false;
                    return true;
                }
            }
        }
        self.swap = 0;
        false
    }

    /// Creates a premultiplied DirectComposition flip-discard swap chain (3 buffers) and
    /// binds it to `self.hwnd` via `dcomp.dll` from System32.
    fn setup_composition(&mut self, f2: usize, w: u32, h: u32, format: u32) -> bool {
        type CreateDComp = unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32;
        let Some(create_fn) = system_proc("dcomp.dll", c"DCompositionCreateDevice") else { return false };
        let create: CreateDComp = unsafe { std::mem::transmute(create_fn) };
        let dxgi_dev = query(self.dev, &IID_IDXGIDEVICE);
        if dxgi_dev == 0 {
            return false;
        }
        let mut dcomp_dev = 0usize;
        let hr = unsafe { create(dxgi_dev, &IID_IDCOMPOSITIONDEVICE, &mut dcomp_dev) };
        release(dxgi_dev);
        if hr < 0 || dcomp_dev == 0 {
            return false;
        }
        // DXGI_SWAP_CHAIN_DESC1: 3 buffers, DXGI_SCALING_STRETCH (0),
        // DXGI_SWAP_EFFECT_FLIP_DISCARD (4), DXGI_ALPHA_MODE_PREMULTIPLIED (1),
        // DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT (0x40).
        let desc: [u32; 12] = [w, h, format, 0, 1, 0, 0x20, 3, 0, 4, 1, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT];
        let mut swap = 0usize;
        let mut target = 0usize;
        let mut visual = 0usize;
        // IDXGIFactory2::CreateSwapChainForComposition (24),
        // IDCompositionDevice::CreateTargetForHwnd (6, topmost=TRUE) & CreateVisual (7),
        // IDCompositionVisual::SetContent (15), IDCompositionTarget::SetRoot (3).
        // `Commit()` is deferred until immediately after `Present()` draws a valid frame.
        let ok = vcall!(f2, 24, fn(usize, *const u32, usize, *mut usize) -> i32, self.dev, desc.as_ptr(), 0, &mut swap) >= 0
            && swap != 0
            && vcall!(dcomp_dev, 6, fn(HWND, i32, *mut usize) -> i32, self.hwnd, 1, &mut target) >= 0
            && target != 0
            && vcall!(dcomp_dev, 7, fn(*mut usize) -> i32, &mut visual) >= 0
            && visual != 0
            && vcall!(visual, 15, fn(usize) -> i32, swap) >= 0
            && vcall!(target, 3, fn(usize) -> i32, visual) >= 0;
        if !ok {
            if visual != 0 {
                vcall!(visual, 15, fn(usize) -> i32, 0);
            }
            if target != 0 {
                vcall!(target, 3, fn(usize) -> i32, 0);
            }
            vcall!(dcomp_dev, 3, fn() -> i32);
            for o in [visual, target, swap, dcomp_dev] {
                release(o);
            }
            return false;
        }
        self.swap = swap;
        self.composition = true;
        self.dcomp_dev = dcomp_dev;
        self.dcomp_target = target;
        self.dcomp_visual = visual;
        self.needs_dcomp_commit = true;
        true
    }

    /// IDXGISwapChain3::SetColorSpace1 (38), where the swap chain has it.
    fn set_color_space(&self, space: u32) {
        let swap3 = query(self.swap, &IID_IDXGISWAPCHAIN3);
        if swap3 != 0 {
            vcall!(swap3, 38, fn(u32) -> i32, space);
            release(swap3);
        }
    }

    /// Looks at the window's monitor at once when it moved to another one, else takes
    /// the probe thread's latest look (`DisplayProbe`), and moves the swap chain to the
    /// format it wants. Whether anything changed (everything is drawn again).
    fn check_display(&mut self) -> bool {
        let monitor = monitor_of(self.hwnd);
        let d = if monitor != self.monitor {
            self.monitor = monitor;
            self.probe.monitor.store(monitor, std::sync::atomic::Ordering::Release);
            display_of(monitor)
        } else {
            match self.probe.take(monitor) {
                Some(d) => d,
                None => return false,
            }
        };
        if d == self.display {
            return false;
        }
        let was = std::mem::replace(&mut self.display, d);
        self.params = None;
        if was.hdr != d.hdr {
            eprintln!("peerparty: session: the window's display is {}", if d.hdr { "in HDR now; it draws in scRGB" } else { "in SDR now" });
            // Resized at the next `target`, in the new format.
            self.size = (0, 0);
        }
        true
    }

    /// The back buffer's view, the buffers resized first if the window's client area was
    /// (or the display wants another format, or a DirectComposition `size_override` is active).
    fn target(&mut self, size_override: Option<(u32, u32)>) -> Option<usize> {
        let (w, h) = resolve_target_size(self.composition && self.dcomp_dev != 0, client_size(self.hwnd), size_override);
        if (w, h) != self.size && w > 0 && h > 0 {
            release(self.rtv);
            self.rtv = 0;
            vcall!(self.ctx, 110, fn() -> ());
            let (format, space) = self.display.swap_format();
            // IDXGISwapChain::ResizeBuffers (13), same count, the display's format, the
            // same flags (`ALLOW_TEARING` must be preserved when created with it).
            let flags = self.swap_flags();
            if vcall!(self.swap, 13, fn(u32, u32, u32, u32, u32) -> i32, 0, w, h, format, flags) < 0 {
                return None;
            }
            self.set_color_space(space);
            if self.dcomp_dev != 0 {
                self.needs_dcomp_commit = true;
            }
            self.size = (w, h);
        }
        if self.rtv == 0 {
            let mut tex = 0usize;
            if vcall!(self.swap, 9, fn(u32, *const Guid, *mut usize) -> i32, 0, &IID_ID3D11TEXTURE2D, &mut tex) < 0 {
                return None;
            }
            vcall!(self.dev, 9, fn(usize, usize, *mut usize) -> i32, tex, 0, &mut self.rtv);
            release(tex);
        }
        (self.rtv != 0).then_some(self.rtv)
    }

    #[cfg(test)]
    fn draw(&mut self, rtv: usize, panes: &mut [Pane], take: &[Option<(usize, u64)>]) -> Vec<(usize, usize)> {
        let empty = super::gpu_egui::EguiTextureCache::default();
        self.draw_layered(rtv, panes, take, None, &empty, None, &empty, None)
    }

    /// Draws Layer 0 (underlay), Layer 1 (game panes), Layer 2 (overlay / Layout Studio),
    /// and Layer 3 (multi-mouse GPU virtual cursors) into `rtv`. Returns the panes drawn
    /// with their slots.
    #[allow(clippy::too_many_arguments)]
    fn draw_layered(
        &mut self,
        rtv: usize,
        panes: &mut [Pane],
        take: &[Option<(usize, u64)>],
        underlay: Option<&super::gpu_egui::EguiLayer>,
        underlay_cache: &super::gpu_egui::EguiTextureCache,
        overlay: Option<&super::gpu_egui::EguiLayer>,
        overlay_cache: &super::gpu_egui::EguiTextureCache,
        stage: Option<StageTransform>,
    ) -> Vec<(usize, usize)> {
        let ctx = self.ctx;
        // DirectComposition sits above the window's black GDI background and any fallback
        // DWM thumbnails: clear transparent outside drawn GPU panes during fullscreen play
        // so thumbnails and GDI labels show through, and clear opaque black when `stage` is
        // active so Win32 GDI `paint_labels` can never bleed through `stage_rect`.
        let clear = if self.dcomp_dev != 0 && underlay.is_none() && stage.is_none() { [0.0f32, 0.0, 0.0, 0.0] } else { [0.0f32, 0.0, 0.0, 1.0] };
        vcall!(ctx, 50, fn(usize, *const f32) -> (), rtv, clear.as_ptr());
        vcall!(ctx, 33, fn(u32, *const usize, usize) -> (), 1, &rtv, 0);
        // Layer 0: GPU `egui` underlay / launcher shell.
        if let (Some(egui), Some(layer)) = (self.egui.as_mut(), underlay) {
            egui.draw(
                self.dev,
                ctx,
                0,
                underlay_cache,
                layer,
                self.size,
                self.display.hdr,
                self.display.sdr_white,
                self.cursor_blend,
                self.raster_scissor,
                self.depth,
                self.sampler,
            );
        }
        // Layer 1: Bind our own blend, depth-stencil, rasterizer, scissor and empty GS/HS/DS on
        // every draw so injected OSD hooks (such as RTSS) that leave D3D11 state dirty
        // after Present cannot cull, scissor, or mask out the panes.
        vcall!(ctx, 35, fn(usize, *const f32, u32) -> (), self.blend, [0f32; 4].as_ptr(), 0xffff_ffff);
        vcall!(ctx, 36, fn(usize, u32) -> (), self.depth, 0);
        vcall!(ctx, 43, fn(usize) -> (), self.raster);
        vcall!(ctx, 45, fn(u32, usize) -> (), 0, 0); // RSSetScissorRects
        vcall!(ctx, 17, fn(usize) -> (), 0); // IASetInputLayout
        vcall!(ctx, 24, fn(u32) -> (), 5); // TRIANGLESTRIP
        vcall!(ctx, 11, fn(usize, usize, u32) -> (), self.vs, 0, 0);
        vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.ps, 0, 0);
        vcall!(ctx, 23, fn(usize, usize, u32) -> (), 0, 0, 0); // GSSetShader
        vcall!(ctx, 60, fn(usize, usize, u32) -> (), 0, 0, 0); // HSSetShader
        vcall!(ctx, 64, fn(usize, usize, u32) -> (), 0, 0, 0); // DSSetShader
        vcall!(ctx, 16, fn(u32, u32, *const usize) -> (), 0, 1, &self.cb); // PSSetConstantBuffers
        vcall!(ctx, 10, fn(u32, u32, *const usize) -> (), 0, 1, &self.sampler);
        let mut order: Vec<usize> = (0..panes.len()).collect();
        order.sort_by_key(|&i| (panes[i].draw.z, i));
        let mut drawn = Vec::new();
        for &i in &order {
            if let (Some(o), Some(&Some((slot, ready)))) = (panes[i].shown(), take.get(i)) {
                let p = &panes[i];
                let d = match stage {
                    Some(st) => st.map_rect(p.draw.dest),
                    None => p.draw.dest,
                };
                if d.width > 0 && d.height > 0 {
                    if ready > 0 && !o.pixels {
                        // ID3D11DeviceContext4::Wait (148): the GPU waits for the copy's frame.
                        vcall!(self.ctx4, 148, fn(usize, u64) -> i32, o.content, ready);
                    }
                    let vp: [f32; 6] = [d.x as f32, d.y as f32, d.width as f32, d.height as f32, 0.0, 1.0];
                    vcall!(ctx, 44, fn(u32, *const [f32; 6]) -> (), 1, &vp);
                    let params = self.display.params(o.input, p.draw.uv, o.surface.size, d, p.draw.sharpen, p.draw.rotation);
                    if self.params != Some(params) {
                        // ID3D11DeviceContext::UpdateSubresource is slot 48.
                        vcall!(ctx, 48, fn(usize, u32, usize, *const PaneParams, u32, u32) -> (), self.cb, 0, 0, &params, 0, 0);
                        self.params = Some(params);
                    }
                    vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &o.srv[if o.pixels { 0 } else { slot }]);
                    vcall!(ctx, 13, fn(u32, u32) -> (), 4, 0);
                    drawn.push((i, slot));
                }
            }
            if panes[i].draw.toast.is_some() {
                self.draw_pane_toast(&mut panes[i], stage);
            }
        }
        // Layer 2: GPU `egui` overlay / Layout Studio / Input Stage (native HDR-aware).
        if let (Some(egui), Some(layer)) = (self.egui.as_mut(), overlay) {
            egui.draw(
                self.dev,
                ctx,
                1,
                overlay_cache,
                layer,
                self.size,
                self.display.hdr,
                self.display.sdr_white,
                self.cursor_blend,
                self.raster_scissor,
                self.depth,
                self.sampler,
            );
            // Restore quad VS/topology/layout before cursor pass.
            vcall!(ctx, 17, fn(usize) -> (), 0);
            vcall!(ctx, 24, fn(u32) -> (), 5);
            vcall!(ctx, 11, fn(usize, usize, u32) -> (), self.vs, 0, 0);
            vcall!(ctx, 16, fn(u32, u32, *const usize) -> (), 0, 1, &self.cb);
        }
        // Layer 3: Multi-mouse GPU virtual cursor quads (paused while the zoom-out shell owns input).
        if stage.is_none() {
            self.draw_cursors(panes, &order);
        }
        let null = 0usize;
        vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &null);
        drawn
    }

    /// Ensures `pane.toast_tex` matches `pane.draw.toast` and returns its SRV.
    fn sync_toast_tex(&self, pane: &mut Pane) -> Option<usize> {
        let Some(toast) = pane.draw.toast.as_ref() else {
            pane.toast_tex = None;
            return None;
        };
        if let Some(cur) = pane.toast_tex.as_ref().filter(|c| Arc::ptr_eq(&c.src, toast)) {
            return Some(cur.srv);
        }
        let (tex, srv) = self.upload_cursor_tex(toast.width, toast.height, &toast.bgra)?;
        pane.toast_tex = Some(ToastTex { tex, srv, src: Arc::clone(toast) });
        Some(srv)
    }

    /// Draws a pane's corner toast inside its pane rect in Layer 1 (zoomed with `stage`
    /// and clipped to the pane so it never overlaps Shell UI or neighbouring panes).
    fn draw_pane_toast(&mut self, pane: &mut Pane, stage: Option<StageTransform>) {
        let pr = pane.draw.pane;
        if pr.width == 0 || pr.height == 0 {
            return;
        }
        let Some((tx, ty, tw, th)) = pane.draw.toast.as_ref().map(|t| (t.x, t.y, t.width, t.height)) else {
            return;
        };
        let pane_clip = match stage {
            Some(st) => st.map_rect(pr),
            None => pr,
        };
        if pane_clip.width == 0 || pane_clip.height == 0 {
            return;
        }
        let raw = PaneRect { x: pr.x.saturating_add(tx), y: pr.y.saturating_add(ty), width: tw, height: th };
        let td = match stage {
            Some(st) => st.map_rect(raw),
            None => raw,
        };
        if td.width == 0 || td.height == 0 {
            return;
        }
        let Some(srv) = self.sync_toast_tex(pane) else { return };
        let ctx = self.ctx;
        let toast_params = PaneParams {
            input: 1,
            output: u32::from(self.display.hdr),
            sdr_white: self.display.sdr_white,
            hdr_white: HDR_WHITE_NITS,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            src_inv: [0.0, 0.0],
            sharpen: 0.0,
            rotation: 0,
        };
        vcall!(ctx, 35, fn(usize, *const f32, u32) -> (), self.cursor_blend, [0f32; 4].as_ptr(), 0xffff_ffff);
        vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.cursor_ps, 0, 0);
        vcall!(ctx, 43, fn(usize) -> (), self.raster_scissor);
        let scissor = [
            pane_clip.x.max(0),
            pane_clip.y.max(0),
            pane_clip.x.saturating_add(i32::try_from(pane_clip.width).unwrap_or(i32::MAX)).max(0),
            pane_clip.y.saturating_add(i32::try_from(pane_clip.height).unwrap_or(i32::MAX)).max(0),
        ];
        vcall!(ctx, 45, fn(u32, *const [i32; 4]) -> (), 1, &scissor);
        vcall!(ctx, 48, fn(usize, u32, usize, *const PaneParams, u32, u32) -> (), self.cb, 0, 0, &toast_params, 0, 0);
        let vp: [f32; 6] = [td.x as f32, td.y as f32, td.width as f32, td.height as f32, 0.0, 1.0];
        vcall!(ctx, 44, fn(u32, *const [f32; 6]) -> (), 1, &vp);
        vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &srv);
        vcall!(ctx, 13, fn(u32, u32) -> (), 4, 0);
        // Restore Layer 1 game-pane state for any subsequent panes in `order`.
        vcall!(ctx, 35, fn(usize, *const f32, u32) -> (), self.blend, [0f32; 4].as_ptr(), 0xffff_ffff);
        vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.ps, 0, 0);
        vcall!(ctx, 43, fn(usize) -> (), self.raster);
        vcall!(ctx, 45, fn(u32, usize) -> (), 0, 0);
        self.params = None;
    }

    /// Uploads a BGRA8 cursor image (`w x h`) into a dynamic D3D11 texture + SRV.
    fn upload_cursor_tex(&self, w: u32, h: u32, bgra: &[u8]) -> Option<(usize, usize)> {
        if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
            return None;
        }
        // D3D11_TEXTURE2D_DESC: BGRA8_UNORM (87), IMMUTABLE (1), SHADER_RESOURCE (0x8).
        let desc: [u32; 11] = [w, h, 1, 1, 87, 1, 0, 1, 0x8, 0, 0];
        #[repr(C)]
        struct SubData {
            mem: *const u8,
            pitch: u32,
            slice_pitch: u32,
        }
        let init = SubData { mem: bgra.as_ptr(), pitch: w * 4, slice_pitch: 0 };
        let (mut tex, mut srv) = (0usize, 0usize);
        if vcall!(self.dev, 5, fn(*const u32, *const SubData, *mut usize) -> i32, desc.as_ptr(), &init, &mut tex) < 0
            || vcall!(self.dev, 7, fn(usize, usize, *mut usize) -> i32, tex, 0, &mut srv) < 0
        {
            release(srv);
            release(tex);
            return None;
        }
        Some((tex, srv))
    }

    /// Ensures `pane.cursor_tex` matches the latest `CursorBitmapSlot` (or a crisp
    /// player-accented fallback arrow when the game hasn't published a bitmap).
    fn sync_cursor_tex(&self, pane: &mut Pane) -> Option<(usize, u32, u32, i32, i32)> {
        let bmp = pane.draw.input.as_ref().and_then(|m| m.cursor_bitmap());
        if let Some(slot) = bmp {
            let sgen = slot.current_shape_gen();
            if sgen != 0 {
                if let Some(cur) = pane.cursor_tex.as_ref().filter(|c| !c.is_fallback && c.shape_gen == sgen) {
                    return Some((cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y));
                }
                let mut pixels = Vec::new();
                if let Some(meta) = slot.read_into(&mut pixels)
                    && meta.width > 0
                    && meta.height > 0
                    && let Some((tex, srv)) = self.upload_cursor_tex(meta.width, meta.height, &pixels)
                {
                    pane.cursor_tex = Some(CursorTex {
                        tex,
                        srv,
                        shape_gen: meta.shape_gen,
                        width: meta.width,
                        height: meta.height,
                        hot_x: meta.hotspot_x,
                        hot_y: meta.hotspot_y,
                        is_fallback: false,
                        accent: pane.draw.accent,
                    });
                    let cur = pane.cursor_tex.as_ref().unwrap();
                    return Some((cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y));
                }
            }
        }
        if let Some(cur) = pane.cursor_tex.as_ref().filter(|c| c.is_fallback && c.accent == pane.draw.accent) {
            return Some((cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y));
        }
        let pixels = fallback_arrow_bgra(pane.draw.accent);
        let (tex, srv) = self.upload_cursor_tex(24, 24, &pixels)?;
        pane.cursor_tex = Some(CursorTex {
            tex,
            srv,
            shape_gen: 0,
            width: 24,
            height: 24,
            hot_x: 1,
            hot_y: 1,
            is_fallback: true,
            accent: pane.draw.accent,
        });
        let cur = pane.cursor_tex.as_ref().unwrap();
        Some((cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y))
    }

    /// Multi-mouse GPU virtual cursor quad pass (sub-ms, drawn right before `Present`).
    fn draw_cursors(&mut self, panes: &mut [Pane], order: &[usize]) {
        let mut any_cursor = false;
        for &i in order {
            let p = &panes[i];
            if p.draw.dest.width == 0 || p.draw.dest.height == 0 {
                continue;
            }
            if p.draw.input.as_ref().and_then(|m| m.fast_mouse()).is_some_and(|fm| fm.is_virtual_cursor()) {
                any_cursor = true;
                break;
            }
        }
        if !any_cursor {
            return;
        }
        let ctx = self.ctx;
        vcall!(ctx, 35, fn(usize, *const f32, u32) -> (), self.cursor_blend, [0f32; 4].as_ptr(), 0xffff_ffff);
        vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.cursor_ps, 0, 0);
        // Ensure `cbuffer Pane` carries current display `output` and `sdr_white` for HDR cursors.
        let cursor_params = PaneParams {
            input: 0,
            output: u32::from(self.display.hdr),
            sdr_white: self.display.sdr_white,
            hdr_white: HDR_WHITE_NITS,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            src_inv: [0.0, 0.0],
            sharpen: 0.0,
            rotation: 0,
        };
        if self.params != Some(cursor_params) {
            vcall!(ctx, 48, fn(usize, u32, usize, *const PaneParams, u32, u32) -> (), self.cb, 0, 0, &cursor_params, 0, 0);
            self.params = Some(cursor_params);
        }
        vcall!(ctx, 43, fn(usize) -> (), self.raster_scissor);
        for &i in order {
            let p = &mut panes[i];
            let d = p.draw.dest;
            if d.width == 0 || d.height == 0 {
                continue;
            }
            let Some(mapping) = p.draw.input.as_ref() else { continue };
            let Some(fm) = mapping.fast_mouse() else { continue };
            if !fm.is_virtual_cursor() {
                continue;
            }
            p.last_cursor_gen = fm.generation();
            // Respect game-requested cursor hiding / FPS mouselook recentering.
            if let Some((fb, _)) = mapping.cursor_channel().and_then(|ch| ch.read_feedback())
                && (fb.hidden_show() || fb.hidden_shape() || fb.recentering())
            {
                continue;
            }
            let (gx, gy) = fm.cursor_xy();
            let (src_w, src_h) = p
                .shown()
                .map(|o| o.surface.size)
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or((d.width, d.height));
            let uv = p.draw.uv;
            let u = (gx as f32 / src_w.max(1) as f32).clamp(0.0, 1.0);
            let v = (gy as f32 / src_h.max(1) as f32).clamp(0.0, 1.0);
            let du = (uv[2] - uv[0]).max(1e-5);
            let dv = (uv[3] - uv[1]).max(1e-5);
            let rx = ((u - uv[0]) / du).clamp(0.0, 1.0);
            let ry = ((v - uv[1]) / dv).clamp(0.0, 1.0);
            let sx = d.x as f32 + rx * d.width as f32;
            let sy = d.y as f32 + ry * d.height as f32;
            let Some((srv, cw, ch, hx, hy)) = self.sync_cursor_tex(p) else { continue };
            let scissor: [i32; 4] = [d.x, d.y, d.x.saturating_add(d.width as i32), d.y.saturating_add(d.height as i32)];
            vcall!(ctx, 45, fn(u32, *const [i32; 4]) -> (), 1, &scissor);
            let vp: [f32; 6] = [sx - hx as f32, sy - hy as f32, cw as f32, ch as f32, 0.0, 1.0];
            vcall!(ctx, 44, fn(u32, *const [f32; 6]) -> (), 1, &vp);
            vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &srv);
            vcall!(ctx, 13, fn(u32, u32) -> (), 4, 0);
        }
        vcall!(ctx, 43, fn(usize) -> (), self.raster);
        vcall!(ctx, 45, fn(u32, usize) -> (), 0, 0);
    }

    /// A pixel pane's frame in `slot` (sequence `seq`) uploaded, unless it already is.
    fn upload(&self, o: &mut Opened, slot: usize, seq: u32) {
        let Some(p) = o.surface.pixels.as_ref().filter(|_| o.uploaded != Some((slot, seq))) else { return };
        let mut mapped = [0usize; 2];
        // ID3D11DeviceContext::Map (14), WRITE_DISCARD; Unmap (15).
        if vcall!(self.ctx, 14, fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32, o.tex[0], 0, 4, 0, &mut mapped) < 0 {
            return;
        }
        let pitch = mapped[1] & 0xffff_ffff;
        let rows = p.slot(slot);
        let n = (p.width * peerparty_protocol::frame_ring::bytes_per_pixel(p.format).unwrap_or(4)) as usize;
        for y in 0..p.height as usize {
            let from = &rows[y * p.stride as usize..y * p.stride as usize + n];
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), (mapped[0] + y * pitch) as *mut u8, n) };
        }
        vcall!(self.ctx, 15, fn(usize, u32) -> (), o.tex[0], 0);
        o.uploaded = Some((slot, seq));
    }

    /// A copy's textures and fences, opened here; for pixels, a texture to upload them to.
    fn open(&self, s: &Arc<SharedSurface>) -> Option<Opened> {
        let format = view_format(s.format);
        let input = input_of(format, s.color_space);
        let mut o = Opened { surface: s.clone(), tex: [0; SLOTS], srv: [0; SLOTS], content: 0, armed_fence: 0, release: 0, released: 0, input, pixels: false, uploaded: None, last: None };
        if let Some(p) = &s.pixels {
            // D3D11_TEXTURE2D_DESC: DYNAMIC, SHADER_RESOURCE, CPU_ACCESS_WRITE.
            let desc: [u32; 11] = [p.width, p.height, 1, 1, format, 1, 0, 2, 0x8, 0x10000, 0];
            if vcall!(self.dev, 5, fn(*const u32, usize, *mut usize) -> i32, desc.as_ptr(), 0, &mut o.tex[0]) < 0
                || vcall!(self.dev, 7, fn(usize, usize, *mut usize) -> i32, o.tex[0], 0, &mut o.srv[0]) < 0
            {
                return None;
            }
            o.pixels = true;
            return Some(o);
        }
        for i in 0..SLOTS {
            // ID3D11Device1::OpenSharedResource1 is slot 48.
            if vcall!(self.dev1, 48, fn(HANDLE, *const Guid, *mut usize) -> i32, s.textures[i], &IID_ID3D11TEXTURE2D, &mut o.tex[i]) < 0 {
                return None;
            }
            // D3D11_SHADER_RESOURCE_VIEW_DESC: TEXTURE2D, mip 0, one level.
            let desc: [u32; 6] = [format, 4, 0, 1, 0, 0];
            if vcall!(self.dev, 7, fn(usize, *const u32, *mut usize) -> i32, o.tex[i], desc.as_ptr(), &mut o.srv[i]) < 0 {
                return None;
            }
        }
        // ID3D11Device5::OpenSharedFence is slot 67.
        for (h, out) in [(s.content, &mut o.content), (s.release, &mut o.release)] {
            if vcall!(self.dev5, 67, fn(HANDLE, *const Guid, *mut usize) -> i32, h, &IID_ID3D11FENCE, out) < 0 {
                return None;
            }
        }
        // Start where the release fence is (another device may have signalled it).
        o.released = vcall!(o.release, 8, fn() -> u64);
        Some(o)
    }
}

/// Packs an optional `(width, height)` render-size override into a single `u64` (`0` = none).
fn pack_size_override(size: Option<(u32, u32)>) -> u64 {
    match size {
        Some((w, h)) if w > 0 && h > 0 => ((w as u64) << 32) | (h as u64),
        _ => 0,
    }
}

/// Unpacks a packed render-size override (`0` -> `None`).
fn unpack_size_override(packed: u64) -> Option<(u32, u32)> {
    let w = (packed >> 32) as u32;
    let h = packed as u32;
    (w > 0 && h > 0).then_some((w, h))
}

/// Pure helper: chooses the swap-chain render size. DirectComposition swap chains are
/// independent of the HWND client rect, so a positive `size_override` takes precedence
/// over `client`; non-composition swap chains always track `client`.
fn resolve_target_size(composition: bool, client: (u32, u32), size_override: Option<(u32, u32)>) -> (u32, u32) {
    if composition
        && let Some((ow, oh)) = size_override
        && ow > 0
        && oh > 0
    {
        (ow, oh)
    } else {
        client
    }
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    let mut r = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut r) } == 0 {
        return (0, 0);
    }
    ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
}

/// Notes once when an external OSD hook DLL (such as RTSS) is loaded in the compositor
/// process so diagnostics immediately show it.
fn note_external_osd() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    static NOTED: AtomicBool = AtomicBool::new(false);
    if NOTED.load(Ordering::Relaxed) {
        return;
    }
    for dll in ["RTSSHooks64.dll", "RTSSHooks.dll"] {
        let w = wide(dll);
        if !unsafe { GetModuleHandleW(w.as_ptr()) }.is_null() {
            if !NOTED.swap(true, Ordering::Relaxed) {
                eprintln!("peerparty: session: {dll} is loaded in the compositor process; pipeline state is rebound every frame");
            }
            return;
        }
    }
}

/// Cached GPU cursor texture for a pane (uploaded from `CursorBitmapSlot` on shape
/// changes, or built-in crisp arrow fallback tinted with the player's accent outline).
struct CursorTex {
    tex: usize,
    srv: usize,
    shape_gen: u32,
    width: u32,
    height: u32,
    hot_x: i32,
    hot_y: i32,
    is_fallback: bool,
    accent: [u8; 4],
}

impl Drop for CursorTex {
    fn drop(&mut self) {
        release(self.srv);
        release(self.tex);
    }
}

/// Crisp 24x24 BGRA8 pointer arrow with white fill and player-accent colored outline
/// (`accent` is `[r, g, b, a]`), hotspot at `(1, 1)`.
fn fallback_arrow_bgra(accent: [u8; 4]) -> Vec<u8> {
    const W: usize = 24;
    const H: usize = 24;
    const MASK: [&str; H] = [
        "XX......................",
        "XWX.....................",
        "XWWX....................",
        "XWWWX...................",
        "XWWWWX..................",
        "XWWWWWX.................",
        "XWWWWWWX................",
        "XWWWWWWWX...............",
        "XWWWWWWWWX..............",
        "XWWWWWWWWWX.............",
        "XWWWWWWWWWWX............",
        "XWWWWWWWWWWWX...........",
        "XWWWWWWWWWWWWX..........",
        "XWWWWWWWWWWWWWX.........",
        "XWWWWWWXXXXXXXX.........",
        "XWWWWWWX................",
        "XWWXWWWX................",
        "XWX.XWWWX...............",
        "XX..XWWWX...............",
        ".....XWWWX..............",
        ".....XWWWX..............",
        "......XWWX..............",
        "......XXX...............",
        "........................",
    ];
    let mut out = vec![0u8; W * H * 4];
    for (y, row) in MASK.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate() {
            let i = (y * W + x) * 4;
            match ch {
                b'W' => {
                    out[i] = 255;
                    out[i + 1] = 255;
                    out[i + 2] = 255;
                    out[i + 3] = 255;
                }
                b'X' => {
                    out[i] = accent[2];
                    out[i + 1] = accent[1];
                    out[i + 2] = accent[0];
                    out[i + 3] = 255;
                }
                _ => {}
            }
        }
    }
    out
}

/// Cached GPU texture for a pane's corner toast bitmap.
struct ToastTex {
    tex: usize,
    srv: usize,
    src: Arc<PaneToast>,
}

impl Drop for ToastTex {
    fn drop(&mut self) {
        release(self.srv);
        release(self.tex);
    }
}

/// A pane on the drawing thread.
struct Pane {
    draw: PaneDraw,
    opened: Option<Opened>,
    /// The set before `opened`, its last frame shown until `opened` has one of its own
    /// (a copy's new set, after a resize, comes a frame or so before its first frame).
    previous: Option<Opened>,
    /// The surface couldn't be opened here (another adapter): not tried again.
    failed: Option<Arc<SharedSurface>>,
    /// The adapter that surface's textures are on, when it isn't the device's.
    failed_on: Option<Luid>,
    /// How its frames were shown lately (`Shown`).
    shown: Shown,
    /// Cached GPU virtual cursor texture for this pane (multi-mouse mode).
    cursor_tex: Option<CursorTex>,
    /// Last `FastMouseBlock::generation()` drawn for this pane.
    last_cursor_gen: u32,
    /// Cached GPU texture for `draw.toast`.
    toast_tex: Option<ToastTex>,
}

impl Default for Pane {
    fn default() -> Pane {
        Pane {
            draw: PaneDraw {
                dest: PaneRect { x: 0, y: 0, width: 0, height: 0 },
                pane: PaneRect { x: 0, y: 0, width: 0, height: 0 },
                uv: FULL_UV,
                z: 0,
                rotation: 0,
                sharpen: false,
                ring: None,
                surface: None,
                input: None,
                accent: [0x5b, 0x8d, 0xef, 0xff],
                toast: None,
            },
            opened: None,
            previous: None,
            failed: None,
            failed_on: None,
            shown: Shown::default(),
            cursor_tex: None,
            last_cursor_gen: 0,
            toast_tex: None,
        }
    }
}

/// How a pane's frames were shown since `since`, said in its copy's log every
/// `SHOWN_EVERY`: an even pane shows each of its frames once; one shown twice and the
/// next never shown is a stutter.
#[derive(Default)]
struct Shown {
    since: Option<std::time::Instant>,
    /// The sequence number last drawn.
    last: Option<u32>,
    new: u32,
    again: u32,
    missed: u32,
    presents: u32,
}

const SHOWN_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

impl Shown {
    /// The window presented with frame `seq` of this pane drawn (None: a frame of an older
    /// set, not counted).
    fn presented(&mut self, seq: Option<u32>) {
        self.presents += 1;
        let Some(seq) = seq else { return };
        match self.last {
            Some(l) if l == seq => self.again += 1,
            Some(l) => {
                self.new += 1;
                // Sequence numbers are 24 bits (`frame_ring::pack`); a jump of more than
                // a few seconds' frames is a ring set up again, not frames missed.
                let gap = seq.wrapping_sub(l) & 0xff_ffff;
                if gap <= 1000 {
                    self.missed += gap - 1;
                }
            }
            None => self.new += 1,
        }
        self.last = Some(seq);
    }

    /// The line for the last `SHOWN_EVERY`, once it's over (and the counts start again).
    fn report(&mut self, now: std::time::Instant) -> Option<String> {
        let since = *self.since.get_or_insert(now);
        let secs = now.duration_since(since).as_secs_f32();
        if secs < SHOWN_EVERY.as_secs_f32() {
            return None;
        }
        let line = format!(
            "{} new frames shown ({:.0} a second), {} shown again while it had none newer, {} it made never shown; the window drew {:.0} a second",
            self.new,
            self.new as f32 / secs,
            self.again,
            self.missed,
            self.presents as f32 / secs
        );
        *self = Shown { since: Some(now), last: self.last, ..Shown::default() };
        Some(line)
    }
}

/// Forgets everything opened on the window's device (it's lost, or being replaced): the
/// copies' textures are opened again on the next one. Nothing of the old device may be
/// drawn or signalled on a new one.
fn reset_gpu(panes: &mut [Pane]) {
    for p in panes {
        p.opened = None;
        p.previous = None;
        p.failed = None;
        p.failed_on = None;
        p.cursor_tex = None;
        p.toast_tex = None;
    }
}

impl Pane {
    /// The set drawn: the newest one with a frame (the previous one until the new one
    /// has its first).
    fn shown(&self) -> Option<&Opened> {
        self.opened.as_ref().filter(|o| o.last.is_some()).or(self.previous.as_ref()).or(self.opened.as_ref())
    }
}

/// Completed value of `o.content`, or `None` when missing / device-removed (`u64::MAX`).
fn content_completed(o: &Opened) -> Option<u64> {
    if o.content == 0 {
        return None;
    }
    // ID3D11Fence::GetCompletedValue is slot 8.
    let done = vcall!(o.content, 8, fn() -> u64);
    (done != u64::MAX).then_some(done)
}

/// Arms `wake_event` via `ID3D11Fence::SetEventOnCompletion` for `target > done` so
/// `WaitForMultipleObjects` wakes as soon as the GPU finishes without piling up
/// redundant kernel fence callbacks or stalling the compositor CPU thread.
fn arm_content_fence(o: &mut Opened, done: u64, target: u64, wake_event: HANDLE) {
    if target <= done || wake_event.is_null() {
        return;
    }
    if o.armed_fence <= done || o.armed_fence > target {
        // ID3D11Fence::SetEventOnCompletion is slot 9.
        if vcall!(o.content, 9, fn(u64, HANDLE) -> i32, target, wake_event) >= 0 {
            o.armed_fence = target;
        }
    }
}

/// Whether `take_frames` would find something new to draw: a pane's copy has published a
/// GPU-completed frame not drawn yet (in any slot of its generation), a pane has moved on
/// from its previous set, or a virtual cursor moved. Checks all visible panes without
/// short-circuiting so any pane with an in-flight content fence arms `frames` for wake-up.
fn any_fresh(panes: &mut [Pane], frames: HANDLE) -> bool {
    let mut fresh = false;
    for p in panes.iter_mut() {
        let visible = p.draw.dest.width > 0 && p.draw.dest.height > 0;
        if !visible {
            continue;
        }
        if let (Some(o), Some(ring)) = (p.opened.as_mut(), p.draw.ring.as_ref()) {
            if o.last.is_some() && p.previous.is_some() {
                fresh = true;
            } else if o.pixels {
                if ring.header().peek(o.surface.generation).is_some_and(|f| o.last != Some(f)) {
                    fresh = true;
                }
            } else if let Some(done) = content_completed(o) {
                let (newest_ready, earliest_pending) = ring.header().inspect_slots(o.surface.generation, done);
                if let Some(pending) = earliest_pending {
                    arm_content_fence(o, done, pending, frames);
                }
                if newest_ready.is_some_and(|f| o.last != Some(f)) {
                    fresh = true;
                }
            }
        }
        if p.draw.input.as_ref().and_then(|m| m.fast_mouse()).is_some_and(|fm| fm.is_virtual_cursor() && fm.generation() != p.last_cursor_gen) {
            fresh = true;
        }
    }
    fresh
}

/// Writes `line` into every active copy's hook log (once per unique PID).
fn note_all(panes: &[Pane], line: &str) {
    let mut seen = Vec::new();
    for p in panes {
        let pid = p.opened.as_ref().map(|o| o.surface.pid).or_else(|| p.draw.surface.as_ref().map(|s| s.pid)).unwrap_or(0);
        if pid != 0 && !seen.contains(&pid) {
            seen.push(pid);
            crate::launch::note(pid, line);
        }
    }
}

/// Each pane's newest GPU-completed frame (`RingHeader::take_ready`), its pixels uploaded:
/// whether any is new, what each pane draws (slot and content-fence value), and whether
/// that's its current set's frame taken now (only those are released: an old set's fence
/// means nothing to the copy now).
fn take_frames(r: &mut Renderer, panes: &mut [Pane], dirty: &mut bool, frames: HANDLE) -> (bool, Vec<Option<(usize, u64)>>, Vec<bool>) {
    let mut fresh = false;
    let mut take: Vec<Option<(usize, u64)>> = Vec::with_capacity(panes.len());
    let mut taken: Vec<bool> = Vec::with_capacity(panes.len());
    for p in panes.iter_mut() {
        let mut t = None;
        let mut now = false;
        let visible = p.draw.dest.width > 0 && p.draw.dest.height > 0;
        if let (Some(o), Some(ring), true) = (p.opened.as_mut(), p.draw.ring.as_ref(), visible) {
            if o.pixels {
                match ring.header().take(o.surface.generation) {
                    Some(f) => {
                        if o.last != Some((f.slot, f.seq)) {
                            fresh = true;
                        }
                        o.last = Some((f.slot, f.seq));
                        t = Some((f.slot, 0));
                        now = true;
                        // Pixels are copied out now: the hook may write the slot once
                        // it's no longer the one taken.
                        r.upload(o, f.slot, f.seq);
                    }
                    // A newer generation's surface hasn't come yet: the last frame again.
                    None => t = o.last.map(|(slot, _)| (slot, 0)),
                }
            } else if let Some(done) = content_completed(o) {
                let generation = o.surface.generation;
                let (_, earliest_pending) = ring.header().inspect_slots(generation, done);
                if let Some(pending) = earliest_pending {
                    arm_content_fence(o, done, pending, frames);
                }
                if let Some(f) = ring.header().take_ready(generation, |ready| ready == 0 || ready <= done) {
                    if o.last != Some((f.slot, f.seq)) {
                        fresh = true;
                    }
                    o.last = Some((f.slot, f.seq));
                    t = Some((f.slot, 0));
                    now = true;
                } else if let Some((slot, _)) = o.last {
                    t = Some((slot, 0));
                    // Signal release only if this generation is still active in the ring.
                    now = ring.header().published().is_some_and(|p| p.generation == generation);
                }
            }
            if o.last.is_some() && p.previous.take().is_some() {
                *dirty = true;
            }
        }
        if t.is_none()
            && let Some(prev) = p.previous.as_ref()
        {
            // Neither waited on nor released: that set is done with.
            t = prev.last.map(|(slot, _)| (slot, 0));
        }
        take.push(t);
        taken.push(now);
    }
    (fresh, take, taken)
}

fn run(hwnd: usize, shared: &Shared, frames: HANDLE, wake: HANDLE, pause_on_occluded: bool) {
    let hwnd = hwnd as HWND;
    let mut panes: Vec<Pane> = Vec::new();
    let mut seen = u64::MAX;
    let mut ui_seen = 0u64;
    let mut stage_seen = 0u64;
    let mut override_seen = 0u64;
    let mut stage: Option<StageTransform> = None;
    let mut underlay: Option<super::gpu_egui::EguiLayer> = None;
    let mut overlay: Option<super::gpu_egui::EguiLayer> = None;
    let mut underlay_cache = super::gpu_egui::EguiTextureCache::default();
    let mut overlay_cache = super::gpu_egui::EguiTextureCache::default();
    let mut gpu: Option<Renderer> = None;
    // The adapter no device could be made on, so it isn't retried every frame.
    let mut failed_luid: Option<Luid> = None;
    // The adapter the next device goes on, when a copy's frames moved to another one.
    let mut prefer: Option<Luid> = None;
    // How many times the device was given up (logged the first few).
    let mut lost = 0u32;
    let mut wait_timeouts = 0u32;
    let mut stall_logs = 0u32;
    let mut dirty = true;
    // Since when Present has said the window can't be seen (DXGI_STATUS_OCCLUDED: the
    // screen locked, another window full screen over it): nothing is drawn meanwhile,
    // and a test present every OCCLUDED_RETRY says when it can be again.
    let mut occluded: Option<std::time::Instant> = None;
    loop {
        let events = [frames, wake];
        unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, 250) };
        if shared.quit.load(Ordering::Acquire) {
            break;
        }
        // What the session wants.
        {
            let w = shared.want.lock().unwrap_or_else(|e| e.into_inner());
            if w.0 != seen {
                seen = w.0;
                if w.1.len() < panes.len() {
                    for p in panes.drain(w.1.len()..) {
                        if let Some(r) = &p.draw.ring {
                            let wake_copy = r.header().set_flag(FLAG_COMPOSITOR_LIVE, false)
                                | r.header().set_flag(FLAG_HIDDEN, false);
                            if wake_copy {
                                r.signal_pace();
                            }
                            r.header().stop_reading();
                        }
                    }
                }
                panes.resize_with(w.1.len(), Pane::default);
                for (p, d) in panes.iter_mut().zip(w.1.iter()) {
                    let same_surface = match (&p.draw.surface, &d.surface) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    };
                    if !same_surface {
                        // A new set: the old one's last frame stays up meanwhile.
                        let old = p.opened.take().filter(|o| o.last.is_some());
                        p.previous = if d.surface.is_some() { old.or(p.previous.take()) } else { None };
                        p.failed = None;
                        p.failed_on = None;
                        if d.surface.is_none()
                            && let Some(r) = &p.draw.ring
                        {
                            if r.header().set_flag(FLAG_COMPOSITOR_LIVE, false) {
                                r.signal_pace();
                            }
                            r.header().stop_reading();
                        }
                    }
                    if d.toast.is_none() {
                        p.toast_tex = None;
                    }
                    p.draw = d.clone();
                }
                dirty = true;
            }
        }
        // GPU `egui` UI layers (underlay + overlay) and accumulated texture deltas.
        {
            let mut ui = shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            if ui.rev != ui_seen {
                ui_seen = ui.rev;
                if ui.evict_underlay {
                    ui.evict_underlay = false;
                    underlay_cache.clear();
                    if let Some(e) = gpu.as_mut().and_then(|r| r.egui.as_mut()) {
                        e.evict_slot(0);
                    }
                }
                if ui.evict_overlay {
                    ui.evict_overlay = false;
                    overlay_cache.clear();
                    if let Some(e) = gpu.as_mut().and_then(|r| r.egui.as_mut()) {
                        e.evict_slot(1);
                    }
                }
                underlay = ui.underlay.clone();
                overlay = ui.overlay.clone();
                for d in ui.underlay_deltas.drain(..) {
                    underlay_cache.apply_delta(d);
                }
                for d in ui.overlay_deltas.drain(..) {
                    overlay_cache.apply_delta(d);
                }
                dirty = true;
            }
        }
        // Optional GPU stage zoom transform (zoom-out shell frame).
        {
            let s = shared.stage.lock().unwrap_or_else(|e| e.into_inner());
            if s.0 != stage_seen {
                stage_seen = s.0;
                stage = s.1;
                dirty = true;
            }
        }
        // Optional DirectComposition target-size override (pre-render before SetWindowPos).
        let override_packed = shared.target_size_override.load(Ordering::Acquire);
        if override_packed != override_seen {
            override_seen = override_packed;
            dirty = true;
        }
        let size_override = unpack_size_override(override_packed);
        let has_ui = underlay.is_some() || overlay.is_some() || panes.iter().any(|p| p.draw.toast.is_some());
        // A device on the copies' adapter (or default adapter when GPU UI is active).
        if gpu.is_none()
            && let Some(luid) = prefer.take().or_else(|| {
                if let Some(s) = panes.iter().find_map(|p| p.draw.surface.clone()) {
                    if s.pixels.is_some() { default_luid() } else { luid_of(s.textures[0]) }
                } else if has_ui {
                    default_luid()
                } else {
                    None
                }
            })
            && failed_luid != Some(luid)
        {
            // Always start in DirectComposition; the check below switches to HWND flip
            // only once the display HDR state and sync interval permit it.
            gpu = Renderer::new_with_mode(hwnd, luid, true);
            wait_timeouts = 0;
            if let Some(r) = &gpu {
                let mode = r.swap_mode_desc();
                note_all(&panes, &format!("session: compositor swap chain ready ({mode}, 3 buffers, {})", if r.display.hdr { "HDR scRGB" } else { "SDR" }));
            } else {
                failed_luid = Some(luid);
            }
            dirty = true;
        }
        let Some(r) = gpu.as_mut() else {
            shared.composition_active.store(false, Ordering::Release);
            set_live(shared, &panes, false);
            set_failed_with_uninit(shared, &panes, failed_luid.is_some(), true);
            continue;
        };
        shared.composition_active.store(r.composition && r.dcomp_dev != 0, Ordering::Release);
        if shared.hold_frame.load(Ordering::Acquire) && panes.is_empty() {
            set_live(shared, &panes, false);
            dirty = false;
            continue;
        }
        if r.check_display() {
            dirty = true;
        }
        let sync_interval = shared.sync_interval.load(Ordering::Acquire).min(4);
        let want_comp = want_composition(
            shared.need_transparency.load(Ordering::Acquire),
            sync_interval,
            r.allow_tearing,
            r.display.hdr,
        );
        if r.composition != want_comp && if want_comp { !r.dcomp_failed } else { !r.hwnd_flip_failed } {
            if r.switch_swap_chain(want_comp) {
                let mode = r.swap_mode_desc();
                note_all(&panes, &format!("session: compositor swap chain switched to {mode}"));
                dirty = true;
            } else if r.swap == 0 {
                note_all(&panes, "session: compositor swap chain switch lost the swap chain; making a new device");
                set_live(shared, &panes, false);
                reset_gpu(&mut panes);
                gpu = None;
                failed_luid = None;
                set_failed(shared, &panes, false);
                continue;
            } else if want_comp {
                r.dcomp_failed = true;
                note_all(&panes, "session: compositor DirectComposition swap chain unavailable; staying on HWND flip");
            } else {
                r.hwnd_flip_failed = true;
                note_all(&panes, "session: compositor HWND flip swap chain unavailable; staying on DirectComposition");
            }
        }
        for (i, p) in panes.iter_mut().enumerate() {
            if p.opened.is_none()
                && let Some(s) = p.draw.surface.clone()
                && p.failed.as_ref().is_none_or(|f| !Arc::ptr_eq(f, &s))
            {
                p.opened = r.open(&s);
                if p.opened.is_none() {
                    let on = if s.pixels.is_some() { None } else { luid_of(s.textures[0]).filter(|l| *l != r.luid) };
                    eprintln!(
                        "peerparty: session: copy {}'s frames (set {}, format {}) can't be drawn by the window's device{}; its window is shown instead",
                        i + 1,
                        s.generation,
                        s.format,
                        if on.is_some() { " (they're on another graphics adapter)" } else { "" }
                    );
                    p.failed = Some(s);
                    p.failed_on = on;
                    // Not the old set's last frame forever: the thumbnail takes over.
                    if p.previous.take().is_some() {
                        dirty = true;
                    }
                    if let Some(ring) = &p.draw.ring {
                        if ring.header().set_flag(FLAG_COMPOSITOR_LIVE, false) {
                            ring.signal_pace();
                        }
                        ring.header().stop_reading();
                    }
                }
            }
        }
        // The copies' frames moved to another adapter (a splash screen on one GPU, the
        // game on the other): with nothing drawn from this device, move to that one.
        if panes.iter().all(|p| p.opened.is_none() && p.previous.is_none())
            && let Some(other) = panes.iter().find_map(|p| p.failed_on).filter(|l| failed_luid != Some(*l))
        {
            eprintln!("peerparty: session: the copies' frames are on another graphics adapter now; the window's device moves there");
            reset_gpu(&mut panes);
            gpu = None;
            prefer = Some(other);
            set_live(shared, &panes, false);
            set_failed(shared, &panes, false);
            continue;
        }
        set_failed(shared, &panes, false);
        // Minimized: nothing is shown, so nothing is taken, uploaded or presented.
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hwnd) } != 0 {
            set_live(shared, &panes, false);
            continue;
        }
        // Not seen: as minimized, until a test present (DXGI_PRESENT_TEST, nothing shown)
        // says it is again. Without vsync to wait on, drawing would only spin.
        if let Some(since) = occluded {
            if since.elapsed() < OCCLUDED_RETRY || vcall!(r.swap, 8, fn(u32, u32) -> i32, 0, DXGI_PRESENT_TEST) == DXGI_STATUS_OCCLUDED {
                if since.elapsed() >= OCCLUDED_RETRY {
                    occluded = Some(std::time::Instant::now());
                }
                set_live(shared, &panes, false);
                continue;
            }
            eprintln!("peerparty: session: the window can be seen again; drawing resumes");
            note_all(&panes, "session: the window can be seen again; drawing resumes");
            occluded = None;
            dirty = true;
        }
        let fresh = any_fresh(&mut panes, frames);
        set_live(shared, &panes, true);
        if !fresh && !dirty {
            continue;
        }
        if !r.waitable.is_null() {
            let rc = unsafe { WaitForSingleObjectEx(r.waitable, 100 * sync_interval.max(1), 1) };
            if rc != WAIT_OBJECT_0 {
                wait_timeouts += 1;
                // Release frame pacing right away so copies aren't throttled while the
                // swap chain isn't signalling its latency waitable.
                set_live(shared, &panes, false);
                if wait_timeouts == 1 || wait_timeouts == MAX_WAIT_TIMEOUTS {
                    let msg = format!("session: compositor frame waitable timed out (rc={rc:#x}, count={wait_timeouts})");
                    eprintln!("peerparty: {msg}");
                    note_all(&panes, &msg);
                }
                if wait_timeouts >= MAX_WAIT_TIMEOUTS {
                    reset_gpu(&mut panes);
                    gpu = None;
                    failed_luid = None;
                    set_failed(shared, &panes, false);
                    wait_timeouts = 0;
                }
                continue;
            }
            wait_timeouts = 0;
        }
        // Taken once there's room (only looked at before the wait): the frame event woke
        // this for one copy's frame, and another copy's of this same refresh, published
        // while waiting, is drawn now. Taken only before the wait, the copy that published
        // second each refresh had its frame drawn a refresh late, shown twice and skipped
        // as the games' timing drifted; taken both times, each frame was copied twice.
        let (_, take, taken) = take_frames(r, &mut panes, &mut dirty, frames);
        let Some(rtv) = r.target(size_override) else {
            lost += 1;
            if lost <= 5 {
                let msg = format!("session: the window's swap chain couldn't be resized; making a new device (time {lost})");
                eprintln!("peerparty: {msg}");
                note_all(&panes, &msg);
            }
            set_live(shared, &panes, false);
            reset_gpu(&mut panes);
            gpu = None;
            failed_luid = None;
            set_failed(shared, &panes, false);
            continue;
        };
        let _drawn = r.draw_layered(rtv, &mut panes, &take, underlay.as_ref(), &underlay_cache, overlay.as_ref(), &overlay_cache, stage);
        // IDXGISwapChain::Present (8): 0 = immediate/tearing, 1 = full, 2 = 1/2, 3 = 1/3.
        let (interval, flags) = present_args(sync_interval, r.composition, r.allow_tearing);
        let present_at = std::time::Instant::now();
        let hr = vcall!(r.swap, 8, fn(u32, u32) -> i32, interval, flags);
        if hr >= 0 {
            if r.needs_dcomp_commit && r.dcomp_dev != 0 {
                vcall!(r.dcomp_dev, 3, fn() -> i32); // Commit
                r.needs_dcomp_commit = false;
            }
            shared.presented_size.store(((r.size.0 as u64) << 32) | (r.size.1 as u64), Ordering::Release);
            shared.presented_rev.fetch_add(1, Ordering::Release);
        }
        let present_ms = present_at.elapsed().as_millis();
        if present_ms >= PRESENT_STALL_MS {
            stall_logs += 1;
            if stall_logs <= 5 {
                let msg = format!("session: compositor Present stalled for {present_ms} ms (hr={hr:#x})");
                eprintln!("peerparty: {msg}");
                note_all(&panes, &msg);
            }
        }
        if hr < 0 {
            set_live(shared, &panes, false);
        }
        if pause_on_occluded && hr == DXGI_STATUS_OCCLUDED && occluded.is_none() {
            let msg = "session: the window can't be seen (the screen is locked, or a full-screen window covers it); nothing is drawn until it can";
            eprintln!("peerparty: {msg}");
            note_all(&panes, msg);
            occluded = Some(std::time::Instant::now());
            set_live(shared, &panes, false);
        }
        // Signal pace and release fences for every visible pane that produced a frame —
        // including panes occluded by full-screen shell tabs (such as Library's 1x1 stage)
        // whose quads were skipped — so running games keep their exact native framerate.
        for (i, slot_opt) in take.iter().enumerate() {
            let Some(&(slot, _)) = slot_opt.as_ref() else { continue };
            let p = &mut panes[i];
            if p.draw.dest.width == 0 || p.draw.dest.height == 0 {
                continue;
            }
            let Some(ring) = p.draw.ring.as_ref() else { continue };
            ring.header().presented();
            ring.signal_pace();
            // The previous set's frame (drawn while the new one has none), or the last
            // frame of a set the copy has moved on from, isn't released.
            let Some(o) = p.opened.as_mut().filter(|o| !o.pixels && taken[i]) else { continue };
            o.released += 1;
            vcall!(r.ctx4, 147, fn(usize, u64) -> i32, o.release, o.released);
            ring.header().release(o.surface.generation, slot, o.released);
        }
        vcall!(r.ctx, 111, fn() -> ());
        dirty = false;
        // Each pane's frames as shown, in its copy's log now and then.
        let now = std::time::Instant::now();
        for (i, p) in panes.iter_mut().enumerate() {
            let Some(o) = p.opened.as_ref() else { continue };
            p.shown.presented(o.last.map(|(_, seq)| seq));
            if let Some(line) = p.shown.report(now) {
                crate::launch::note(o.surface.pid, &format!("session: player {}'s pane over the last {} s: {line}", i + 1, SHOWN_EVERY.as_secs()));
            }
        }
        // DXGI_ERROR_DEVICE_REMOVED / DEVICE_RESET: start over on a new device.
        if hr == 0x887A_0005_u32 as i32 || hr == 0x887A_0007_u32 as i32 {
            let msg = format!("session: the window's graphics device was lost ({hr:#x}); making a new one");
            eprintln!("peerparty: {msg}");
            note_all(&panes, &msg);
            set_live(shared, &panes, false);
            reset_gpu(&mut panes);
            gpu = None;
            failed_luid = None;
            set_failed(shared, &panes, false);
        }
    }
    for p in &panes {
        if let Some(r) = &p.draw.ring {
            r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
            r.header().set_flag(FLAG_HIDDEN, false);
            r.signal_pace();
            r.header().stop_reading();
        }
    }
    drop(panes);
    drop(gpu);
}

fn set_live(shared: &Shared, panes: &[Pane], presenting: bool) {
    let has_frame = |p: &Pane| p.shown().is_some_and(|o| o.last.is_some());
    let any_visible = shared.session_any_visible.load(Ordering::Acquire) || panes.iter().any(|p| p.draw.dest.width > 0 && p.draw.dest.height > 0);
    for p in panes {
        let has_frame = has_frame(p);
        if let Some(ring) = &p.draw.ring {
            let visible = p.draw.dest.width > 0 && p.draw.dest.height > 0;
            let active = presenting && has_frame && visible;
            // Throttle only panes explicitly hidden while another pane is zoomed on screen
            // (never while the whole session window is minimized or occluded).
            let hidden = presenting && any_visible && !visible;
            let was_live = ring.header().set_flag(FLAG_COMPOSITOR_LIVE, active);
            let was_hidden = ring.header().set_flag(FLAG_HIDDEN, hidden);
            if (was_live && !active) || (was_hidden && !hidden) {
                ring.signal_pace();
            }
        }
    }
    // Called every frame: the list is made again only when it changed.
    let mut l = shared.live.lock().unwrap_or_else(|e| e.into_inner());
    if l.len() != panes.len() || l.iter().zip(panes).any(|(&was, p)| was != has_frame(p)) {
        *l = panes.iter().map(has_frame).collect();
    }
}

fn set_failed(shared: &Shared, panes: &[Pane], device_failed: bool) {
    set_failed_with_uninit(shared, panes, device_failed, false);
}

fn set_failed_with_uninit(shared: &Shared, panes: &[Pane], device_failed: bool, uninit_gpu: bool) {
    if shared.device_failed.load(Ordering::Acquire) != device_failed {
        shared.device_failed.store(device_failed, Ordering::Release);
    }
    let is_failed = |p: &Pane| {
        p.opened.is_none()
            && p.previous.is_none()
            && (p.failed.is_some()
                || (uninit_gpu && p.draw.surface.as_ref().is_some_and(|s| s.pixels.is_none() && luid_of(s.textures[0]).is_none())))
    };
    let mut f = shared.failed.lock().unwrap_or_else(|e| e.into_inner());
    if f.len() != panes.len() || f.iter().zip(panes).any(|(&was, p)| was != is_failed(p)) {
        *f = panes.iter().map(is_failed).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pane's frames as shown: new ones, one shown twice, one never shown, and the
    /// line once the time is up (the counts start again after it).
    #[test]
    fn a_panes_frames_are_counted_as_shown() {
        let t0 = std::time::Instant::now();
        let mut s = Shown::default();
        assert!(s.report(t0).is_none(), "starts the clock");
        for seq in [1, 2, 2, 4, 5] {
            s.presented(Some(seq));
        }
        s.presented(None);
        assert_eq!((s.new, s.again, s.missed, s.presents), (4, 1, 1, 6));
        assert!(s.report(t0 + std::time::Duration::from_secs(5)).is_none());
        let line = s.report(t0 + SHOWN_EVERY).unwrap();
        assert!(line.starts_with("4 new frames shown"), "{line}");
        assert!(line.contains("1 shown again") && line.contains("1 it made never shown"), "{line}");
        assert_eq!((s.new, s.again, s.missed, s.presents, s.last), (0, 0, 0, 0, Some(5)));
        s.presented(Some(2));
        assert_eq!(s.missed, 0, "back to 2 after 5: a ring set up again, nothing missed");
        s.last = Some(0xff_ffff);
        s.presented(Some(0));
        assert_eq!(s.missed, 0, "0 follows 0xffffff");
        s.presented(Some(3));
        assert_eq!(s.missed, 2);
    }

    /// D3D11_TEXTURE2D_DESC.
    #[repr(C)]
    struct TexDesc {
        width: u32,
        height: u32,
        mips: u32,
        array: u32,
        format: u32,
        samples: u32,
        quality: u32,
        usage: u32,
        bind: u32,
        cpu: u32,
        misc: u32,
    }

    fn surface_again(m: &SurfaceMsg) -> SharedSurface {
        SharedSurface::duplicate(m).expect("handles duplicated")
    }

    /// `tex`'s pixels (BGRA, w x h), through a staging copy.
    fn read(r: &Renderer, tex: usize, w: u32, h: u32) -> Vec<u32> {
        let desc = TexDesc { width: w, height: h, mips: 1, array: 1, format: 87, samples: 1, quality: 0, usage: 3, bind: 0, cpu: 0x20000, misc: 0 };
        let mut staging = 0usize;
        assert!(vcall!(r.dev, 5, fn(*const TexDesc, usize, *mut usize) -> i32, &desc, 0, &mut staging) >= 0);
        vcall!(r.ctx, 47, fn(usize, usize) -> (), staging, tex);
        let mut mapped = [0usize; 2];
        assert!(vcall!(r.ctx, 14, fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32, staging, 0, 1, 0, &mut mapped) >= 0);
        let pitch = mapped[1] & 0xffff_ffff;
        let mut out = Vec::new();
        for y in 0..h as usize {
            out.extend_from_slice(unsafe { std::slice::from_raw_parts((mapped[0] + y * pitch) as *const u32, w as usize) });
        }
        vcall!(r.ctx, 15, fn(usize, u32) -> (), staging, 0);
        release(staging);
        out
    }

    /// The whole way round on WARP, in this process: a "copy" (a device of its own) puts a
    /// frame in a shared texture and publishes it; the window's thread opens the textures
    /// on a device of its own on the same adapter, draws the frame, presents, and signals
    /// the release fence, which the copy's device sees completed.
    #[test]
    fn a_published_frame_is_drawn_and_released() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        let class = wide("STATIC");
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 128, 64, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!hwnd.is_null());

        // The copy's side: WARP, three shared textures (the first cleared red) and two fences.
        type Create = unsafe extern "system" fn(usize, u32, usize, u32, *const u32, u32, u32, *mut usize, *mut u32, *mut usize) -> i32;
        let create: Create = unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
        let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
        assert!(unsafe { create(0, 5, 0, 0x20, std::ptr::null(), 0, 7, &mut dev, &mut fl, &mut ctx) } >= 0);
        let dev5 = query(dev, &IID_ID3D11DEVICE5);
        let ctx4 = query(ctx, &IID_ID3D11DEVICECONTEXT4);
        const IID_IDXGIRESOURCE1: Guid = Guid(0x30961379, 0x4609, 0x4a41, [0x99, 0x8e, 0x54, 0xfe, 0x56, 0x7e, 0xe0, 0xc1]);
        let (w, h) = (32u32, 16u32);
        let desc = TexDesc { width: w, height: h, mips: 1, array: 1, format: 87, samples: 1, quality: 0, usage: 0, bind: 0x28, cpu: 0, misc: 0x802 };
        let mut textures = Vec::new();
        let mut handles = Vec::new();
        for _ in 0..SLOTS {
            let mut t = 0usize;
            assert!(vcall!(dev, 5, fn(*const TexDesc, usize, *mut usize) -> i32, &desc, 0, &mut t) >= 0);
            let r1 = query(t, &IID_IDXGIRESOURCE1);
            let mut hnd: HANDLE = std::ptr::null_mut();
            assert!(vcall!(r1, 13, fn(usize, u32, usize, *mut HANDLE) -> i32, 0, 0x8000_0001, 0, &mut hnd) >= 0);
            release(r1);
            textures.push(t);
            handles.push(hnd as usize as u64);
        }
        let mut rtv = 0usize;
        assert!(vcall!(dev, 9, fn(usize, usize, *mut usize) -> i32, textures[0], 0, &mut rtv) >= 0);
        vcall!(ctx, 50, fn(usize, *const f32) -> (), rtv, [1.0f32, 0.0, 0.0, 1.0].as_ptr());
        let mut fences = [0usize; 2];
        let mut fence_handles = [0u64; 2];
        for i in 0..2 {
            assert!(vcall!(dev5, 68, fn(u64, u32, *const Guid, *mut usize) -> i32, 0, 0x2, &IID_ID3D11FENCE, &mut fences[i]) >= 0);
            let mut hnd: HANDLE = std::ptr::null_mut();
            assert!(vcall!(fences[i], 7, fn(usize, u32, usize, *mut HANDLE) -> i32, 0, 0x1000_0000, 0, &mut hnd) >= 0);
            fence_handles[i] = hnd as usize as u64;
        }
        vcall!(ctx4, 147, fn(usize, u64) -> i32, fences[0], 1);
        vcall!(ctx, 111, fn() -> ());
        let ring = RingBlock::create(std::process::id()).expect("a ring block");
        ring.header().publish(1, 0, 1);

        // The session's side.
        let m = SurfaceMsg {
            pid: std::process::id(),
            generation: 1,
            textures: handles,
            content: fence_handles[0],
            release: fence_handles[1],
            width: w,
            height: h,
            format: 87,
            api: "d3d11".into(),
            color_space: 0,
            pixels: None,
            stride: 0,
        };
        let surface = Arc::new(SharedSurface::duplicate(&m).expect("handles duplicated"));
        // Test window isn't shown on an interactive desktop (and may run on an isolated
        // non-input desktop where Present returns DXGI_STATUS_OCCLUDED).
        let gpu = Gpu::start_for_test(hwnd).expect("the drawing thread");
        gpu.set(vec![PaneDraw { dest: PaneRect { x: 0, y: 0, width: 128, height: 64 }, pane: PaneRect { x: 0, y: 0, width: 128, height: 64 }, uv: FULL_UV, z: 0, rotation: 0, sharpen: true, ring: Some(ring.clone()), surface: Some(surface), input: None, accent: [0xff; 4], toast: None }]);
        let start = std::time::Instant::now();
        while !(gpu.live(0) && ring.header().presents.load(Ordering::SeqCst) > 0) {
            assert!(start.elapsed().as_secs() < 10, "drawn within 10 s");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(ring.header().reading.load(Ordering::SeqCst), 1 << 32, "it samples slot 0 of set 1");
        let released = ring.header().released[0].load(Ordering::SeqCst);
        assert!(released > 0, "slot 0's release noted");
        while vcall!(fences[1], 8, fn() -> u64) < released {
            assert!(start.elapsed().as_secs() < 10, "the copy's device sees the release");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // The copy may now write any slot but the one being sampled.
        assert_eq!(ring.header().pick(1, |v| v <= released), Some(1));

        // A new frame in slot 1 wakes the thread through the frame event.
        ring.header().publish(1, 1, 1);
        let event = unsafe { windows_sys::Win32::System::Threading::OpenEventW(0x2, 0, wide(&gpu.event_name).as_ptr()) };
        assert!(!event.is_null(), "the hooks can open the frame event");
        unsafe { SetEvent(event) };
        while ring.header().reading.load(Ordering::SeqCst) != (1 << 32 | 1) {
            assert!(start.elapsed().as_secs() < 10, "slot 1 taken");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drop(gpu);
        assert_eq!(ring.header().reading.load(Ordering::SeqCst), peerparty_protocol::frame_ring::NONE, "it lets go when it stops");

        // What it draws: the frame scaled into its pane, black around it.
        let mut r = Renderer::new(hwnd, luid_of(surface_again(&m).textures[0]).unwrap()).expect("a renderer");
        // Drawn for an SDR display, whatever this PC's is.
        r.display = Display::SDR;
        let s2 = Arc::new(surface_again(&m));
        let mut pane = Pane::default();
        pane.draw = PaneDraw { dest: PaneRect { x: 32, y: 16, width: 64, height: 32 }, pane: PaneRect { x: 32, y: 16, width: 64, height: 32 }, uv: FULL_UV, z: 0, rotation: 0, sharpen: true, ring: None, surface: Some(s2.clone()), input: None, accent: [0xff; 4], toast: None };
        pane.opened = r.open(&s2);
        assert!(pane.opened.is_some(), "the textures open on the window's device");
        let target_desc = TexDesc { width: 128, height: 64, mips: 1, array: 1, format: 87, samples: 1, quality: 0, usage: 0, bind: 0x20, cpu: 0, misc: 0 };
        let mut target = 0usize;
        assert!(vcall!(r.dev, 5, fn(*const TexDesc, usize, *mut usize) -> i32, &target_desc, 0, &mut target) >= 0);
        let mut trtv = 0usize;
        assert!(vcall!(r.dev, 9, fn(usize, usize, *mut usize) -> i32, target, 0, &mut trtv) >= 0);
        assert_eq!(r.draw(trtv, std::slice::from_mut(&mut pane), &[Some((0, 1))]), vec![(0, 0)]);
        let px = read(&r, target, 128, 64);
        assert_eq!(px[40 * 128 / 2 + 64] & 0x00ff_ffff, 0xff0000, "red inside the pane");
        assert_eq!(px[8 * 128 + 8] & 0x00ff_ffff, 0, "black outside it");
        assert_eq!(px[16 * 128 + 31] & 0x00ff_ffff, 0, "just left of it");
        assert_eq!(px[16 * 128 + 32] & 0x00ff_ffff, 0xff0000, "its top-left pixel");
        drop(pane);
        for o in [trtv, target] {
            release(o);
        }
        drop(r);
        unsafe {
            CloseHandle(event);
            DestroyWindow(hwnd);
        }
        for o in textures.into_iter().chain(fences).chain([rtv, ctx4, dev5, ctx, dev]) {
            release(o);
        }
    }

    /// PQ's inverse EOTF: nits to a code value.
    fn pq(nits: f32) -> f32 {
        let y = (nits / 10000.0).powf(0.159_301_76);
        ((0.835_937_5 + 18.851_563 * y) / (1.0 + 18.6875 * y)).powf(78.84375)
    }

    fn half(h: u16) -> f32 {
        let (s, e, m) = ((h >> 15) & 1, i32::from((h >> 10) & 0x1f), f32::from(h & 0x3ff));
        let v = match e {
            0 => m * 2f32.powi(-24),
            31 => f32::INFINITY,
            e => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
        };
        if s == 1 { -v } else { v }
    }

    /// One pixel of `tex` (an R16G16B16A16_FLOAT texture, `w x h`).
    fn read_float(r: &Renderer, tex: usize, w: u32, h: u32, x: u32, y: u32) -> [f32; 4] {
        let desc = TexDesc { width: w, height: h, mips: 1, array: 1, format: 10, samples: 1, quality: 0, usage: 3, bind: 0, cpu: 0x20000, misc: 0 };
        let mut staging = 0usize;
        assert!(vcall!(r.dev, 5, fn(*const TexDesc, usize, *mut usize) -> i32, &desc, 0, &mut staging) >= 0);
        vcall!(r.ctx, 47, fn(usize, usize) -> (), staging, tex);
        let mut mapped = [0usize; 2];
        assert!(vcall!(r.ctx, 14, fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32, staging, 0, 1, 0, &mut mapped) >= 0);
        let pitch = mapped[1] & 0xffff_ffff;
        let p = unsafe { std::slice::from_raw_parts((mapped[0] + y as usize * pitch + x as usize * 8) as *const u16, 4) };
        let out = [half(p[0]), half(p[1]), half(p[2]), half(p[3])];
        vcall!(r.ctx, 15, fn(usize, u32) -> (), staging, 0);
        release(staging);
        out
    }

    /// A "copy's" set of shared textures in `format`, each cleared to `color`, and its
    /// fences, on WARP device `dev`: what a hook reports.
    fn shared_set(dev: usize, ctx: usize, format: u32, color: [f32; 4], color_space: u32) -> (SurfaceMsg, Vec<usize>) {
        const IID_IDXGIRESOURCE1: Guid = Guid(0x30961379, 0x4609, 0x4a41, [0x99, 0x8e, 0x54, 0xfe, 0x56, 0x7e, 0xe0, 0xc1]);
        let dev5 = query(dev, &IID_ID3D11DEVICE5);
        let (w, h) = (16u32, 16u32);
        let desc = TexDesc { width: w, height: h, mips: 1, array: 1, format, samples: 1, quality: 0, usage: 0, bind: 0x28, cpu: 0, misc: 0x802 };
        let (mut objects, mut handles) = (Vec::new(), Vec::new());
        for _ in 0..SLOTS {
            let mut t = 0usize;
            assert!(vcall!(dev, 5, fn(*const TexDesc, usize, *mut usize) -> i32, &desc, 0, &mut t) >= 0, "a shared texture in format {format}");
            let mut rtv = 0usize;
            assert!(vcall!(dev, 9, fn(usize, usize, *mut usize) -> i32, t, 0, &mut rtv) >= 0);
            vcall!(ctx, 50, fn(usize, *const f32) -> (), rtv, color.as_ptr());
            release(rtv);
            let r1 = query(t, &IID_IDXGIRESOURCE1);
            let mut hnd: HANDLE = std::ptr::null_mut();
            assert!(vcall!(r1, 13, fn(usize, u32, usize, *mut HANDLE) -> i32, 0, 0x8000_0001, 0, &mut hnd) >= 0);
            release(r1);
            objects.push(t);
            handles.push(hnd as usize as u64);
        }
        let mut fence_handles = [0u64; 2];
        for fh in &mut fence_handles {
            let mut f = 0usize;
            assert!(vcall!(dev5, 68, fn(u64, u32, *const Guid, *mut usize) -> i32, 0, 0x2, &IID_ID3D11FENCE, &mut f) >= 0);
            let mut hnd: HANDLE = std::ptr::null_mut();
            assert!(vcall!(f, 7, fn(usize, u32, usize, *mut HANDLE) -> i32, 0, 0x1000_0000, 0, &mut hnd) >= 0);
            *fh = hnd as usize as u64;
            objects.push(f);
        }
        release(dev5);
        vcall!(ctx, 111, fn() -> ());
        let m = SurfaceMsg {
            pid: std::process::id(),
            generation: 1,
            textures: handles,
            content: fence_handles[0],
            release: fence_handles[1],
            width: w,
            height: h,
            format,
            api: "d3d11".into(),
            color_space,
            pixels: None,
            stride: 0,
        };
        (m, objects)
    }

    /// Pane `set` of `sets` drawn into a new 16x16 target in `format` for `display`.
    fn draw_for(r: &mut Renderer, sets: &[(SurfaceMsg, Vec<usize>)], format: u32, display: Display, set: usize) -> usize {
        r.display = display;
        r.params = None;
        let s = Arc::new(surface_again(&sets[set].0));
        let mut pane = Pane::default();
        pane.draw = PaneDraw { dest: PaneRect { x: 0, y: 0, width: 16, height: 16 }, pane: PaneRect { x: 0, y: 0, width: 16, height: 16 }, uv: FULL_UV, z: 0, rotation: 0, sharpen: false, ring: None, surface: Some(s.clone()), input: None, accent: [0xff; 4], toast: None };
        pane.opened = r.open(&s);
        assert!(pane.opened.is_some(), "set {set} opens");
        let desc = TexDesc { width: 16, height: 16, mips: 1, array: 1, format, samples: 1, quality: 0, usage: 0, bind: 0x20, cpu: 0, misc: 0 };
        let mut t = 0usize;
        assert!(vcall!(r.dev, 5, fn(*const TexDesc, usize, *mut usize) -> i32, &desc, 0, &mut t) >= 0);
        let mut rtv = 0usize;
        assert!(vcall!(r.dev, 9, fn(usize, usize, *mut usize) -> i32, t, 0, &mut rtv) >= 0);
        assert_eq!(r.draw(rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))]).len(), 1);
        release(rtv);
        t
    }

    fn near(got: f32, want: f32, what: &str) {
        assert!((got - want).abs() <= want.abs() * 0.02 + 0.005, "{what}: {got}, not {want}");
    }

    /// Each kind of frame drawn for each kind of display, on WARP: an HDR10 frame decoded
    /// from PQ to scRGB nits (its BT.2020 red going out of BT.709's gamut, kept) or
    /// tone-mapped to sRGB, an SDR frame at Windows' SDR white or as it is, and a float
    /// (scRGB) frame as it is.
    #[test]
    fn hdr10_and_sdr_frames_on_hdr_and_sdr_displays() {
        use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB};
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        let class = wide("STATIC");
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 16, 16, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        type Create = unsafe extern "system" fn(usize, u32, usize, u32, *const u32, u32, u32, *mut usize, *mut u32, *mut usize) -> i32;
        let create: Create = unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
        let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
        assert!(unsafe { create(0, 5, 0, 0x20, std::ptr::null(), 0, 7, &mut dev, &mut fl, &mut ctx) } >= 0);

        let grey100 = pq(100.0);
        let sets = [
            shared_set(dev, ctx, 24, [grey100, grey100, grey100, 1.0], COLOR_SPACE_HDR10),
            shared_set(dev, ctx, 24, [grey100, 0.0, 0.0, 1.0], COLOR_SPACE_HDR10),
            shared_set(dev, ctx, 24, [pq(203.0), pq(203.0), pq(203.0), 1.0], COLOR_SPACE_HDR10),
            shared_set(dev, ctx, 87, [0.5, 0.5, 0.5, 1.0], COLOR_SPACE_SRGB),
            shared_set(dev, ctx, 10, [2.5, 2.5, 2.5, 1.0], COLOR_SPACE_SCRGB),
        ];
        let mut r = Renderer::new(hwnd, luid_of(surface_again(&sets[0].0).textures[0]).unwrap()).expect("a renderer");
        let hdr = Display { hdr: true, sdr_white: 2.5 };

        // An HDR display (scRGB, 1.0 = 80 nits).
        let t = draw_for(&mut r, &sets, 10, hdr, 0);
        let p = read_float(&r, t, 16, 16, 8, 8);
        for c in &p[..3] {
            near(*c, 100.0 / 80.0, "100-nit grey");
        }
        release(t);
        let t = draw_for(&mut r, &sets, 10, hdr, 1);
        let p = read_float(&r, t, 16, 16, 8, 8);
        near(p[0], 1.660_491 * 100.0 / 80.0, "BT.2020 red's red");
        near(p[1], -0.124_55 * 100.0 / 80.0, "BT.2020 red's green, out of gamut");
        release(t);
        let t = draw_for(&mut r, &sets, 10, hdr, 3);
        near(read_float(&r, t, 16, 16, 8, 8)[1], 0.215_86 * 2.5, "SDR grey at SDR white");
        release(t);
        let t = draw_for(&mut r, &sets, 10, hdr, 4);
        near(read_float(&r, t, 16, 16, 8, 8)[2], 2.5, "scRGB as it is");
        release(t);

        // An SDR display (sRGB-encoded BGRA).
        let px = |r: &Renderer, t: usize| read(r, t, 16, 16)[8 * 16 + 8];
        let t = draw_for(&mut r, &sets, 87, Display::SDR, 2);
        let g = (px(&r, t) >> 8) & 0xff;
        assert!((242..=245).contains(&g), "203-nit grey rolled off just under white: {g}");
        release(t);
        let t = draw_for(&mut r, &sets, 87, Display::SDR, 3);
        assert_eq!(px(&r, t) & 0x00ff_ffff, 0x80_8080, "SDR as it is");
        release(t);
        let t = draw_for(&mut r, &sets, 87, Display::SDR, 0);
        let g = (px(&r, t) >> 8) & 0xff;
        assert!((183..=189).contains(&g), "100-nit grey, under the knee: {g}");
        release(t);

        drop(r);
        for (_, objects) in sets {
            for o in objects {
                release(o);
            }
        }
        release(ctx);
        release(dev);
        unsafe { DestroyWindow(hwnd) };
    }

    /// Frames as pixels (`PEERPARTY_COMPOSITOR=pixels`, a Linux session's way): a pixel
    /// file as a hook writes one, its slot uploaded into the pane's texture and drawn, on
    /// the first adapter's device.
    #[test]
    fn a_pixel_file_pane_is_uploaded_and_drawn() {
        use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        let dir = std::env::temp_dir().join(format!("peerparty-gpu-pixels-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (16u32, 16u32);
        let stride = w * 4;
        let mut bytes = vec![0u8; pixels_size(stride, h).unwrap()];
        let s1 = slot_bytes(stride, h).unwrap();
        for px in bytes[s1..s1 + (stride * h) as usize].chunks_mut(4) {
            px.copy_from_slice(&[0, 0, 0xff, 0xff]); // BGRA red
        }
        let path = dir.join("pixels-7-1");
        std::fs::write(&path, &bytes).unwrap();
        let m = SurfaceMsg {
            pid: 7,
            generation: 1,
            textures: Vec::new(),
            content: 0,
            release: 0,
            width: w,
            height: h,
            format: 87,
            api: "vulkan".into(),
            color_space: 0,
            pixels: Some(path.to_string_lossy().into_owned()),
            stride,
        };
        let s = Arc::new(SharedSurface::duplicate(&m).expect("the pixel file maps"));
        let class = wide("STATIC");
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 16, 16, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        let mut r = Renderer::new(hwnd, default_luid().expect("an adapter")).expect("a renderer");
        r.display = Display::SDR;
        let mut pane = Pane::default();
        pane.draw = PaneDraw { dest: PaneRect { x: 0, y: 0, width: 16, height: 16 }, pane: PaneRect { x: 0, y: 0, width: 16, height: 16 }, uv: FULL_UV, z: 0, rotation: 0, sharpen: false, ring: None, surface: Some(s.clone()), input: None, accent: [0xff; 4], toast: None };
        pane.opened = r.open(&s);
        let o = pane.opened.as_mut().expect("its texture");
        assert!(o.pixels);
        r.upload(o, 1, 5);
        assert_eq!(o.uploaded, Some((1, 5)));
        let desc = TexDesc { width: 16, height: 16, mips: 1, array: 1, format: 87, samples: 1, quality: 0, usage: 0, bind: 0x20, cpu: 0, misc: 0 };
        let mut t = 0usize;
        assert!(vcall!(r.dev, 5, fn(*const TexDesc, usize, *mut usize) -> i32, &desc, 0, &mut t) >= 0);
        let mut rtv = 0usize;
        assert!(vcall!(r.dev, 9, fn(usize, usize, *mut usize) -> i32, t, 0, &mut rtv) >= 0);
        // Simulate an injected OSD (such as RTSS) leaving scissor + cull + zero write mask
        // dirty on the D3D11 context before `draw`: `draw` must rebind its own state.
        let mut bad_blend_desc = [0u32; 2 + 8 * 8];
        bad_blend_desc[9] = 0; // RenderTargetWriteMask = 0 (blocks all writes)
        let bad_raster_desc: [u32; 10] = [3, 3, 0, 0, 0, 0, 1, 1, 0, 0]; // CULL_BACK + ScissorEnable = TRUE
        let (mut bad_blend, mut bad_raster) = (0usize, 0usize);
        assert!(vcall!(r.dev, 20, fn(*const u32, *mut usize) -> i32, bad_blend_desc.as_ptr(), &mut bad_blend) >= 0);
        assert!(vcall!(r.dev, 22, fn(*const u32, *mut usize) -> i32, bad_raster_desc.as_ptr(), &mut bad_raster) >= 0);
        let empty_scissor = [0i32; 4];
        vcall!(r.ctx, 35, fn(usize, *const f32, u32) -> (), bad_blend, [0f32; 4].as_ptr(), 0);
        vcall!(r.ctx, 43, fn(usize) -> (), bad_raster);
        vcall!(r.ctx, 45, fn(u32, *const [i32; 4]) -> (), 1, &empty_scissor);

        assert_eq!(r.draw(rtv, std::slice::from_mut(&mut pane), &[Some((1, 0))]), vec![(0, 1)]);
        assert_eq!(read(&r, t, 16, 16)[8 * 16 + 8] & 0x00ff_ffff, 0xff0000, "red from slot 1 even after dirty D3D11 state");
        release(bad_raster);
        release(bad_blend);
        release(rtv);
        release(t);
        drop(pane);
        drop(r);
        drop(s);
        unsafe { DestroyWindow(hwnd) };
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inputs_follow_colour_space_and_format() {

        assert_eq!(input_of(24, 12), 2);
        assert_eq!(input_of(24, 0), 0);
        assert_eq!(input_of(10, 0), 1, "float frames are linear light");
        assert_eq!(input_of(87, 10), 1);
        assert_eq!(input_of(87, 0), 0);
        assert_eq!(Display::SDR.swap_format(), (87, 0));
        assert_eq!(Display { hdr: true, sdr_white: 3.0 }.swap_format(), (10, 10));
        // CAS sharpening activates only when enabled AND upscaling.
        let p_up = Display::SDR.params(0, FULL_UV, (640, 360), PaneRect { x: 0, y: 0, width: 960, height: 540 }, true, 0);
        assert!(p_up.sharpen > 0.0);
        let p_off = Display::SDR.params(0, FULL_UV, (640, 360), PaneRect { x: 0, y: 0, width: 960, height: 540 }, false, 0);
        assert_eq!(p_off.sharpen, 0.0);
        let p_native = Display::SDR.params(0, FULL_UV, (960, 540), PaneRect { x: 0, y: 0, width: 960, height: 540 }, true, 0);
        assert_eq!(p_native.sharpen, 0.0, "1:1 native pane skips CAS");
    }

    /// Upscaling a low-res high-contrast pattern with CAS ON sharpens mid-edge contrast
    /// relative to plain bilinear (CAS OFF) while staying strictly bounded in [min, max].
    #[test]
    fn cas_upscaling_sharpens_edges_and_can_be_disabled() {
        use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        let dir = std::env::temp_dir().join(format!("peerparty-gpu-cas-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (sw, sh) = (8u32, 8u32);
        let stride = sw * 4;
        let mut bytes = vec![0u8; pixels_size(stride, sh).unwrap()];
        let s0 = slot_bytes(stride, sh).unwrap();
        let _ = s0;
        // Left half dark grey (40), right half light grey (215): bilinear blends across the
        // middle columns when scaled 4x to 32x32, while CAS steepens that edge cleanly.
        for y in 0..sh {
            for x in 0..sw {
                let v = if x < sw / 2 { 40u8 } else { 215u8 };
                let off = (y * stride + x * 4) as usize;
                bytes[off..off + 4].copy_from_slice(&[v, v, v, 0xff]);
            }
        }
        let path = dir.join("pixels-cas-1");
        std::fs::write(&path, &bytes).unwrap();
        let m = SurfaceMsg {
            pid: 1,
            generation: 1,
            textures: Vec::new(),
            content: 0,
            release: 0,
            width: sw,
            height: sh,
            format: 87,
            api: "d3d11".into(),
            color_space: 0,
            pixels: Some(path.to_string_lossy().into_owned()),
            stride,
        };
        let s = Arc::new(SharedSurface::duplicate(&m).expect("pixel file maps"));
        let class = wide("STATIC");
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 32, 32, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        let mut r = Renderer::new(hwnd, default_luid().expect("adapter")).expect("renderer");
        r.display = Display::SDR;
        let desc = TexDesc { width: 32, height: 32, mips: 1, array: 1, format: 87, samples: 1, quality: 0, usage: 0, bind: 0x20, cpu: 0, misc: 0 };
        let mut target = 0usize;
        assert!(vcall!(r.dev, 5, fn(*const TexDesc, usize, *mut usize) -> i32, &desc, 0, &mut target) >= 0);
        let mut rtv = 0usize;
        assert!(vcall!(r.dev, 9, fn(usize, usize, *mut usize) -> i32, target, 0, &mut rtv) >= 0);

        let mut pane = Pane::default();
        pane.opened = r.open(&s);
        r.upload(pane.opened.as_mut().unwrap(), 0, 1);

        // Draw with CAS OFF (plain bilinear).
        pane.draw = PaneDraw { dest: PaneRect { x: 0, y: 0, width: 32, height: 32 }, pane: PaneRect { x: 0, y: 0, width: 32, height: 32 }, uv: FULL_UV, z: 0, rotation: 0, sharpen: false, ring: None, surface: Some(s.clone()), input: None, accent: [0xff; 4], toast: None };
        r.draw(rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))]);
        let plain = read(&r, target, 32, 32);

        // Draw with CAS ON.
        pane.draw.sharpen = true;
        r.draw(rtv, std::slice::from_mut(&mut pane), &[Some((0, 0))]);
        let sharp = read(&r, target, 32, 32);

        // Check mid-row pixels across the vertical edge: every pixel stays bounded in [40, 215],
        // and the transition pixels just left/right of the seam become sharper (higher contrast).
        let row = 16 * 32;
        for x in 0..32 {
            let v = sharp[row + x] & 0xff;
            assert!((40..=215).contains(&v), "no ringing/overshoot at x={x}: {v}");
        }
        let plain_diff = (plain[row + 16] & 0xff) as i32 - (plain[row + 15] & 0xff) as i32;
        let sharp_diff = (sharp[row + 16] & 0xff) as i32 - (sharp[row + 15] & 0xff) as i32;
        assert!(sharp_diff > plain_diff, "CAS increased edge contrast ({sharp_diff} vs {plain_diff})");

        release(rtv);
        release(target);
        drop(pane);
        drop(r);
        drop(s);
        unsafe { DestroyWindow(hwnd) };
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn want_composition_stays_on_dcomp_for_vsync_and_hdr() {
        assert!(want_composition(true, 0, true, false), "transparency needs DirectComposition");
        assert!(want_composition(false, 1, true, false), "VSync on stays on DirectComposition");
        assert!(want_composition(false, 2, true, false), "half-rate VSync stays on DirectComposition");
        assert!(want_composition(false, 0, false, false), "no tearing support stays on DirectComposition");
        assert!(want_composition(false, 0, true, true), "HDR scRGB stays on DirectComposition");
        assert!(!want_composition(false, 0, true, false), "unsynced SDR with tearing uses HWND flip");
    }

    /// An unsignalled content fence (an in-flight GPU copy or a stalled/dying copy) must
    /// never block the compositor CPU thread or unpin the previously completed slot:
    /// `any_fresh` and `take_frames` return immediately, arm the frame event via
    /// `SetEventOnCompletion`, and take the new slot as soon as the fence completes.
    #[test]
    fn unready_content_fence_falls_back_to_previous_slot_without_stalling() {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        let class = wide("STATIC");
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 32, 32, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        type Create = unsafe extern "system" fn(usize, u32, usize, u32, *const u32, u32, u32, *mut usize, *mut u32, *mut usize) -> i32;
        let create: Create = unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice").unwrap()) };
        let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
        assert!(unsafe { create(0, 5, 0, 0x20, std::ptr::null(), 0, 7, &mut dev, &mut fl, &mut ctx) } >= 0);
        let ctx4 = query(ctx, &IID_ID3D11DEVICECONTEXT4);
        let (m, objects) = shared_set(dev, ctx, 87, [0.0, 1.0, 0.0, 1.0], 0);
        let content_fence = objects[SLOTS];

        let surface = Arc::new(surface_again(&m));
        let ring = RingBlock::create(std::process::id()).expect("ring block");
        let frames = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!frames.is_null());
        let mut r = Renderer::new(hwnd, luid_of(surface.textures[0]).unwrap()).expect("renderer");
        let mut pane = Pane::default();
        pane.draw = PaneDraw { dest: PaneRect { x: 0, y: 0, width: 32, height: 32 }, pane: PaneRect { x: 0, y: 0, width: 32, height: 32 }, uv: FULL_UV, z: 0, rotation: 0, sharpen: false, ring: Some(ring.clone()), surface: Some(surface.clone()), input: None, accent: [0xff; 4], toast: None };
        pane.opened = r.open(&surface);
        assert!(pane.opened.is_some());

        // Frame 1 in slot 0: signal content fence to 1 and wait for completion via `frames`.
        ring.header().publish(1, 0, 1);
        vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 1);
        vcall!(ctx, 111, fn() -> ());
        if !any_fresh(std::slice::from_mut(&mut pane), frames) {
            assert_eq!(unsafe { WaitForSingleObject(frames, 1000) }, WAIT_OBJECT_0);
        }
        assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
        let mut dirty = false;
        let (fresh, take, taken) = take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
        assert!(fresh);
        assert_eq!(take, vec![Some((0, 0))], "CPU-verified frame passes ready=0 (no GPU wait)");
        assert_eq!(taken, vec![true]);
        assert_eq!(ring.header().reading.load(Ordering::SeqCst), 1 << 32, "reading pinned on slot 0");

        // Frame 2 in slot 1 (ready=2) AND Frame 3 in slot 2 (ready=3), both unready ->
        // returns immediately (zero CPU timer-tick stall), reports not fresh, arms `frames`
        // for the earliest pending fence (2), and keeps slot 0 pinned.
        ring.header().publish(1, 1, 2);
        ring.header().publish(1, 2, 3);
        let t0 = std::time::Instant::now();
        assert!(!any_fresh(std::slice::from_mut(&mut pane), frames), "unready fences do not trigger a stale present");
        let (fresh, take, taken) = take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
        assert!(t0.elapsed() < std::time::Duration::from_millis(50), "non-blocking fence check");
        assert!(!fresh);
        assert_eq!(take, vec![Some((0, 0))], "redraws previously completed slot 0");
        assert_eq!(taken, vec![true], "still releases redrawn active-generation slot 0");
        assert_eq!(ring.header().reading.load(Ordering::SeqCst), 1 << 32, "reading still protects slot 0");

        // Once the producer signals content fence to 2 (while Frame 3 in slot 2 is STILL
        // in flight!), `frames` wakes immediately and completed slot 1 is taken without
        // being starved by pipelined slot 2.
        vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 2);
        vcall!(ctx, 111, fn() -> ());
        assert_eq!(unsafe { WaitForSingleObject(frames, 1000) }, WAIT_OBJECT_0, "SetEventOnCompletion must wake frames");
        assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
        let (fresh, take, taken) = take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
        assert!(fresh);
        assert_eq!(take, vec![Some((1, 0))]);
        assert_eq!(taken, vec![true]);
        assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 1);

        // Now Frame 3 completes -> `frames` wakes and slot 2 is taken.
        vcall!(ctx4, 147, fn(usize, u64) -> i32, content_fence, 3);
        vcall!(ctx, 111, fn() -> ());
        assert_eq!(unsafe { WaitForSingleObject(frames, 1000) }, WAIT_OBJECT_0, "SetEventOnCompletion must wake frames for pipelined slot 2");
        assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
        let (fresh, take, taken) = take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
        assert!(fresh);
        assert_eq!(take, vec![Some((2, 0))]);
        assert_eq!(taken, vec![true]);
        assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 2);
        if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
            assert_ne!(r.dcomp_dev, 0, "DirectComposition device bound when dcomp.dll is present");
            assert_ne!(r.dcomp_target, 0);
            assert_ne!(r.dcomp_visual, 0);
        }

        drop(pane);
        drop(r);
        drop(surface);
        unsafe { CloseHandle(frames) };
        for o in objects {
            release(o);
        }
        release(ctx4);
        release(ctx);
        release(dev);
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn present_args_only_allow_tearing_when_unsynced_on_hwnd_flip() {
        assert_eq!(present_args(0, false, true), (0, DXGI_PRESENT_ALLOW_TEARING));
        assert_eq!(present_args(0, false, false), (0, 0));
        assert_eq!(present_args(0, true, true), (0, 0), "DirectComposition cannot use ALLOW_TEARING");
        assert_eq!(present_args(1, false, true), (1, 0), "sync_interval > 0 forbids ALLOW_TEARING");
        assert_eq!(present_args(2, false, true), (2, 0));
        assert_eq!(present_args(9, false, true), (4, 0), "clamped to DXGI max sync interval 4");
    }

    /// Switching the live swap chain from DirectComposition to an opaque HWND flip-model
    /// swap chain (Independent Flip / tearing-capable) and back succeeds on the same HWND
    /// without recreating the D3D11 device.
    #[test]
    fn swap_chain_switches_between_dcomp_and_hwnd_flip_cleanly() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        let class = wide("STATIC");
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 64, 64, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!hwnd.is_null());
        let mut r = Renderer::new_with_mode(hwnd, default_luid().expect("an adapter"), true).expect("renderer");
        let orig_dev = r.dev;
        if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
            assert!(r.composition, "starts in DirectComposition mode");
            assert_ne!(r.dcomp_dev, 0);
        }
        // Switch to opaque HWND flip-model swap chain.
        assert!(r.switch_swap_chain(false), "switching to HWND flip-model swap chain must succeed");
        assert!(!r.composition);
        assert_eq!(r.dcomp_dev, 0);
        assert_eq!(r.dev, orig_dev, "D3D11 device stays alive across swap chain switch");
        assert!(r.target(None).is_some(), "backbuffer RTV ready on HWND flip swap chain");
        let (interval, flags) = present_args(0, r.composition, r.allow_tearing);
        let hr = vcall!(r.swap, 8, fn(u32, u32) -> i32, interval, flags);
        assert!(hr >= 0, "Present({interval}, {flags:#x}) on HWND flip swap chain failed: {hr:#x}");

        // Switch back to DirectComposition (e.g. if a player exits and a GDI label shows).
        if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
            assert!(r.switch_swap_chain(true), "switching back to DirectComposition must succeed");
            assert!(r.composition);
            assert_ne!(r.dcomp_dev, 0);
            assert_eq!(r.dev, orig_dev);
            assert!(r.target(None).is_some(), "backbuffer RTV ready on DirectComposition swap chain");
            // DirectComposition swap chain can pre-resize larger than the 64x64 HWND.
            assert!(r.target(Some((128, 96))).is_some(), "DirectComposition target_size_override resizes independently of HWND");
            assert_eq!(r.size, (128, 96));
            let hr = vcall!(r.swap, 8, fn(u32, u32) -> i32, 1, 0);
            assert!(hr >= 0, "Present(1, 0) on DirectComposition failed: {hr:#x}");
        }
        drop(r);
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn stage_transform_maps_rects_and_params_encodes_rotation() {
        let st = StageTransform { source_size: (1920, 1080), dest_rect: [96.0, 108.0, 960.0, 540.0] };
        let mapped = st.map_rect(PaneRect { x: 960, y: 0, width: 960, height: 1080 });
        assert_eq!(mapped, PaneRect { x: 576, y: 108, width: 480, height: 540 });
        // 90° CW swaps effective width/height when evaluating CAS upscaling.
        let p = Display::SDR.params(0, FULL_UV, (1080, 960), PaneRect { x: 0, y: 0, width: 960, height: 1080 }, true, 1);
        assert_eq!(p.rotation, 1);
        assert_eq!(p.sharpen, 0.0, "1080x960 rotated 90° into 960x1080 is 1:1, not upscaled");
        let p_up = Display::SDR.params(0, FULL_UV, (540, 480), PaneRect { x: 0, y: 0, width: 960, height: 1080 }, true, 1);
        assert!(p_up.sharpen > 0.0, "half-res rotated pane should trigger CAS sharpening");
    }

    #[test]
    fn set_failed_tracks_per_pane_and_device_failure_states() {
        let shared = Shared {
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
            hold_frame: AtomicBool::new(false),
            quit: AtomicBool::new(false),
        };
        let dummy = Arc::new(SharedSurface {
            generation: 1,
            pid: 1,
            textures: [std::ptr::null_mut(); SLOTS],
            content: std::ptr::null_mut(),
            release: std::ptr::null_mut(),
            format: 87,
            color_space: 0,
            size: (64, 64),
            pixels: None,
        });
        let mut panes = vec![Pane::default(), Pane::default()];
        set_failed(&shared, &panes, false);
        assert!(!shared.device_failed.load(Ordering::Acquire));
        assert_eq!(*shared.failed.lock().unwrap(), vec![false, false]);

        panes[1].failed = Some(dummy);
        set_failed(&shared, &panes, false);
        assert_eq!(*shared.failed.lock().unwrap(), vec![false, true]);

        set_failed(&shared, &panes, true);
        assert!(shared.device_failed.load(Ordering::Acquire));
        assert_eq!(*shared.failed.lock().unwrap(), vec![false, true]);

        reset_gpu(&mut panes);
        set_failed(&shared, &panes, false);
        assert!(!shared.device_failed.load(Ordering::Acquire));
        assert_eq!(*shared.failed.lock().unwrap(), vec![false, false]);
    }

    #[test]
    fn target_size_override_packs_and_applies_only_to_composition() {
        assert_eq!(pack_size_override(None), 0);
        assert_eq!(pack_size_override(Some((0, 1440))), 0);
        assert_eq!(pack_size_override(Some((3440, 0))), 0);
        assert_eq!(unpack_size_override(0), None);
        let packed = pack_size_override(Some((3440, 1440)));
        assert_eq!(unpack_size_override(packed), Some((3440, 1440)));

        assert_eq!(resolve_target_size(true, (1280, 720), Some((3440, 1440))), (3440, 1440));
        assert_eq!(resolve_target_size(true, (1280, 720), None), (1280, 720));
        assert_eq!(resolve_target_size(true, (1280, 720), Some((0, 1440))), (1280, 720));
        assert_eq!(resolve_target_size(false, (1280, 720), Some((3440, 1440))), (1280, 720));
    }
}

