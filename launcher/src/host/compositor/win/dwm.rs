use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, RECT, SIZE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::BOOL;

use super::maintain::restore_dialog_focus;
use super::{GAME_CHROME, HostWindow, Shown, is_peer_compositor, notify_active};
use crate::host::compositor::{
    MonitorBounds, PaneFit, PaneRect, compute_fit_rotated_aspect, effective_source_size,
};
use crate::host::gpu::{FULL_UV, PaneDraw, RingBlock, SharedSurface};
use peerparty_protocol::session::VirtualAspect;

pub(super) type Thumbnail = isize;

/// `DWM_THUMBNAIL_PROPERTIES` (`dwmapi.h` wraps all structs in `#include <pshpack1.h>`).
#[repr(C, packed(1))]
pub(super) struct ThumbnailProperties {
    flags: u32,
    destination: RECT,
    source: RECT,
    pub(super) opacity: u8,
    pub(super) visible: BOOL,
    pub(super) client_area_only: BOOL,
}

const DWM_TNP_RECTDESTINATION: u32 = 0x1;
const DWM_TNP_OPACITY: u32 = 0x4;
const DWM_TNP_VISIBLE: u32 = 0x8;
const DWM_TNP_SOURCECLIENTAREAONLY: u32 = 0x10;

/// dwmapi.dll's thumbnail calls, from System32 only (see `only_system_dlls` in
/// main.rs): looked up when the first window is made.
pub(super) struct Dwm {
    pub(super) register: unsafe extern "system" fn(HWND, HWND, *mut Thumbnail) -> i32,
    pub(super) unregister: unsafe extern "system" fn(Thumbnail) -> i32,
    pub(super) update: unsafe extern "system" fn(Thumbnail, *const ThumbnailProperties) -> i32,
    pub(super) query_size: Option<unsafe extern "system" fn(Thumbnail, *mut SIZE) -> i32>,
}

pub(super) fn dwm() -> Option<&'static Dwm> {
    static DWM: OnceLock<Option<Dwm>> = OnceLock::new();
    DWM.get_or_init(|| {
        let name: Vec<u16> = "dwmapi.dll".encode_utf16().chain(Some(0)).collect();
        let m = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if m.is_null() {
            return None;
        }
        let get = |f: &std::ffi::CStr| unsafe { GetProcAddress(m, f.as_ptr().cast()) };
        let (r, u, p) = (
            get(c"DwmRegisterThumbnail")?,
            get(c"DwmUnregisterThumbnail")?,
            get(c"DwmUpdateThumbnailProperties")?,
        );
        let q = get(c"DwmQueryThumbnailSourceSize");
        // SAFETY: dwmapi's exports have these signatures (dwmapi.h).
        unsafe {
            Some(Dwm {
                register: std::mem::transmute(r),
                unregister: std::mem::transmute(u),
                update: std::mem::transmute(p),
                query_size: q.map(|f| std::mem::transmute(f)),
            })
        }
    })
    .as_ref()
}

/// Where a dialog box of `size` goes in `pane` (client coordinates): centred, or at
/// the pane's top left when it's bigger than the pane.
pub(in super::super) fn dialog_spot(pane: PaneRect, size: (i32, i32)) -> (i32, i32) {
    let free = |room: u32, n: i32| ((room as i32).saturating_sub(n) / 2).max(0);
    (
        pane.x + free(pane.width, size.0),
        pane.y + free(pane.height, size.1),
    )
}

/// What a pane has to show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in super::super) enum PaneState {
    /// Its game's window or frames.
    Game,
    /// Its copy ended.
    Closed,
    /// Its copy started, with no window or frames yet.
    Starting,
    /// A staggered start hasn't started its copy yet.
    Waiting,
}

/// Each pane's label: a copy that ended says so; one with nothing to show yet (no
/// window, no frames) is starting, and one not started yet is starting soon. A pane
/// hidden (another one zoomed) has none.
pub(in super::super) fn pane_labels(
    panes: &[(PaneRect, PaneState)],
) -> Vec<(usize, PaneRect, String)> {
    panes
        .iter()
        .enumerate()
        .filter(|(_, (p, _))| p.width > 0 && p.height > 0)
        .filter_map(|(i, &(p, state))| {
            let n = i + 1;
            let text = match state {
                PaneState::Game => return None,
                PaneState::Closed => crate::t!("overlay.pane_closed", n = n),
                PaneState::Starting => crate::t!("overlay.pane_starting", n = n),
                PaneState::Waiting => crate::t!("overlay.pane_waiting", n = n),
            };
            Some((i, p, text))
        })
        .collect()
}

