//! `HostWindow` pane containment, surface/toast/HUD binding, and frame push helpers.

use std::sync::Arc;
use std::time::Instant;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::contain_window;
use super::dwm;
use super::{PreviewPaneArgs, ShowPaneArgs};
use crate::compositor::win::state::{HostWindow, Shown};
use crate::compositor::{MonitorBounds, PaneFit, PaneRect, compute_fit_rotated_aspect};
use crate::gpu::{FULL_UV, PaneDraw, RingBlock, SharedSurface};
use peerparty_protocol::session::VirtualAspect;

impl HostWindow {
    /// Releases pane `i` from this monitor's output without restoring game chrome
    /// (used when pane `i` is moving seamlessly to another monitor's output).
    pub fn release_pane(&mut self, i: usize) {
        if let Some(old) = self.shown.get_mut(i).and_then(Option::take)
            && old.thumbnail != 0
            && let Some(dwm) = dwm()
        {
            // SAFETY: `old.thumbnail` is a registered non-zero DWM thumbnail handle owned by `self.shown[i]`.
            unsafe { (dwm.unregister)(old.thumbnail) };
        }
        if let Some(slot) = self.surfaces.get_mut(i) {
            *slot = (None, None, false);
        }
        if let Some(f) = self.surface_failed.get_mut(i) {
            *f = false;
        }
        if let Some(d) = self.display.get_mut(i) {
            d.0 = crate::compositor::HIDDEN;
        }
        if let Some(t) = self.pane_toasts.get_mut(i) {
            *t = None;
        }
        if let Some(h) = self.pane_huds.get_mut(i) {
            *h = None;
        }
        if self.confined == Some(i) {
            self.confined = None;
            // SAFETY: Passing null to `ClipCursor` releases any active cursor confinement.
            unsafe { ClipCursor(std::ptr::null()) };
        }
        self.panes_dirty = true;
        self.transparency_dirty = true;
        self.push_panes();
    }

