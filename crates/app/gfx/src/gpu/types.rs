//! Leaf GPU compositor shared types, synchronization state, and Win32 utility helpers.
//!
//! Extracted from `gpu/mod.rs` so `display`, `pane`, `draw`, `renderer`, and `render_loop`
//! import downward from `types` without creating back-edges to `gpu/mod.rs`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

use peerparty_base::sync::Mutex;
pub(super) use peerparty_base::wide_str as wide;
pub use peerparty_input::wake::WakeHandle;
use peerparty_protocol::frame_ring::SLOTS;
use peerparty_protocol::ipc::SurfaceMsg;
use peerparty_protocol::session::PaneRect;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

pub use crate::geometry::StageTransform;
pub use crate::ring::RingBlock;

/// Resolves a function pointer from a DLL in System32. Each DLL is loaded once and kept
/// resident (the display is probed every second; loading repeatedly leaked references).
pub(super) fn system_proc(dll: &str, name: &std::ffi::CStr) -> Option<usize> {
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

/// A random suffix for kernel object names nothing should guess.
pub(super) fn token() -> String {
    peerparty_base::hex(&peerparty_base::random_array::<8>())
}

/// One generation of a copy's textures and fences, duplicated into this process; or of
/// its frames as pixels (`PEERPARTY_COMPOSITOR=pixels`, `ring::pixel_frames`), which the
/// window uploads itself.
pub struct SharedSurface {
    /// Monotonic surface generation counter from the copy's capture hook.
    pub generation: u32,
    /// The copy's process (its log takes the pane's frame counts).
    pub pid: u32,
    pub(super) textures: [HANDLE; SLOTS],
    pub(super) content: HANDLE,
    pub(super) release: HANDLE,
    /// DXGI pixel format of the shared textures or pixel frames.
    pub format: u32,
    /// DXGI color space identifier for the frames.
    pub color_space: u32,
    /// The frames' width and height: what the pane is fitted to.
    pub size: (u32, u32),
    pub(super) pixels: Option<crate::ring::PixelFrames>,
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
    pub fn pixel_frames(&self) -> Option<&crate::ring::PixelFrames> {
        self.pixels.as_ref()
    }

    /// The handles of a `surface`, duplicated out of the copy's process `pid`.
    pub fn duplicate(m: &SurfaceMsg) -> Option<SharedSurface> {
        use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE,
        };
        if m.pixels.is_some() {
            let p = crate::ring::PixelFrames::open(m)?;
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
pub(super) struct UiLayers {
    pub(super) rev: u64,
    pub(super) underlay: Option<Arc<crate::gpu_egui::EguiLayer>>,
    pub(super) underlay_deltas: Vec<egui::TexturesDelta>,
    pub(super) evict_underlay: bool,
    pub(super) overlay: Option<Arc<crate::gpu_egui::EguiLayer>>,
    pub(super) overlay_deltas: Vec<egui::TexturesDelta>,
    pub(super) evict_overlay: bool,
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

pub(super) struct Shared {
    /// The panes wanted, and a count of changes.
    pub(super) want: Mutex<(u64, Vec<PaneDraw>)>,
    /// Which panes the thread draws.
    pub(super) live: Mutex<Vec<bool>>,
    /// Which panes failed to open their shared surface on this GPU device.
    pub(super) failed: Mutex<Vec<bool>>,
    /// Whether the GPU device itself failed to initialize for the copies' adapter.
    pub(super) device_failed: AtomicBool,
    /// GPU `egui` UI layers: Layer 0 (underlay / shell) and Layer 2 (overlay / Layout Studio).
    pub(super) ui: Mutex<UiLayers>,
    /// Optional GPU stage zoom transform (zoom-out shell frame without resizing games).
    pub(super) stage: Mutex<(u64, Option<StageTransform>)>,
    /// DXGI `Present` sync interval (`0` = unsynced / tearing when supported, `1` = full
    /// refresh, `2` = 1/2, `3` = 1/3).
    pub(super) sync_interval: AtomicU32,
    /// Whether DirectComposition transparency is needed so GDI pane labels or fallback
    /// DWM thumbnails underneath the swap chain remain visible. False switches to an
    /// opaque HWND flip-model swap chain for Independent Flip and tearing support.
    pub(super) need_transparency: AtomicBool,
    /// Whether ANY monitor in the session currently has a visible pane (used so zooming a
    /// pane on Monitor 1 still marks Monitor 2's hidden panes `FLAG_HIDDEN`).
    pub(super) session_any_visible: AtomicBool,
    /// Monotonic counter incremented after each successful DXGI `Present()`.
    pub(super) presented_rev: AtomicU64,
    /// Packed `(width << 32) | height` of the swap chain at the latest `Present()`.
    pub(super) presented_size: AtomicU64,
    /// Optional packed `(width << 32) | height` render-size override (`0` = none) used to
    /// pre-render and commit a DirectComposition swap chain at its target fullscreen size
    /// before `SetWindowPos` grows the HWND.
    pub(super) target_size_override: AtomicU64,
    /// True while the render thread is actively presenting through DirectComposition
    /// (`r.composition && r.dcomp_dev != 0`).
    pub(super) composition_active: AtomicBool,
    /// Monotonic counter incremented whenever `live`, `failed`, or `device_failed` changes.
    pub(super) state_rev: AtomicU64,
    /// When true (during `reset_for_idle`), hold the last presented frame instead of
    /// clearing to black when `panes.is_empty() && !has_ui`.
    pub(super) hold_frame: AtomicBool,
    /// One-shot hint to present the next DirectComposition frame with `sync_interval = 0`
    /// (`Present(0, 0)` + `Commit()`) so a VSync-aligned fullscreen morph commits the new
    /// surface and `SetWindowPos` within the same DWM composition frame.
    pub(super) instant_present: AtomicBool,
    pub(super) quit: AtomicBool,
}

pub(super) struct Handle(pub(super) HANDLE);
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
