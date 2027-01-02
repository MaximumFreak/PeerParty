//! Core `LayoutStudio` overlay state, lifecycle, drag completion, and tick entry points.

use std::time::Instant;

use egui::{self, Pos2, Vec2, pos2, vec2};
use peerparty_display::desktop::{self, Rect as ScreenRect};
#[cfg(unix)]
use peerparty_display::unix::{input, window};
#[cfg(windows)]
use peerparty_display::window;
use peerparty_gfx::render;
#[cfg(windows)]
use peerparty_input::input;
use peerparty_protocol::session::PaneSlot;
use peerparty_ui_kit::shared::scale_for;
use peerparty_ui_kit::theme;

use crate::geometry;
use crate::types::{
    DragMode, FIXED_RES_SETTLE, FIXED_RES_TOL_PX, PadMode, StudioAction, StudioInfo,
    StudioKbmState, StudioPad, StudioPadState,
};

/// Interactive compositor Layout Studio overlay state ("Edit Mode").
pub struct LayoutStudio {
    /// Whether Layout Studio is currently open.
    pub active: bool,
    /// Editable pane slot layout for the active session.
    pub slots: Vec<PaneSlot>,
    /// Monitor currently shown and edited in Layout Studio (0-based).
    pub active_monitor: usize,
    /// Initial slots when Studio opened (for Reset and Done auto-save).
    pub(crate) initial: Vec<PaneSlot>,
    /// Currently selected pane index.
    pub selected: usize,
    pub(crate) snap: bool,
    pub(crate) drag: Option<DragMode>,
    /// Pointer position in points.
    pub(crate) cursor: Pos2,
    pub(crate) kbm: StudioKbmState,
    pub(crate) pad: StudioPadState,
    pub(crate) repeat: peerparty_ui_kit::shared::RepeatTimer,
    pub(crate) ctx: egui::Context,
    pub(crate) render: render::Renderer,
    pub(crate) window: Option<window::Layered>,
    pub(crate) fonts: bool,
    pub(crate) ppp: f32,
    pub(crate) last_info: Option<StudioInfo>,
    /// Tracks whether the GPU-drawn Layout Studio cursor was visible on the last frame.
    pub(crate) gpu_pointer_shown: bool,
    /// Last contextual cursor icon requested by egui for software-rendered Studio mode.
    pub(crate) cursor_icon: egui::CursorIcon,
    /// Settle deadline after a layout commit/preset before showing the fixed-resolution notice.
    pub(crate) notice_due: Option<Instant>,
    /// Cached premultiplied RGBA8 snapshot for the Linux Vulkan compositor overlay.
    #[cfg(unix)]
    pub(crate) overlay_rgba: Option<std::sync::Arc<peerparty_gfx::vkblit::OverlayPixels>>,
    /// Set whenever the software canvas is redrawn or invalidated so `take_overlay_pixels`
    /// only triggers a Vulkan upload on actual changes.
    #[cfg(unix)]
    pub(crate) overlay_dirty: bool,
    /// Timestamp of the last rendered frame.
    pub last_frame: Instant,
    /// Whether Studio needs a redraw on the next tick.
    pub dirty: bool,
    pub(crate) scratch_dividers: Vec<crate::SharedDivider>,
    pub(crate) scratch_pictures: Vec<Option<peerparty_protocol::session::NormRect>>,
    pub(crate) scratch_shown: Vec<peerparty_protocol::session::NormRect>,
    pub(crate) scratch_ui_blocked: Vec<egui::Rect>,
    pub(crate) scratch_order: Vec<usize>,
    pub(crate) scratch_fixed_res: Vec<FixedResEntry>,
    pub(crate) last_preset_dims: (usize, usize),
    pub(crate) last_preset_slots: Vec<PaneSlot>,
    pub(crate) last_preset_mask: u32,
}

/// `(pane_index, actual_picture, target_size)` for a pane whose live picture differs
/// from the virtual resolution PeerParty asked for.
pub(crate) type FixedResEntry = (usize, (u32, u32), (u32, u32));