    /// Enables or disables explicit DWM thumbnail compositing mode for this output.
    pub fn set_dwm_mode(&mut self, dwm: bool) {
        if self.dwm_mode != dwm {
            self.dwm_mode = dwm;
            self.panes_dirty = true;
            self.transparency_dirty = true;
            for i in 0..self.shown.len() {
                let allow = self.pane_allows_dwm(i);
                if let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut)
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

    pub(in super::super) fn pane_allows_dwm(&self, i: usize) -> bool {
        self.dwm_mode || self.pane_gpu_failed(i)
    }

    /// Returns whether pane `i` is currently rendered through DWM thumbnail fallback.
    pub fn is_dwm_fallback(&self, i: usize) -> bool {
        self.shown
            .get(i)
            .and_then(Option::as_ref)
            .is_some_and(|s| !s.drawn && self.pane_allows_dwm(i))
    }

    /// Marks pane `i`'s shared GPU surface as failed so DWM thumbnail fallback is enabled.
    pub fn mark_surface_failed(&mut self, i: usize) {
        if self.surface_failed.len() <= i {
            self.surface_failed.resize(i + 1, false);
        }
        if let Some(slot) = self.surface_failed.get_mut(i) {
            *slot = true;
        }
        self.panes_dirty = true;
        self.transparency_dirty = true;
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
        if let Some(old) = self
            .shown
            .get_mut(i)
            .and_then(|slot| slot.take_if(|s| s.source != source))
            && old.thumbnail != 0
            && let Some(dwm) = dwm()
        {
            // SAFETY: `old.thumbnail` is a registered non-zero DWM thumbnail handle owned by `self.shown[i]`.
            unsafe { (dwm.unregister)(old.thumbnail) };
        }
        if source == 0 {
            return;
        }
        // SAFETY: `self.hwnd` is a live compositor window handle.
        let minimized = unsafe { IsIconic(self.hwnd) } != 0;
        if self.shown.get(i).is_some_and(Option::is_none) {
            let src = source as HWND;
            // SAFETY: `src` is non-zero; `GetWindowLongW` safely returns 0 on invalid handles.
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
            if let Some(slot) = self.shown.get_mut(i) {
                *slot = Some(Shown {
                    source,
                    thumbnail: 0,
                    layout_pane,
                    bounds,
                    display_pane: crate::compositor::HIDDEN,
                    dest: crate::compositor::HIDDEN,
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
            }
            self.panes_dirty = true;
            return;
        }
        if let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut)
            && (s.layout_pane != layout_pane || s.bounds != bounds)
        {
            s.layout_pane = layout_pane;
            s.bounds = bounds;
            contain_window(self.hwnd, source as HWND, layout_pane, bounds, minimized);
        }
    }

    /// Updates pane `i`'s visual destination, fit mode, Z-order, rotation, and virtual aspect
    /// immediately for live Layout Studio dragging without touching the game window's Win32 bounds.
    pub(in crate::compositor) fn preview_pane(&mut self, args: PreviewPaneArgs) {
        let PreviewPaneArgs {
            i,
            display_pane,
            fit,
            z,
            rotation,
            aspect,
            viewport,
        } = args;
        if self.display.len() <= i {
            self.display.resize(
                i + 1,
                (
                    crate::compositor::HIDDEN,
                    PaneFit::Fit,
                    0,
                    0,
                    VirtualAspect::MatchPane,
                ),
            );
        }
        if let Some(slot) = self.display.get_mut(i) {
            *slot = (display_pane, fit, z, rotation, aspect);
        }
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
    pub(in crate::compositor) fn show(&mut self, args: ShowPaneArgs) {
        let ShowPaneArgs {
            i,
            source,
            layout_pane,
            display_pane,
            fit,
            z,
            rotation,
            aspect,
            bounds,
            viewport,
        } = args;
        if self.shown.len() <= i {
            self.shown.resize_with(i + 1, || None);
        }
        if self.display.len() <= i {
            self.display.resize(
                i + 1,
                (
                    crate::compositor::HIDDEN,
                    PaneFit::Fit,
                    0,
                    0,
                    VirtualAspect::MatchPane,
                ),
            );
        }
        if let Some(slot) = self.display.get_mut(i) {
            *slot = (display_pane, fit, z, rotation, aspect);
        }
        self.panes_dirty = true;
        if let Some(old) = self
            .shown
            .get_mut(i)
            .and_then(|slot| slot.take_if(|s| s.source != source))
            && old.thumbnail != 0
            && let Some(dwm) = dwm()
        {
            // SAFETY: `old.thumbnail` is a registered non-zero DWM thumbnail handle owned by `self.shown[i]`.
            unsafe { (dwm.unregister)(old.thumbnail) };
        }
        if source == 0 {
            return;
        }
        // SAFETY: `self.hwnd` is a live compositor window handle.
        let minimized = unsafe { IsIconic(self.hwnd) } != 0;
        if self.shown.get(i).is_some_and(Option::is_none) {
            let src = source as HWND;
            // SAFETY: `src` is non-zero; `GetWindowLongW` safely returns 0 on invalid handles.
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
            if let Some(slot) = self.shown.get_mut(i) {
                *slot = Some(Shown {
                    source,
                    thumbnail: 0,
                    layout_pane,
                    bounds,
                    display_pane,
                    dest: crate::compositor::HIDDEN,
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
            }
            self.update(i, display_pane, viewport, true, true);
            return;
        }
        if let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut) {
            s.fit = fit;
            s.z = z;
            s.rotation = rotation;
            s.aspect = aspect;
            if s.layout_pane != layout_pane || s.bounds != bounds {
                s.layout_pane = layout_pane;
                s.bounds = bounds;
                contain_window(self.hwnd, source as HWND, layout_pane, bounds, minimized);
            }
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
            && *f
        {
            *f = false;
            self.transparency_dirty = true;
        }
        let presence_changed = self
            .surfaces
            .get(i)
            .is_some_and(|s| s.1.is_some() != surface.is_some());
        if let Some(slot) = self.surfaces.get_mut(i) {
            *slot = (ring, surface, preview);
        }
        if presence_changed {
            self.transparency_dirty = true;
        }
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

    fn set_pane_bitmap(
        slots: &mut Vec<Option<Arc<crate::gpu::PaneToast>>>,
        i: usize,
        next: Option<Arc<crate::gpu::PaneToast>>,
    ) -> bool {
        if slots.len() <= i {
            slots.resize(i + 1, None);
        }
        let Some(slot) = slots.get_mut(i) else {
            return false;
        };
        crate::compositor::surface::replace_pane_bitmap(slot, next)
    }

    /// Updates pane `i`'s corner toast bitmap; returns true if it changed.
    pub fn set_pane_toast(&mut self, i: usize, toast: Option<Arc<crate::gpu::PaneToast>>) -> bool {
        let changed = Self::set_pane_bitmap(&mut self.pane_toasts, i, toast);
        if changed {
            self.panes_dirty = true;
        }
        changed
    }

    /// Updates pane `i`'s top-left performance HUD bitmap; returns true if it changed.
    pub fn set_pane_hud(&mut self, i: usize, hud: Option<Arc<crate::gpu::PaneToast>>) -> bool {
        let changed = Self::set_pane_bitmap(&mut self.pane_huds, i, hud);
        if changed {
            self.panes_dirty = true;
        }
        changed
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
                            crate::compositor::HIDDEN,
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
                    .unwrap_or(crate::compositor::HIDDEN);
                let input = self
                    .pane_inputs
                    .get(i)
                    .cloned()
                    .flatten()
                    .map(|m| m as Arc<_>);
                let accent = peerparty_layout::player_accent_rgba(i);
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
        let mut changed_updates = std::mem::take(&mut self.changed_updates_scratch);
        changed_updates.clear();
        for i in 0..self.shown.len() {
            let drawn = gpu.live(i);
            let allow = self.pane_allows_dwm(i);
            if let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut)
                && (s.drawn != drawn || s.dwm_allowed != allow)
            {
                s.drawn = drawn;
                s.dwm_allowed = allow;
                changed_updates.push((i, s.display_pane, s.src_size));
            }
        }
        let panes_changed = !changed_updates.is_empty();
        let rev_changed = self.last_gpu_state_rev != gpu_rev;
        self.panes_dirty = false;
        self.last_gpu_state_rev = gpu_rev;
        for &(i, pane, src) in &changed_updates {
            self.update(i, pane, Some(src).filter(|s| s.0 > 0), true, true);
        }
        self.changed_updates_scratch = changed_updates;
        if panes_changed || rev_changed || self.transparency_dirty {
            self.sync_transparency();
        }
    }

    /// DirectComposition transparency is needed whenever a GDI pane label
    /// ("Starting...", "Waiting...", "Closed") is visible, any pane still relies on a
    /// fallback DWM thumbnail, or not all visible panes are GPU-drawn yet. Once every
    /// visible pane is GPU-drawn with zero labels or thumbnails, switching to an
    /// opaque HWND flip-model swap chain enables Independent Flip and tearing.
    pub(in super::super) fn sync_transparency(&mut self) {
        self.transparency_dirty = false;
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
}
