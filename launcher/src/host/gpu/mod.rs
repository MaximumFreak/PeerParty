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


/// Calls method `slot` of COM object `obj` (stdcall, `this` first).
macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)* $(,)?) => {{
        let obj = $obj as usize;
        let vt = unsafe { *(obj as *const *const usize) };
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*vt.add($slot)) };
        unsafe { f(obj $(, $arg)*) }
    }};
}

mod display;
mod draw;
mod render_loop;
mod renderer;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_protocol::ipc::SurfaceMsg;
use peerparty_protocol::session::PaneRect;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use render_loop::{pack_size_override, run};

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
    /// One-shot hint to present the next DirectComposition frame with `sync_interval = 0`
    /// (`Present(0, 0)` + `Commit()`) so a VSync-aligned fullscreen morph commits the new
    /// surface and `SetWindowPos` within the same DWM composition frame.
    instant_present: AtomicBool,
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
            instant_present: AtomicBool::new(false),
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

    /// Atomically installs a DirectComposition `target_size_override` together with a new
    /// Layer 0 (underlay) frame, clears `hold_frame`, and wakes the render thread once so
    /// `ResizeBuffers` never races ahead to present a stale Library frame at the new size.
    pub fn set_underlay_with_size_override(
        &self,
        layer: Option<super::gpu_egui::EguiLayer>,
        delta: eframe::egui::TexturesDelta,
        size_override: Option<(u32, u32)>,
    ) {
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.underlay = layer;
        if !delta.is_empty() {
            ui.underlay_deltas.push(delta);
        }
        ui.rev = ui.rev.wrapping_add(1);
        self.shared.target_size_override.store(pack_size_override(size_override), Ordering::Release);
        self.shared.instant_present.store(true, Ordering::Release);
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
    #[allow(dead_code)]
    pub fn wait_for_present(&self, after: u64, timeout: std::time::Duration) {
        let start = std::time::Instant::now();
        let deadline = start + timeout;
        while self.shared.presented_rev.load(Ordering::Acquire) <= after && std::time::Instant::now() < deadline {
            // Yield briefly during the first 4 ms so a VSync-aligned instant Present wakes
            // in sub-millisecond time instead of burning a full 15.6 ms OS timer tick.
            if start.elapsed() < std::time::Duration::from_millis(4) {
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
    pub fn wait_for_present_size(&self, hwnd: HWND, after: u64, size: (u32, u32), timeout: std::time::Duration) {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, MSG, PM_NOREMOVE, PeekMessageW};
        let want = if size.0 > 0 && size.1 > 0 { ((size.0 as u64) << 32) | (size.1 as u64) } else { 0 };
        let start = std::time::Instant::now();
        let deadline = start + timeout;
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
            // Yield briefly during the first 4 ms so a VSync-aligned instant Present wakes
            // in sub-millisecond time instead of burning a full 15.6 ms OS timer tick.
            if start.elapsed() < std::time::Duration::from_millis(4) {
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