/// Fills `out` with panes on `active_monitor` whose live game picture still differs from
/// the virtual resolution PeerParty asked for, once a layout edit has settled.
pub(crate) fn fill_fixed_res_panes(
    slots: &[PaneSlot],
    info: &StudioInfo,
    active_monitor: usize,
    settled: bool,
    out: &mut Vec<FixedResEntry>,
) {
    out.clear();
    if !settled || info.screen.0 == 0 || info.screen.1 == 0 {
        return;
    }
    let mon_count = info.monitor_count.max(1);
    let active_mon = active_monitor.min(mon_count - 1);
    for (i, slot) in slots.iter().enumerate() {
        if geometry::slot_monitor(slot, mon_count) != active_mon {
            continue;
        }
        if info.players.get(i).is_some_and(|p| p.starting || p.gone) {
            continue;
        }
        let Some((pw, ph)) = info.pictures.get(i).copied().flatten() else {
            continue;
        };
        let phys = slot.rect.to_pane_rect(info.screen.0, info.screen.1);
        let (vw, vh) = slot
            .aspect
            .size_for(phys, slot.fit, info.screen.0, info.screen.1);
        if pw.abs_diff(vw) > FIXED_RES_TOL_PX || ph.abs_diff(vh) > FIXED_RES_TOL_PX {
            out.push((i, (pw, ph), (vw, vh)));
        }
    }
}

#[cfg(test)]
pub(crate) fn fixed_res_panes(
    slots: &[PaneSlot],
    info: &StudioInfo,
    active_monitor: usize,
    settled: bool,
) -> Vec<FixedResEntry> {
    let mut out = Vec::new();
    fill_fixed_res_panes(slots, info, active_monitor, settled, &mut out);
    out
}

impl LayoutStudio {
    /// Returns `true` when the controller is in pane-adjust mode.
    pub fn is_pad_adjusting(&self) -> bool {
        self.pad.mode == PadMode::Adjust
    }

    /// Returns `true` when the controller focus is on the top toolbar.
    pub fn is_pad_toolbar(&self) -> bool {
        matches!(self.pad.mode, PadMode::Toolbar { .. })
    }

    /// Exits controller pane-adjust mode back to browse mode.
    pub fn exit_pad_adjust(&mut self) {
        self.pad.mode = PadMode::Browse;
    }

    /// Sets whether controller button prompts are shown instead of mouse/keyboard hints.
    pub fn set_using_pad(&mut self, using: bool) {
        self.pad.using_pad = using;
    }

    /// Creates a new closed Layout Studio instance.
    pub fn new() -> LayoutStudio {
        let now = Instant::now();
        LayoutStudio {
            active: false,
            slots: Vec::new(),
            active_monitor: 0,
            initial: Vec::new(),
            selected: 0,
            snap: true,
            drag: None,
            cursor: Pos2::new(640.0, 360.0),
            kbm: StudioKbmState::default(),
            pad: StudioPadState::new(now),
            repeat: peerparty_ui_kit::shared::RepeatTimer::default(),
            ctx: egui::Context::default(),
            render: render::Renderer::transparent(),
            window: None,
            fonts: false,
            ppp: 1.0,
            last_info: None,
            gpu_pointer_shown: false,
            cursor_icon: egui::CursorIcon::Default,
            notice_due: None,
            #[cfg(unix)]
            overlay_rgba: None,
            #[cfg(unix)]
            overlay_dirty: false,
            last_frame: now,
            dirty: true,
            scratch_dividers: Vec::new(),
            scratch_pictures: Vec::new(),
            scratch_shown: Vec::new(),
            scratch_ui_blocked: Vec::new(),
            scratch_order: Vec::new(),
            scratch_fixed_res: Vec::new(),
            last_preset_dims: (0, 0),
            last_preset_slots: Vec::new(),
            last_preset_mask: 0,
        }
    }

    /// Opens Layout Studio over the live session with `slots`, initial `focus` pane,
    /// and initial controller snapshot `pad`.
    pub fn open(
        &mut self,
        slots: Vec<PaneSlot>,
        focus: usize,
        bounds: ScreenRect,
        overlay_scale: f32,
        pad: StudioPad,
    ) {
        self.active = true;
        self.slots = slots.clone();
        self.initial = slots;
        self.selected = focus.min(self.slots.len().saturating_sub(1));
        let mon_cap = self
            .last_info
            .as_ref()
            .map(|i| i.monitor_count.max(1).saturating_sub(1));
        self.active_monitor = self.slots.get(self.selected).map_or(0, |s| {
            let m = usize::from(s.monitor);
            mon_cap.map_or(m, |cap| m.min(cap))
        });
        self.drag = None;
        self.kbm.pointer_down = false;
        self.kbm.alt_down =
            input::allow_global_key_poll() && (input::alt_down() || desktop::key_down(0x12));
        self.kbm.esc_prev = input::global_esc_down();
        self.pad.prev = pad.buttons;
        self.pad.lt_prev = pad.lt;
        self.pad.rt_prev = pad.rt;
        self.pad.mode = PadMode::Browse;
        // Controller hints when a controller opened it (its button still down: the
        // overlay's Arrange panes pressed with it) or on Steam Deck / couch sessions,
        // else the pointer's (a keyboard shortcut, a click); a controller's first press
        // switches over (`update`).
        self.pad.using_pad = (pad.connected && pad.buttons != 0)
            || peerparty_rt::shell_state::is_couch_session()
            || peerparty_rt::steamos::is_steamos();
        self.pad.style = pad.style;
        self.pad.connected = pad.connected;
        self.pad.moving = false;
        self.pad.last_move_tick = Instant::now();
        self.last_info = None;
        self.gpu_pointer_shown = false;
        self.notice_due = None;
        self.repeat.reset();
        let w = (bounds.right - bounds.left).max(1) as usize;
        let h = (bounds.bottom - bounds.top).max(1) as usize;
        let ppp = scale_for(h as f32, overlay_scale);
        self.fit(w, h, ppp);
        self.cursor = pos2(w as f32 / 2.0 / ppp, h as f32 / 2.0 / ppp);
        self.dirty = true;
        #[cfg(unix)]
        {
            self.overlay_rgba = None;
            self.overlay_dirty = false;
        }
        self.render.invalidate();
    }

