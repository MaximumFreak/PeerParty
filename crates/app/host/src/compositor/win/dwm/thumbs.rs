//! DWM fallback thumbnail updates and stage-zoom transform suppression.

use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::{HWND, RECT};

use super::super::state::{HostWindow, client_size};
use super::{Thumbnail, ThumbnailProperties, dwm, dwm_source_size};
use crate::compositor::{PaneRect, compute_fit_rotated_aspect, effective_source_size};

fn update_dwm_thumbnail(
    dwm: Option<&peerparty_display::win_dwm::DwmThumbnails>,
    hwnd: HWND,
    source: u64,
    thumbnail: &mut Thumbnail,
    dest: PaneRect,
    visible: bool,
) {
    let Some(dwm) = dwm else { return };
    if visible && *thumbnail == 0 {
        let mut thumb: Thumbnail = 0;
        // SAFETY: `hwnd` is a live compositor HWND, `source` is its source window, and `&mut thumb` is valid.
        if unsafe { (dwm.register)(hwnd, source as HWND, &mut thumb) } >= 0 {
            *thumbnail = thumb;
        }
    }
    if *thumbnail != 0 {
        let (w, h) = (
            i32::try_from(dest.width).unwrap_or(i32::MAX),
            i32::try_from(dest.height).unwrap_or(i32::MAX),
        );
        let props = ThumbnailProperties::new(
            RECT {
                left: dest.x,
                top: dest.y,
                right: dest.x.saturating_add(w),
                bottom: dest.y.saturating_add(h),
            },
            visible,
        );
        // SAFETY: `*thumbnail` is a registered non-zero DWM thumbnail handle and `&props` is valid.
        unsafe { (dwm.update)(*thumbnail, &props) };
    }
}

impl HostWindow {
    pub(in super::super) fn update(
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
        let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut) else {
            return;
        };
        let (mut client, mut dwm_src) = ((0, 0), (0, 0));
        let src_size = if let Some(f) = frames {
            f
        } else if let Some(v) = viewport.filter(|&(w, h)| w > 0 && h > 0) {
            v
        } else {
            client = client_size(s.source as HWND);
            if client.0 == 0 || client.1 == 0 {
                dwm_src = match dwm {
                    Some(d) if s.thumbnail != 0 => dwm_source_size(d, s.thumbnail),
                    _ => (0, 0),
                };
            }
            effective_source_size(client, dwm_src, viewport)
        };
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
                _ => {
                    if dwm_src == (0, 0)
                        && let Some(d) = dwm
                        && s.thumbnail != 0
                    {
                        dwm_src = dwm_source_size(d, s.thumbnail);
                    }
                    format!(
                        "its window (client {}x{}, thumbnail {}x{})",
                        client.0, client.1, dwm_src.0, dwm_src.1
                    )
                }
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
        let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut) else {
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
                    // SAFETY: `s.thumbnail` is a registered non-zero DWM thumbnail handle owned by `s`.
                    unsafe { (dwm.unregister)(s.thumbnail) };
                }
                s.thumbnail = 0;
            }
            return;
        }
        let visible = crate::compositor::geometry::dwm_thumbnail_visible(
            allow_dwm,
            self.stage_transform.is_some(),
            dest,
        );
        update_dwm_thumbnail(dwm, self.hwnd, s.source, &mut s.thumbnail, dest, visible);
    }

    /// Updates local stage state and DWM thumbnail suppression without waking `Gpu`
    /// separately (used by `swap_underlay_to_overlay` for an atomic single-Present handoff).
    pub fn apply_stage_local(&mut self, stage: Option<crate::gpu::StageTransform>) {
        let changed = self.stage_transform != stage;
        self.stage_transform = stage;
        self.data()
            .stage_active
            .store(stage.is_some(), Ordering::Release);
        if !changed {
            return;
        }
        if stage.is_none() {
            // SAFETY: `self.hwnd` is a live compositor HWND; null rect invalidates the full client area.
            unsafe {
                windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, std::ptr::null(), 1)
            };
        }
        let Some(dwm) = dwm() else { return };
        for i in 0..self.shown.len() {
            let allow_dwm = self.pane_allows_dwm(i);
            let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut) else {
                continue;
            };
            s.dwm_allowed = allow_dwm;
            if s.drawn || !allow_dwm {
                if s.thumbnail != 0 {
                    // SAFETY: `s.thumbnail` is a registered non-zero DWM thumbnail handle owned by `s`.
                    unsafe { (dwm.unregister)(s.thumbnail) };
                    s.thumbnail = 0;
                }
                continue;
            }
            let visible = crate::compositor::geometry::dwm_thumbnail_visible(
                allow_dwm,
                stage.is_some(),
                s.dest,
            );
            update_dwm_thumbnail(
                Some(dwm),
                self.hwnd,
                s.source,
                &mut s.thumbnail,
                s.dest,
                visible,
            );
        }
    }

    /// Updates the stage zoom transform for GPU panes, suppressing DWM fallback
    /// thumbnails while zoomed out so they cannot composite above DirectComposition.
    pub fn set_stage_transform(&mut self, stage: Option<crate::gpu::StageTransform>) {
        if let Some(gpu) = self.gpu.as_ref() {
            gpu.set_stage_transform(stage);
        }
        self.apply_stage_local(stage);
    }
}