pub(super) fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut r) } == 0 {
        return (0, 0);
    }
    (
        (r.right - r.left).max(0) as u32,
        (r.bottom - r.top).max(0) as u32,
    )
}

fn dwm_source_size(dwm: &Dwm, thumbnail: Thumbnail) -> (u32, u32) {
    let Some(query) = dwm.query_size else {
        return (0, 0);
    };
    let mut sz = SIZE { cx: 0, cy: 0 };
    if unsafe { query(thumbnail, &mut sz) } >= 0 {
        (sz.cx.max(0) as u32, sz.cy.max(0) as u32)
    } else {
        (0, 0)
    }
}

/// True if `candidate` sits above `anchor` in the Win32 Z-order.
pub(super) fn is_above(candidate: HWND, anchor: HWND) -> bool {
    let mut cur = unsafe { GetWindow(anchor, GW_HWNDPREV) };
    while !cur.is_null() {
        if cur == candidate {
            return true;
        }
        cur = unsafe { GetWindow(cur, GW_HWNDPREV) };
    }
    false
}

/// Strips chrome & taskbar/Alt+Tab presence from a game window, resizes it to its
/// pane, and tucks it strictly behind `compositor`. The calls that wait on the game's
/// window thread are asked of it without waiting (`ShowWindowAsync`,
/// `SWP_ASYNCWINDOWPOS`): a game busy loading, or hung, mustn't stall the session's
/// window, its overlays and every other player's input with it. A hung one isn't
/// touched at all (its style changes would wait for it). False when it wasn't.
pub(super) fn contain_window(
    compositor: HWND,
    src: HWND,
    pane: PaneRect,
    bounds: MonitorBounds,
    hidden: bool,
) -> bool {
    if src.is_null() || unsafe { IsWindow(src) } == 0 || unsafe { IsHungAppWindow(src) } != 0 {
        return false;
    }
    // A window in front that's hidden, or tucked behind the session's, would hand the
    // foreground to the next window Windows finds when it goes, under the session's
    // (some other program): the session's takes it first.
    if !hidden && unsafe { GetForegroundWindow() } == src {
        restore_dialog_focus(compositor, src, true);
    }
    unsafe {
        let style = GetWindowLongW(src, GWL_STYLE) as u32;
        let want_style = (style & !GAME_CHROME) | WS_POPUP;
        let ex = GetWindowLongW(src, GWL_EXSTYLE) as u32;
        let want_ex = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !WS_EX_APPWINDOW;
        let had_taskbar = (ex & WS_EX_TOOLWINDOW) == 0 || (ex & WS_EX_APPWINDOW) != 0;
        if had_taskbar && IsWindowVisible(src) != 0 {
            // Shell removes an existing taskbar button only across a hide/show transition.
            ShowWindowAsync(src, SW_HIDE);
        }
        if want_style != style {
            SetWindowLongW(src, GWL_STYLE, want_style as i32);
        }
        if want_ex != ex {
            SetWindowLongW(src, GWL_EXSTYLE, want_ex as i32);
        }
        // A topmost window stays above the session's whatever goes behind what: it's
        // made a plain one first.
        if ex & WS_EX_TOPMOST != 0 {
            SetWindowPos(
                src,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
        if hidden {
            ShowWindowAsync(src, SW_HIDE);
            return true;
        }
        let iconic = IsIconic(src) != 0;
        if iconic {
            ShowWindowAsync(src, SW_RESTORE);
        }
        let (w, h) = (
            i32::try_from(pane.width).unwrap_or(i32::MAX),
            i32::try_from(pane.height).unwrap_or(i32::MAX),
        );
        if w > 0 && h > 0 {
            SetWindowPos(
                src,
                compositor,
                bounds.x.saturating_add(pane.x),
                bounds.y.saturating_add(pane.y),
                w,
                h,
                SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
            );
        } else {
            SetWindowPos(
                src,
                compositor,
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOACTIVATE
                    | SWP_FRAMECHANGED
                    | SWP_SHOWWINDOW
                    | SWP_ASYNCWINDOWPOS,
            );
        }
        if iconic {
            SetForegroundWindow(compositor);
        }
    }
    notify_active(src as u64);
    true
}

/// Keeps `src` strictly behind `compositor` and inside `bounds` (without fighting a
/// game that refuses to shrink below its minimum size). Walks the Win32 Z-order via
/// `is_above` only when `check_zorder` is true (foreground change, startup grace, or
/// periodic safety check).
pub(super) fn keep_behind(compositor: HWND, src: HWND, bounds: MonitorBounds, check_zorder: bool) {
    if src.is_null() || unsafe { IsWindow(src) } == 0 || unsafe { IsHungAppWindow(src) } != 0 {
        return;
    }
    if unsafe { GetWindowLongW(src, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0 {
        unsafe {
            SetWindowPos(
                src,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            )
        };
    }
    if unsafe { GetForegroundWindow() } == src {
        restore_dialog_focus(compositor, src, true);
    }
    unsafe {
        let mut wr: RECT = std::mem::zeroed();
        let have_rect = GetWindowRect(src, &mut wr) != 0;
        let actual_w = wr.right - wr.left;
        let actual_h = wr.bottom - wr.top;
        let max_x = bounds
            .x
            .saturating_add(bounds.width as i32)
            .saturating_sub(actual_w)
            .max(bounds.x);
        let max_y = bounds
            .y
            .saturating_add(bounds.height as i32)
            .saturating_sub(actual_h)
            .max(bounds.y);
        let clamped_x = wr.left.clamp(bounds.x, max_x);
        let clamped_y = wr.top.clamp(bounds.y, max_y);
        let needs_move = have_rect && (clamped_x != wr.left || clamped_y != wr.top);
        let above = check_zorder && is_above(src, compositor);
        if above {
            let fg = GetForegroundWindow();
            if is_peer_compositor(fg as usize) || fg == src {
                let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                if GetWindowThreadProcessId(compositor, std::ptr::null_mut())
                    != windows_sys::Win32::System::Threading::GetCurrentThreadId()
                {
                    flags |= SWP_ASYNCWINDOWPOS;
                }
                SetWindowPos(compositor, HWND_TOP, 0, 0, 0, 0, flags);
            }
        }
        if needs_move {
            SetWindowPos(
                src,
                compositor,
                clamped_x,
                clamped_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        } else if above {
            SetWindowPos(
                src,
                compositor,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }
}

impl HostWindow {
    /// Releases pane `i` from this monitor's output without restoring game chrome
    /// (used when pane `i` is moving seamlessly to another monitor's output).
    pub fn release_pane(&mut self, i: usize) {
        if let Some(old) = self.shown.get_mut(i).and_then(Option::take)
            && old.thumbnail != 0
            && let Some(dwm) = dwm()
        {
            unsafe { (dwm.unregister)(old.thumbnail) };
        }
        if let Some(slot) = self.surfaces.get_mut(i) {
            *slot = (None, None, false);
        }
        if let Some(f) = self.surface_failed.get_mut(i) {
            *f = false;
        }
        if let Some(d) = self.display.get_mut(i) {
            d.0 = crate::host::compositor::HIDDEN;
        }
        if let Some(t) = self.pane_toasts.get_mut(i) {
            *t = None;
        }
        if let Some(h) = self.pane_huds.get_mut(i) {
            *h = None;
        }
        if self.confined == Some(i) {
            self.confined = None;
            unsafe { ClipCursor(std::ptr::null()) };
        }
        self.panes_dirty = true;
        self.push_panes();
    }

    pub fn set_dwm_mode(&mut self, dwm: bool) {
        if self.dwm_mode != dwm {
            self.dwm_mode = dwm;
            self.panes_dirty = true;
            for i in 0..self.shown.len() {
                let allow = self.pane_allows_dwm(i);
                if let Some(s) = self.shown[i].as_mut()
                    && s.dwm_allowed != allow
                {
                    s.dwm_allowed = allow;
                    let (pane, src) = (s.display_pane, s.src_size);
                    self.update(i, pane, Some(src).filter(|s| s.0 > 0), true, true);
                }
            }
            if !self.shown.is_empty() || !self.surfaces.is_empty() {
                self.sync_transparency();
            }
        }
    }

    fn pane_gpu_failed(&self, i: usize) -> bool {
        self.gpu.is_none()
            || self.surface_failed.get(i).copied().unwrap_or(false)
            || self.gpu.as_ref().is_some_and(|g| g.failed(i))
    }

    pub(super) fn pane_allows_dwm(&self, i: usize) -> bool {
        self.dwm_mode || self.pane_gpu_failed(i)
    }

    pub fn is_dwm_fallback(&self, i: usize) -> bool {
        self.shown
            .get(i)
            .and_then(Option::as_ref)
            .is_some_and(|s| !s.drawn && self.pane_allows_dwm(i))
    }

    pub fn mark_surface_failed(&mut self, i: usize) {
        if self.surface_failed.len() <= i {
            self.surface_failed.resize(i + 1, false);
        }
        self.surface_failed[i] = true;
        self.panes_dirty = true;
        let allow = self.pane_allows_dwm(i);
        if let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut) {
            s.dwm_allowed = allow;
            let (pane, src) = (s.display_pane, s.src_size);
            self.update(i, pane, Some(src).filter(|s| s.0 > 0), true, true);
        }
        self.sync_transparency();
    }

    /// Adopts and contains game window `source` behind this monitor's compositor without
    /// modifying `self.display[i]` or registering a DWM thumbnail — used while this monitor
    /// is hosting a cross-monitor Live Stage preview (`previewing_other`) so panes moved
    /// onto this monitor are never left orphaned/uncontained on the desktop.
    pub fn contain_only(
        &mut self,
        i: usize,
        source: u64,
        layout_pane: PaneRect,
        bounds: MonitorBounds,
    ) {
        if self.shown.len() <= i {
            self.shown.resize_with(i + 1, || None);
        }
        if self.shown[i].as_ref().is_some_and(|s| s.source != source) {
            let old = self.shown[i].take().expect("checked");
            if old.thumbnail != 0
                && let Some(dwm) = dwm()
            {
                unsafe { (dwm.unregister)(old.thumbnail) };
            }
        }
        if source == 0 {
            return;
        }
        let minimized = unsafe { IsIconic(self.hwnd) } != 0;
        if self.shown[i].is_none() {
            let src = source as HWND;
            let style = unsafe {
                (
                    GetWindowLongW(src, GWL_STYLE) as u32,
                    GetWindowLongW(src, GWL_EXSTYLE) as u32,
                )
            };
            if !contain_window(self.hwnd, src, layout_pane, bounds, minimized) {
                self.notes.push((i, format!("session: the game's window 0x{source:x} isn't answering (busy or hung): put in its pane once it does")));
            }
            let drawn = self.gpu.as_ref().is_some_and(|g| g.live(i));
            let dwm_allowed = self.pane_allows_dwm(i);
            self.shown[i] = Some(Shown {
                source,
                thumbnail: 0,
                layout_pane,
                bounds,
                display_pane: crate::host::compositor::HIDDEN,
                dest: crate::host::compositor::HIDDEN,
                uv: FULL_UV,
                fit: PaneFit::Fit,
                z: 0,
                rotation: 0,
                aspect: VirtualAspect::MatchPane,
                src_size: (0, 0),
                adopted_at: Instant::now(),
                grace_retried: false,
                drawn,
                dwm_allowed,
                style,
            });
            self.panes_dirty = true;
            return;
        }
        if self.shown[i]
            .as_ref()
            .is_some_and(|s| s.layout_pane != layout_pane || s.bounds != bounds)
        {
            if let Some(s) = self.shown[i].as_mut() {
                s.layout_pane = layout_pane;
                s.bounds = bounds;
            }
            contain_window(self.hwnd, source as HWND, layout_pane, bounds, minimized);
        }
    }

    /// Updates pane `i`'s visual destination, fit mode, Z-order, rotation, and virtual aspect
    /// immediately for live Layout Studio dragging without touching the game window's Win32 bounds.
    #[allow(clippy::too_many_arguments)]
    pub fn preview_pane(
        &mut self,
        i: usize,
        display_pane: PaneRect,
        fit: PaneFit,
        z: u8,
        rotation: u8,
        aspect: VirtualAspect,
        viewport: Option<(u32, u32)>,
    ) {
        if self.display.len() <= i {
            self.display.resize(
                i + 1,
                (
                    crate::host::compositor::HIDDEN,
                    PaneFit::Fit,
                    0,
                    0,
                    VirtualAspect::MatchPane,
                ),
            );
        }
        self.display[i] = (display_pane, fit, z, rotation, aspect);
        self.panes_dirty = true;
        if let Some(Some(s)) = self.shown.get_mut(i) {
            s.fit = fit;
            s.z = z;
            s.rotation = rotation;
            s.aspect = aspect;
            self.update(i, display_pane, viewport, false, false);
        }
    }

    /// Shows window `source` (0: none) in pane `i` of the client area; a display pane
    /// of no size hides its thumbnail.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        i: usize,
        source: u64,
        layout_pane: PaneRect,
        display_pane: PaneRect,
        fit: PaneFit,
        z: u8,
        rotation: u8,
        aspect: VirtualAspect,
        bounds: MonitorBounds,
        viewport: Option<(u32, u32)>,
    ) {
        if self.shown.len() <= i {
            self.shown.resize_with(i + 1, || None);
        }
        if self.display.len() <= i {
            self.display.resize(
                i + 1,
                (
                    crate::host::compositor::HIDDEN,
                    PaneFit::Fit,
                    0,
                    0,
                    VirtualAspect::MatchPane,
                ),
            );
        }
        self.display[i] = (display_pane, fit, z, rotation, aspect);
        self.panes_dirty = true;
        if self.shown[i].as_ref().is_some_and(|s| s.source != source) {
            let old = self.shown[i].take().expect("checked");
            if old.thumbnail != 0
                && let Some(dwm) = dwm()
            {
                unsafe { (dwm.unregister)(old.thumbnail) };
            }
        }
        if source == 0 {
            return;
        }
        let minimized = unsafe { IsIconic(self.hwnd) } != 0;
        if self.shown[i].is_none() {
            let src = source as HWND;
            let style = unsafe {
                (
                    GetWindowLongW(src, GWL_STYLE) as u32,
                    GetWindowLongW(src, GWL_EXSTYLE) as u32,
                )
            };
            if !contain_window(self.hwnd, src, layout_pane, bounds, minimized) {
                self.notes.push((i, format!("session: the game's window 0x{source:x} isn't answering (busy or hung): put in its pane once it does")));
            }
            let drawn = self.gpu.as_ref().is_some_and(|g| g.live(i));
            if drawn {
                self.notes.push((i, format!("session: the game's window is now 0x{source:x}; its pane keeps drawing the frames it hands over")));
            }
            let dwm_allowed = self.pane_allows_dwm(i);
            self.shown[i] = Some(Shown {
                source,
                thumbnail: 0,
                layout_pane,
                bounds,
                display_pane,
                dest: crate::host::compositor::HIDDEN,
                uv: FULL_UV,
                fit,
                z,
                rotation,
                aspect,
                src_size: (0, 0),
                adopted_at: Instant::now(),
                grace_retried: false,
                drawn,
                dwm_allowed,
                style,
            });
            self.update(i, display_pane, viewport, true, true);
            return;
        }
        if let Some(s) = self.shown[i].as_mut() {
            s.fit = fit;
            s.z = z;
            s.rotation = rotation;
            s.aspect = aspect;
        }
        if self.shown[i]
            .as_ref()
            .is_some_and(|s| s.layout_pane != layout_pane || s.bounds != bounds)
        {
            if let Some(s) = self.shown[i].as_mut() {
                s.layout_pane = layout_pane;
                s.bounds = bounds;
            }
            contain_window(self.hwnd, source as HWND, layout_pane, bounds, minimized);
        }
        self.update(i, display_pane, viewport, false, true);
    }

    /// Copy `i`'s textures and ring block (None: it has none, or ended).
    pub fn set_surface(
        &mut self,
        i: usize,
        surface: Option<Arc<SharedSurface>>,
        ring: Option<Arc<RingBlock>>,
    ) {
        self.set_surface_inner(i, surface, ring, false);
    }

    /// Borrows another monitor's copy `i` frames for cross-monitor Live Stage preview
    /// without mutating ring ownership flags or signaling release fences.
    pub fn set_preview_surface(
        &mut self,
        i: usize,
        surface: Option<Arc<SharedSurface>>,
        ring: Option<Arc<RingBlock>>,
    ) {
        self.set_surface_inner(i, surface, ring, true);
    }

    fn set_surface_inner(
        &mut self,
        i: usize,
        surface: Option<Arc<SharedSurface>>,
        ring: Option<Arc<RingBlock>>,
        preview: bool,
    ) {
        if self.surfaces.len() <= i {
            self.surfaces.resize(i + 1, (None, None, false));
        }
        if !preview
            && surface.is_some()
            && let Some(f) = self.surface_failed.get_mut(i)
        {
            *f = false;
        }
        self.surfaces[i] = (ring, surface, preview);
        self.panes_dirty = true;
        // Fitted to the new frames' size before the drawing thread hears of them.
        if let Some((pane, src)) = self
            .shown
            .get(i)
            .and_then(|s| s.as_ref())
            .map(|s| (s.display_pane, s.src_size))
        {
            self.update(i, pane, Some(src).filter(|s| s.0 > 0), false, true);
        }
        self.push_panes();
    }

    /// Updates pane `i`'s corner toast bitmap; returns true if it changed.
    pub fn set_pane_toast(
        &mut self,
        i: usize,
        toast: Option<Arc<crate::host::gpu::PaneToast>>,
    ) -> bool {
        if self.pane_toasts.len() <= i {
            self.pane_toasts.resize(i + 1, None);
        }
        let same = match (&self.pane_toasts[i], &toast) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return false;
        }
        self.pane_toasts[i] = toast;
        self.panes_dirty = true;
        true
    }

    /// Updates pane `i`'s top-left performance HUD bitmap; returns true if it changed.
    pub fn set_pane_hud(
        &mut self,
        i: usize,
        hud: Option<Arc<crate::host::gpu::PaneToast>>,
    ) -> bool {
        if self.pane_huds.len() <= i {
            self.pane_huds.resize(i + 1, None);
        }
        let same = match (&self.pane_huds[i], &hud) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return false;
        }
        self.pane_huds[i] = hud;
        self.panes_dirty = true;
        true
    }

    /// Tells the drawing thread where each copy's frames go and from what, and hides
    /// the thumbnails of the panes it draws (shows them again when it stops).
    pub fn push_panes(&mut self) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        let gpu_rev = gpu.state_rev();
        let n = self
            .shown
            .len()
            .max(self.surfaces.len())
            .max(self.display.len())
            .max(self.pane_toasts.len())
            .max(self.pane_huds.len());
        let panes: Vec<PaneDraw> = (0..n)
            .map(|i| {
                let (ring, surface, preview) =
                    self.surfaces.get(i).cloned().unwrap_or((None, None, false));
                // Frames before the copy's window is known go in its pane too, fitted
                // by their own size.
                let (dest, uv, z, rotation) = match self.shown.get(i).and_then(|s| s.as_ref()) {
                    Some(s) => (s.dest, s.uv, s.z, s.rotation),
                    None => match (surface.as_ref().map(|s| s.size), self.display.get(i)) {
                        (Some((w, h)), Some(&(p, fit, z, rot, aspect))) if w > 0 && h > 0 => {
                            let (d, uv) = compute_fit_rotated_aspect(p, w, h, fit, rot, aspect);
                            (d, uv, z, rot)
                        }
                        _ => (
                            crate::host::compositor::HIDDEN,
                            FULL_UV,
                            self.display.get(i).map_or(0, |&(_, _, z, _, _)| z),
                            0,
                        ),
                    },
                };
                let pane = self
                    .shown
                    .get(i)
                    .and_then(|s| s.as_ref())
                    .map(|s| s.display_pane)
                    .or_else(|| self.display.get(i).map(|&(p, _, _, _, _)| p))
                    .unwrap_or(crate::host::compositor::HIDDEN);
                let input = self.pane_inputs.get(i).cloned().flatten();
                let accent = crate::host::layout_studio::player_accent_rgba(i);
                let toast = self.pane_toasts.get(i).cloned().flatten();
                let hud = self.pane_huds.get(i).cloned().flatten();
                PaneDraw {
                    dest,
                    pane,
                    uv,
                    z,
                    rotation,
                    sharpen: self.upscale,
                    ring,
                    surface,
                    input,
                    accent,
                    toast,
                    hud,
                    preview,
                }
            })
            .collect();
        gpu.set(panes);
        let states: Vec<(bool, bool)> = (0..self.shown.len())
            .map(|i| (gpu.live(i), self.pane_allows_dwm(i)))
            .collect();
        self.panes_dirty = false;
        self.last_gpu_state_rev = gpu_rev;
        for (i, (drawn, allow)) in states.into_iter().enumerate() {
            if let Some(s) = self.shown[i].as_mut()
                && (s.drawn != drawn || s.dwm_allowed != allow)
            {
                s.drawn = drawn;
                s.dwm_allowed = allow;
                let (pane, src) = (s.display_pane, s.src_size);
                self.update(i, pane, Some(src).filter(|s| s.0 > 0), true, true);
            }
        }
        self.sync_transparency();
    }

    /// DirectComposition transparency is needed whenever a GDI pane label
    /// ("Starting...", "Waiting...", "Closed") is visible, any pane still relies on a
    /// fallback DWM thumbnail, or not all visible panes are GPU-drawn yet. Once every
    /// visible pane is GPU-drawn with zero labels or thumbnails, switching to an
    /// opaque HWND flip-model swap chain enables Independent Flip and tearing.
    pub(super) fn sync_transparency(&self) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        let has_labels = !self.data().labels.lock().is_empty();
        let mut any_drawn = false;
        let mut need_fallback = false;
        for (i, slot) in self.shown.iter().enumerate() {
            let Some(s) = slot.as_ref() else { continue };
            let visible = s.display_pane.width > 0 && s.display_pane.height > 0;
            if s.drawn {
                if visible {
                    any_drawn = true;
                }
            } else if s.thumbnail != 0 || (visible && self.pane_allows_dwm(i)) {
                need_fallback = true;
            }
        }
        if !any_drawn {
            any_drawn = (0..self.surfaces.len()).any(|i| gpu.live(i));
        }
        gpu.set_transparency(has_labels || need_fallback || !any_drawn);
    }

    pub(super) fn update(
        &mut self,
        i: usize,
        display_pane: PaneRect,
        viewport: Option<(u32, u32)>,
        force: bool,
        log: bool,
    ) {
        let dwm = dwm();
        // The frames the window draws itself are fitted by their own size: the game
        // may draw at a size its window and viewport don't say.
        let frames = self
            .surfaces
            .get(i)
            .and_then(|(_, s, _)| s.as_ref())
            .map(|s| s.size)
            .filter(|s| s.0 > 0 && s.1 > 0);
        let Some(s) = self.shown[i].as_mut() else {
            return;
        };
        let client = client_size(s.source as HWND);
        let dwm_src = match dwm {
            Some(d) if s.thumbnail != 0 => dwm_source_size(d, s.thumbnail),
            _ => (0, 0),
        };
        let src_size = frames.unwrap_or_else(|| effective_source_size(client, dwm_src, viewport));
        let (dest, uv) = compute_fit_rotated_aspect(
            display_pane,
            src_size.0,
            src_size.1,
            s.fit,
            s.rotation,
            s.aspect,
        );
        if !force
            && s.display_pane == display_pane
            && s.dest == dest
            && s.uv == uv
            && s.src_size == src_size
        {
            return;
        }
        let changed_geom = s.display_pane != display_pane
            || s.dest != dest
            || s.uv != uv
            || s.src_size != src_size;
        if log && (s.dest != dest || s.uv != uv || s.src_size != src_size) {
            let from = match (frames, viewport) {
                (Some(_), _) => "its frames".to_string(),
                (None, Some(v)) if v == src_size => "the game's viewport".to_string(),
                _ => format!(
                    "its window (client {}x{}, thumbnail {}x{})",
                    client.0, client.1, dwm_src.0, dwm_src.1
                ),
            };
            let d = dest;
            self.notes.push((
                i,
                format!(
                    "session: pane {}x{} at ({}, {}); {}x{} from {from}, drawn at {}x{} at ({}, {})",
                    display_pane.width, display_pane.height, display_pane.x, display_pane.y, src_size.0, src_size.1, d.width, d.height, d.x, d.y
                ),
            ));
        }
        let allow_dwm = self.pane_allows_dwm(i);
        if changed_geom {
            self.panes_dirty = true;
        }
        let Some(s) = self.shown[i].as_mut() else {
            return;
        };
        s.display_pane = display_pane;
        s.dest = dest;
        s.uv = uv;
        s.src_size = src_size;
        s.dwm_allowed = allow_dwm;
        // Register DWM thumbnails only when explicitly requested (`PEERPARTY_COMPOSITOR=dwm`)
        // or after GPU capture fails for this pane; otherwise unregister any lingering handle.
        if s.drawn || !allow_dwm {
            if s.thumbnail != 0 {
                if let Some(dwm) = dwm {
                    unsafe { (dwm.unregister)(s.thumbnail) };
                }
                s.thumbnail = 0;
            }
            return;
        }
        let visible = crate::host::compositor::geometry::dwm_thumbnail_visible(
            allow_dwm,
            self.stage_transform.is_some(),
            dest,
        );
        if visible
            && s.thumbnail == 0
            && let Some(dwm) = dwm
        {
            let mut thumb: Thumbnail = 0;
            if unsafe { (dwm.register)(self.hwnd, s.source as HWND, &mut thumb) } >= 0 {
                s.thumbnail = thumb;
            }
        }
        let (w, h) = (
            i32::try_from(dest.width).unwrap_or(i32::MAX),
            i32::try_from(dest.height).unwrap_or(i32::MAX),
        );
        let props = ThumbnailProperties {
            flags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            destination: RECT {
                left: dest.x,
                top: dest.y,
                right: dest.x.saturating_add(w),
                bottom: dest.y.saturating_add(h),
            },
            source: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            opacity: 255,
            visible: BOOL::from(visible),
            client_area_only: 1,
        };
        if let Some(dwm) = dwm.filter(|_| s.thumbnail != 0) {
            unsafe { (dwm.update)(s.thumbnail, &props) };
        }
    }

    /// Updates local stage state and DWM thumbnail suppression without waking `Gpu`
    /// separately (used by `swap_underlay_to_overlay` for an atomic single-Present handoff).
    pub fn apply_stage_local(&mut self, stage: Option<crate::host::gpu::StageTransform>) {
        let changed = self.stage_transform != stage;
        self.stage_transform = stage;
        self.data()
            .stage_active
            .store(stage.is_some(), Ordering::Release);
        if !changed {
            return;
        }
        if stage.is_none() {
            unsafe {
                windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, std::ptr::null(), 1)
            };
        }
        let Some(dwm) = dwm() else { return };
        for i in 0..self.shown.len() {
            let allow_dwm = self.pane_allows_dwm(i);
            let Some(s) = self.shown[i].as_mut() else {
                continue;
            };
            s.dwm_allowed = allow_dwm;
            if s.drawn || !allow_dwm {
                if s.thumbnail != 0 {
                    unsafe { (dwm.unregister)(s.thumbnail) };
                    s.thumbnail = 0;
                }
                continue;
            }
            let visible = crate::host::compositor::geometry::dwm_thumbnail_visible(
                allow_dwm,
                stage.is_some(),
                s.dest,
            );
            if visible && s.thumbnail == 0 {
                let mut thumb: Thumbnail = 0;
                if unsafe { (dwm.register)(self.hwnd, s.source as HWND, &mut thumb) } >= 0 {
                    s.thumbnail = thumb;
                }
            }
            if s.thumbnail != 0 {
                let (w, h) = (
                    i32::try_from(s.dest.width).unwrap_or(i32::MAX),
                    i32::try_from(s.dest.height).unwrap_or(i32::MAX),
                );
                let props = ThumbnailProperties {
                    flags: DWM_TNP_RECTDESTINATION
                        | DWM_TNP_OPACITY
                        | DWM_TNP_VISIBLE
                        | DWM_TNP_SOURCECLIENTAREAONLY,
                    destination: RECT {
                        left: s.dest.x,
                        top: s.dest.y,
                        right: s.dest.x.saturating_add(w),
                        bottom: s.dest.y.saturating_add(h),
                    },
                    source: RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    },
                    opacity: 255,
                    visible: BOOL::from(visible),
                    client_area_only: 1,
                };
                unsafe { (dwm.update)(s.thumbnail, &props) };
            }
        }
    }

    /// Updates the stage zoom transform for GPU panes, suppressing DWM fallback
    /// thumbnails while zoomed out so they cannot composite above DirectComposition.
    pub fn set_stage_transform(&mut self, stage: Option<crate::host::gpu::StageTransform>) {
        if let Some(gpu) = self.gpu.as_ref() {
            gpu.set_stage_transform(stage);
        }
        self.apply_stage_local(stage);
    }
}