    /// Syncs held gamepad buttons while paused under a system overlay (Game Bar / SteamOS
    /// menu) so buttons held when dismissing the menu do not fire on resume.
    pub fn sync_pad_held(&mut self, buttons: u32) {
        self.pad.prev = buttons;
        self.repeat.reset();
    }

    /// Closes Layout Studio and hides its layered window.
    pub fn close(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        self.drag = None;
        self.kbm.pointer_down = false;
        self.pad.mode = PadMode::Browse;
        self.pad.moving = false;
        self.notice_due = None;
        #[cfg(unix)]
        {
            self.overlay_rgba = None;
            self.overlay_dirty = false;
        }
        if let Some(w) = self.window.as_mut() {
            w.hide();
        }
    }

    /// Marks Layout Studio dirty so the next tick redraws and re-arms the Linux overlay upload.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        #[cfg(unix)]
        {
            self.overlay_dirty = true;
        }
    }

    /// Updates `slots` externally (e.g. when a preset is applied).
    pub fn set_slots(&mut self, slots: Vec<PaneSlot>) {
        self.slots = slots;
        self.selected = self.selected.min(self.slots.len().saturating_sub(1));
        self.drag = None;
        self.notice_due = Some(Instant::now() + FIXED_RES_SETTLE);
        self.dirty = true;
    }

    /// Updates `slots` and resets the save baseline (`initial`) for session-only external
    /// layout changes (such as toggling or routing Companion Screen from the `Players` tab),
    /// so closing the Shell does not spuriously emit `StudioAction::Save` into `ui.json`.
    pub fn sync_external_slots(&mut self, slots: Vec<PaneSlot>) {
        self.initial = slots.clone();
        self.set_slots(slots);
    }

    /// Finalizes any active mouse drag, completing an in-progress swap cleanly (restoring
    /// pre-drag rect and `keep_picture` before swapping) and emitting `Commit`.
    pub(crate) fn finish_drag(&mut self, actions: &mut Vec<StudioAction>) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        match drag {
            DragMode::Move {
                pane,
                pane_rect,
                orig_keep_picture,
                swap_target: Some(other),
                ..
            } if other != pane
                && other < self.slots.len()
                && let Some(slot) = self.slots.get_mut(pane) =>
            {
                // Restore dragged pane's pre-drag rect & keep_picture, then swap slots (rect & z) cleanly.
                slot.rect = pane_rect;
                slot.keep_picture = orig_keep_picture;
                geometry::swap_slot_rects(&mut self.slots, pane, other);
                actions.push(StudioAction::Commit(self.slots.clone()));
            }
            _ => {
                actions.push(StudioAction::Commit(self.slots.clone()));
            }
        }
        self.dirty = true;
        true
    }

    /// Pending settle deadline for the fixed-resolution notice (used by `ShellUi` idle wakeups).
    pub fn notice_due(&self) -> Option<Instant> {
        self.notice_due
    }

    pub(crate) fn ensure_fonts(&mut self) {
        if !self.fonts {
            self.fonts = true;
            theme::install_fonts(&self.ctx);
        }
    }

    pub(crate) fn fit(&mut self, w: usize, h: usize, ppp: f32) {
        if (ppp - self.ppp).abs() > 0.001 || self.render.canvas.w != w || self.render.canvas.h != h
        {
            self.ppp = ppp;
            self.render.resize(w, h);
            self.render.invalidate();
            self.dirty = true;
            #[cfg(unix)]
            {
                self.overlay_rgba = None;
                self.overlay_dirty = false;
            }
        }
    }

    pub(crate) fn screen_points(&self) -> Vec2 {
        vec2(
            self.render.canvas.w as f32 / self.ppp,
            self.render.canvas.h as f32 / self.ppp,
        )
    }

    /// Updates the premultiplied RGBA8 snapshot in `dst` from the software canvas (used by
    /// the Linux Vulkan compositor to composite Layout Studio directly onto the swap chain),
    /// reusing the backing `Vec<u8>` via `Arc::get_mut` when uniquely owned.
    #[cfg(unix)]
    pub(crate) fn build_overlay_rgba(
        c: &peerparty_gfx::raster::Canvas,
        dst: &mut Option<std::sync::Arc<peerparty_gfx::vkblit::OverlayPixels>>,
    ) -> bool {
        if c.w == 0 || c.h == 0 || c.px.len() != c.w * c.h {
            *dst = None;
            return false;
        }
        let want_len = c.px.len() * 4;
        let fill = |rgba: &mut [u8], src: &[u32]| {
            for ([r_out, g_out, b_out, a_out], &px) in
                rgba.as_chunks_mut::<4>().0.iter_mut().zip(src.iter())
            {
                *b_out = (px & 0xff) as u8;
                *g_out = ((px >> 8) & 0xff) as u8;
                *r_out = ((px >> 16) & 0xff) as u8;
                *a_out = ((px >> 24) & 0xff) as u8;
            }
        };
        if let Some(arc) = dst.as_mut()
            && let Some(pixels) = std::sync::Arc::get_mut(arc)
        {
            pixels.width = c.w as u32;
            pixels.height = c.h as u32;
            if pixels.rgba.len() != want_len {
                pixels.rgba.resize(want_len, 0);
            }
            fill(&mut pixels.rgba, &c.px);
            return true;
        }
        let mut rgba = vec![0u8; want_len];
        fill(&mut rgba, &c.px);
        *dst = Some(std::sync::Arc::new(peerparty_gfx::vkblit::OverlayPixels {
            width: c.w as u32,
            height: c.h as u32,
            rgba,
        }));
        true
    }

    /// Returns the cached premultiplied RGBA8 overlay pixels only when the software canvas
    /// was redrawn or invalidated since the last call, avoiding per-tick CPU swizzling and
    /// full-screen Vulkan re-uploads while idle on Linux/SteamOS.
    #[cfg(unix)]
    pub fn take_overlay_pixels(
        &mut self,
    ) -> Option<std::sync::Arc<peerparty_gfx::vkblit::OverlayPixels>> {
        if !self.overlay_dirty {
            return None;
        }
        self.overlay_dirty = false;
        self.overlay_rgba.clone()
    }

    /// Runs one interactive tick of Layout Studio for the Win32 layered overlay window
    /// fallback (CPU software rasterization). See [`Self::tick_gpu`] for native GPU
    /// compositing on the swap chain.
    pub fn tick(
        &mut self,
        bounds: ScreenRect,
        overlay_scale: f32,
        time: f64,
        pad: StudioPad,
        info: &StudioInfo,
    ) -> Vec<StudioAction> {
        let (actions, _) = self.tick_inner(bounds, overlay_scale, time, pad, info, false);
        actions
    }

    /// GPU-composited Layout Studio tick: tessellates directly to `(EguiLayer, TexturesDelta)`
    /// for zero-copy HDR-aware rendering on the compositor swap chain.
    pub fn tick_gpu(
        &mut self,
        bounds: ScreenRect,
        overlay_scale: f32,
        time: f64,
        pad: StudioPad,
        info: &StudioInfo,
    ) -> (
        Vec<StudioAction>,
        Option<(peerparty_gfx::gpu_egui::EguiLayer, egui::TexturesDelta)>,
    ) {
        self.tick_inner(bounds, overlay_scale, time, pad, info, true)
    }
}

impl Default for LayoutStudio {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::session::NormRect;

    #[test]
    fn open_clamps_active_monitor_when_last_info_knows_monitor_count() {
        let mut studio = LayoutStudio::new();
        studio.last_info = Some(StudioInfo {
            players: Vec::new(),
            screen: (1280, 720),
            monitor_count: 2,
            keyboard: None,
            zoomed: None,
            sync: crate::types::StudioSync::default(),
            pictures: Vec::new(),
        });
        let slots = vec![PaneSlot {
            monitor: 5,
            ..PaneSlot::new(NormRect::clamped(0, 0, 10_000, 10_000))
        }];
        let bounds = ScreenRect {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        };
        studio.open(slots, 0, bounds, 1.0, StudioPad::default());
        assert_eq!(studio.active_monitor, 1);
    }
}
