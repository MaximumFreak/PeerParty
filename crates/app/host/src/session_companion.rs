//! Session-host bridge for Companion Screen virtual display streaming, frame tapping,
//! dynamic viewport resizing, atomic `InputHub` remote-input overlay, and rumble feedback.

use std::sync::Arc;
use std::time::{Duration, Instant};

use peerparty_companion::{
    CompanionConfig, CompanionEvent, CompanionServer, CompanionStatus, QualityPreset, RumbleCommand,
};
use peerparty_input::input_hub::RemoteInputOverlay;
use peerparty_protocol::session::{LayoutPreset, PaneSlot};
use peerparty_rt::display::MonitorBounds;

use crate::compositor::CompositorWindow;
use crate::instance::InstanceConn;
use peerparty_shell_ui::ShellCompanionView;

/// Error returned when starting the Companion Screen server fails.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CompanionStartError {
    /// Binding or starting the underlying [`CompanionServer`] failed.
    #[error("failed to start Companion Screen server: {0}")]
    Server(#[source] std::io::Error),
}

/// Owns the running [`CompanionServer`] for a split-screen session and synchronizes it
/// with [`CompositorWindow`] and [`InstanceConn`].
#[derive(Default)]
pub(crate) struct CompanionHostState {
    server: Option<CompanionServer>,
    last_pane: Option<usize>,
    last_surface_gen: u32,
    last_owns_pane: bool,
    active_rumble: (u16, u16),
    active_rumble_pane: Option<usize>,
    last_rumble_refresh: Option<Instant>,
    last_view_bump: Option<Instant>,
    status_rev: u64,
}

impl CompanionHostState {
    /// Returns a monotonic counter bumped on every remote Companion gamepad / touch-pad update
    /// so `SessionHost::step()` wakes directly into `pad_tick()` without waiting for a full tick.
    pub(crate) fn pad_seq(&self) -> u32 {
        self.server
            .as_ref()
            .map_or(0, |srv| srv.input_state().pad_seq())
    }

    /// Synchronously releases Companion's active `FrameTap` ring ownership before
    /// `CompositorWindow::sync_instances()` hands any pane back to Monitor 0 (covering
    /// Layout Studio `Commit`/`Preset`/`Save`, `Ctrl+Alt+L`, monitor changes, and swaps
    /// onto an unready pane).
    pub(crate) fn release_stale_source(
        &mut self,
        compositor: &CompositorWindow,
        instances: &[InstanceConn],
    ) {
        let Some(srv) = self.server.as_ref() else {
            return;
        };
        let Some(prev) = self.last_pane else {
            return;
        };
        let target_pane = compositor
            .companion_panes()
            .into_iter()
            .find(|&i| instances.get(i).is_some_and(|inst| !inst.is_gone()));
        if target_pane != Some(prev) {
            srv.set_source(None);
            self.last_pane = None;
            self.last_surface_gen = 0;
            self.last_owns_pane = false;
        }
    }

    /// Returns a monotonic revision counter bumped when Companion Screen state changes.
    pub(crate) fn view_rev(&self) -> u64 {
        self.status_rev
    }

    /// Starts the Companion Screen streaming server, attaches its virtual display to
    /// `compositor`, and optionally routes Player 2 onto it immediately for zero-friction UX.
    pub(crate) fn start(
        &mut self,
        compositor: Option<&mut CompositorWindow>,
        game_title: &str,
        auto_place_p2: bool,
    ) -> Result<CompanionStatus, CompanionStartError> {
        if let Some(srv) = self.server.as_ref() {
            return Ok(srv.status());
        }
        let default_size = companion_default_size();
        let cfg = CompanionConfig {
            game_title: game_title.to_string(),
            default_size,
            ..Default::default()
        };
        let srv = CompanionServer::start(cfg).map_err(CompanionStartError::Server)?;
        srv.set_input_wake(Some(Arc::new(peerparty_display::desktop::notify_input)));
        srv.set_logger(Some(Arc::new(peerparty_rt::logging::shell_note)));
        let status = srv.status();
        if let Some(c) = compositor {
            let bounds = companion_virtual_bounds(default_size.0, default_size.1);
            let cm = c.attach_companion_monitor(bounds, status.refresh_hz);
            if auto_place_p2 && c.panes().len() >= 2 && c.companion_panes().is_empty() {
                let mut slots = c.slots().to_vec();
                peerparty_layout::move_pane_to_monitor(&mut slots, 1, cm, c.monitors().len());
                c.set_zoomed(false);
                c.set_layout(LayoutPreset::Slots(slots));
            }
        }
        peerparty_rt::logging::shell_note(&format!(
            "companion: started Companion Screen server on port {}",
            status.port
        ));
        self.server = Some(srv);
        self.last_pane = None;
        self.last_surface_gen = 0;
        self.last_owns_pane = false;
        self.active_rumble = (0, 0);
        self.active_rumble_pane = None;
        self.last_rumble_refresh = None;
        self.status_rev = self.status_rev.wrapping_add(1);
        Ok(status)
    }

    /// Stops the Companion Screen streaming server and rescues any panes hosted on its
    /// virtual display cleanly back onto Monitor 0.
    pub(crate) fn stop(&mut self, compositor: Option<&mut CompositorWindow>) {
        if let Some(srv) = self.server.take() {
            // Drop `srv` first so the active streaming session releases its `FrameTap` ring
            // synchronously before `detach_companion_monitor()` hands panes back to Monitor 0.
            drop(srv);
            peerparty_rt::logging::shell_note("companion: stopped Companion Screen server");
            if let Some(c) = compositor {
                c.detach_companion_monitor();
            }
            self.last_pane = None;
            self.last_surface_gen = 0;
            self.last_owns_pane = false;
            self.active_rumble = (0, 0);
            self.active_rumble_pane = None;
            self.last_rumble_refresh = None;
            self.status_rev = self.status_rev.wrapping_add(1);
        }
    }

    /// Updates QR code HTTPS preference.
    pub(crate) fn set_prefer_https(&mut self, on: bool) {
        if let Some(srv) = self.server.as_ref() {
            srv.set_prefer_https(on);
            self.status_rev = self.status_rev.wrapping_add(1);
        }
    }

    /// Updates streaming latency/quality preset.
    pub(crate) fn set_quality(&mut self, preset: &str) {
        if let (Some(srv), Some(p)) = (self.server.as_ref(), QualityPreset::parse(preset)) {
            srv.set_preset(p);
            self.status_rev = self.status_rev.wrapping_add(1);
        }
    }

    /// Enables or disables remote companion input forwarding into `InputHub`.
    pub(crate) fn set_input_enabled(&mut self, on: bool) {
        if let Some(srv) = self.server.as_ref() {
            srv.set_input_enabled(on);
            self.status_rev = self.status_rev.wrapping_add(1);
        }
    }

    /// Disconnects the currently paired companion browser cleanly.
    pub(crate) fn disconnect_client(&mut self) {
        if let Some(srv) = self.server.as_ref() {
            srv.disconnect_client();
            self.status_rev = self.status_rev.wrapping_add(1);
        }
    }

    /// Moves player pane `pane` directly onto the Companion Screen virtual display,
    /// swapping any existing Companion pane back onto `pane`'s previous monitor (or Monitor 0)
    /// so the single-stream Companion display never hides panes or empties a physical display.
    pub(crate) fn move_pane_to_companion(
        &mut self,
        pane: usize,
        compositor: Option<&mut CompositorWindow>,
    ) -> bool {
        let Some(c) = compositor else {
            return false;
        };
        let Some(cm) = c.companion_monitor() else {
            return false;
        };
        let mon_count = c.monitors().len();
        if pane >= c.slots().len() || mon_count < 2 {
            return false;
        }
        let old_mon = c.pane_monitor(pane);
        let existing_on_cm: Vec<usize> = (0..c.slots().len())
            .filter(|&i| i != pane && c.pane_monitor(i) == cm)
            .collect();
        if old_mon == cm && existing_on_cm.is_empty() {
            return false;
        }
        if self.last_pane.is_some()
            && self.last_pane != Some(pane)
            && let Some(srv) = self.server.as_ref()
        {
            srv.set_source(None);
            self.last_pane = None;
            self.last_surface_gen = 0;
            self.last_owns_pane = false;
        }
        let mut slots = c.slots().to_vec();
        if old_mon != cm {
            peerparty_layout::move_pane_to_monitor(&mut slots, pane, cm, mon_count);
        }
        let evict_dest = if old_mon != cm { old_mon } else { 0 };
        for other in existing_on_cm {
            peerparty_layout::move_pane_to_monitor(&mut slots, other, evict_dest, mon_count);
        }
        c.set_zoomed(false);
        c.set_layout(LayoutPreset::Slots(slots));
        self.status_rev = self.status_rev.wrapping_add(1);
        true
    }

    /// Moves player pane `pane` from the Companion Screen back onto Monitor 0.
    /// Synchronously releases Companion's active `RingBlock` ownership before Monitor 0 adopts it.
    pub(crate) fn move_pane_to_primary(
        &mut self,
        pane: usize,
        compositor: Option<&mut CompositorWindow>,
    ) -> bool {
        let Some(c) = compositor else {
            return false;
        };
        if pane >= c.slots().len() {
            return false;
        }
        if let Some(srv) = self.server.as_ref() {
            srv.set_source(None);
        }
        let mut slots = c.slots().to_vec();
        peerparty_layout::move_pane_to_monitor(&mut slots, pane, 0, c.monitors().len());
        c.set_zoomed(false);
        c.set_layout(LayoutPreset::Slots(slots));
        self.last_pane = None;
        self.last_surface_gen = 0;
        self.last_owns_pane = false;
        self.status_rev = self.status_rev.wrapping_add(1);
        true
    }

    /// Drains Companion Screen connection/resize events, updates virtual monitor geometry,
    /// and keeps the active pane's frame tap bound to the encoder thread.
    /// Returns `true` when compositor panes need to be re-synced to game processes.
    pub(crate) fn tick(
        &mut self,
        mut compositor: Option<&mut CompositorWindow>,
        instances: &[InstanceConn],
    ) -> bool {
        let Some(srv) = self.server.as_ref() else {
            return false;
        };
        let mut panes_stale = false;
        for ev in srv.drain_events() {
            self.status_rev = self.status_rev.wrapping_add(1);
            match ev {
                CompanionEvent::Connected {
                    device,
                    width,
                    height,
                    refresh_hz,
                } => {
                    peerparty_rt::logging::shell_note(&format!(
                        "companion: device '{device}' connected ({width}x{height} @{refresh_hz}Hz)"
                    ));
                    if let Some(c) = compositor.as_deref_mut()
                        && c.update_companion_monitor(
                            companion_virtual_bounds(width, height),
                            refresh_hz,
                        )
                    {
                        panes_stale = true;
                    }
                }
                CompanionEvent::Resized {
                    width,
                    height,
                    refresh_hz,
                } => {
                    if let Some(c) = compositor.as_deref_mut()
                        && c.update_companion_monitor(
                            companion_virtual_bounds(width, height),
                            refresh_hz,
                        )
                    {
                        panes_stale = true;
                    }
                }
                CompanionEvent::Disconnected => {
                    self.active_rumble = (0, 0);
                    self.active_rumble_pane = None;
                    self.last_rumble_refresh = None;
                    peerparty_rt::logging::shell_note("companion: device disconnected");
                }
            }
        }

        // Keep the encoder's frame source synced to the first live pane on the Companion monitor.
        // Always release a stale pane immediately even if the new target pane is not yet ready.
        if let Some(c) = compositor.as_deref() {
            let target_pane = c
                .companion_panes()
                .into_iter()
                .find(|&i| instances.get(i).is_some_and(|inst| !inst.is_gone()));
            if self.last_pane.is_some() && target_pane != self.last_pane {
                srv.set_source(None);
                self.last_pane = None;
                self.last_surface_gen = 0;
                self.last_owns_pane = false;
            }
            let cur_gen = target_pane
                .and_then(|i| instances.get(i))
                .and_then(|inst| inst.surface.as_ref())
                .map_or(0, |s| s.generation);
            let src = target_pane.and_then(|p| c.companion_source_for(p));
            let cur_owns = src.as_ref().is_some_and(|s| s.owns_pane);
            if (target_pane != self.last_pane
                || cur_gen != self.last_surface_gen
                || cur_owns != self.last_owns_pane)
                && (src.is_some() || target_pane.is_none())
            {
                srv.set_source(src);
                self.last_pane = target_pane;
                self.last_surface_gen = cur_gen;
                self.last_owns_pane = cur_owns;
            }
        }

        // Refresh telemetry view roughly 2 Hz while a device is actively streaming.
        if self
            .last_view_bump
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
        {
            self.last_view_bump = Some(Instant::now());
            if srv.status().connected {
                self.status_rev = self.status_rev.wrapping_add(1);
            }
        }

        panes_stale
    }

    /// Samples an atomic [`RemoteInputOverlay`] for `InputHub` so remote gamepad, touch,
    /// keyboard, and mouse state merge once *before* SHM publication (and survive fast-path ticks).
    pub(crate) fn remote_overlay(
        &self,
        compositor: Option<&CompositorWindow>,
        instances: &[InstanceConn],
    ) -> Option<RemoteInputOverlay> {
        let srv = self.server.as_ref()?;
        let remote = srv.input_state().snapshot();
        if !remote.any_active {
            return None;
        }
        let c = compositor?;
        let target_pane = c
            .companion_panes()
            .into_iter()
            .find(|&i| instances.get(i).is_some_and(|inst| !inst.is_gone()))?;
        Some(RemoteInputOverlay {
            instance: target_pane,
            pad: remote.pad,
            mouse: remote.mouse,
            keyboard: remote.keyboard,
        })
    }

    /// Polls lock-free in-game virtual-pad rumble from the Companion pane's `CursorChannel`
    /// (`XInputSetState`) and queues it for delivery over WebSocket to the companion controller.
    /// Periodically refreshes non-zero rumble so sustained vibrations do not cut off early,
    /// and immediately stops rumble when the pane exits, switches, or is blocked by UI.
    pub(crate) fn poll_game_rumble(
        &mut self,
        compositor: Option<&CompositorWindow>,
        instances: &mut [InstanceConn],
        ui_blocked: &[bool],
    ) {
        let Some(srv) = self.server.as_ref() else {
            self.active_rumble = (0, 0);
            self.active_rumble_pane = None;
            return;
        };
        let target_pane = compositor.and_then(|c| {
            c.companion_panes()
                .into_iter()
                .find(|&i| instances.get(i).is_some_and(|inst| !inst.is_gone()))
        });
        let blocked = target_pane.is_some_and(|p| ui_blocked.get(p).copied().unwrap_or(false));
        let stop_needed = self.active_rumble != (0, 0)
            && (target_pane.is_none() || blocked || target_pane != self.active_rumble_pane);
        if stop_needed {
            self.active_rumble = (0, 0);
            self.active_rumble_pane = target_pane;
            self.last_rumble_refresh = None;
            srv.input_state().push_rumble(RumbleCommand {
                low_freq: 0,
                high_freq: 0,
                duration_ms: 0,
            });
        }
        let Some(target_pane) = target_pane else {
            self.active_rumble_pane = None;
            return;
        };
        if blocked {
            return;
        }
        if let Some(inst) = instances.get_mut(target_pane)
            && let Some(block) = inst.input.as_mut()
            && let Some((low_freq, high_freq)) = block.poll_virtual_rumble()
        {
            self.active_rumble = (low_freq, high_freq);
            self.active_rumble_pane = Some(target_pane);
            self.last_rumble_refresh = Some(Instant::now());
            let duration_ms = if low_freq == 0 && high_freq == 0 {
                0
            } else {
                1000
            };
            srv.input_state().push_rumble(RumbleCommand {
                low_freq,
                high_freq,
                duration_ms,
            });
            return;
        }
        let (low_freq, high_freq) = self.active_rumble;
        if (low_freq != 0 || high_freq != 0)
            && self
                .last_rumble_refresh
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(600))
        {
            self.last_rumble_refresh = Some(Instant::now());
            srv.input_state().push_rumble(RumbleCommand {
                low_freq,
                high_freq,
                duration_ms: 1000,
            });
        }
    }

    /// Forwards a subtle Shell UI haptic pulse to the companion controller when connected.
    pub(crate) fn push_ui_haptic(&self, haptic: peerparty_input::pad::Haptic) {
        let Some(srv) = self.server.as_ref() else {
            return;
        };
        if !srv.input_state().has_remote_gamepad() {
            return;
        }
        let (duration_ms, low_freq, high_freq) = haptic.params();
        srv.input_state().push_rumble(RumbleCommand {
            low_freq,
            high_freq,
            duration_ms,
        });
    }

    /// Builds a lightweight [`ShellCompanionView`] snapshot for the Unified Shell UI.
    pub(crate) fn ui_view(&self, compositor: Option<&CompositorWindow>) -> ShellCompanionView {
        let Some(srv) = self.server.as_ref() else {
            return ShellCompanionView::default();
        };
        let st = srv.status();
        ShellCompanionView {
            active: st.active,
            qr_url: st.qr_url().to_string(),
            prefer_https: st.prefer_https,
            pin: st.pin,
            preset: st.preset.as_str().to_string(),
            input_enabled: st.input_enabled,
            connected: st.connected,
            device_name: st.device_name,
            viewport: st.viewport,
            refresh_hz: st.refresh_hz,
            codec: st.codec.label().to_string(),
            encoder: st.encoder_name,
            renderer: st.client_renderer,
            rtt_ms: st.telemetry.rtt_ms,
            fps: st.telemetry.fps,
            wire_kbps: st.telemetry.wire_kbps,
            has_remote_gamepad: st.has_remote_gamepad,
            monitor_index: compositor.and_then(CompositorWindow::companion_monitor),
            assigned_panes: compositor
                .map(CompositorWindow::companion_panes)
                .unwrap_or_default(),
        }
    }
}

/// Dispatches Companion Screen `ShellAction`s on `SessionHost`.
pub(crate) fn apply_shell_action(
    host: &mut crate::SessionHost,
    act: peerparty_shell_ui::ShellAction,
) {
    use peerparty_shell_ui::ShellAction;
    match act {
        ShellAction::ToggleCompanion(on) => {
            if on {
                let title = host.lifecycle.game_title.clone();
                match host.companion.start(host.compositor.as_mut(), &title, true) {
                    Ok(st) => {
                        host.lifecycle.panes_stale = true;
                        host.shell.bump_external_view();
                        if let Some(c) = host.compositor.as_ref() {
                            host.shell.ui.studio.sync_external_slots(c.slots().to_vec());
                        }
                        host.shell.ui.show_toast(
                            peerparty_rt::t!("companion.toast_started", pin = st.pin),
                            peerparty_ui_kit::theme::GOOD,
                        );
                    }
                    Err(err) => {
                        host.shell
                            .ui
                            .show_toast(err.to_string(), peerparty_ui_kit::theme::WARN);
                    }
                }
            } else {
                let was_on_companion = host
                    .compositor
                    .as_ref()
                    .is_some_and(|c| c.is_companion_monitor(host.shell.ui.studio.active_monitor));
                host.companion.stop(host.compositor.as_mut());
                host.input.hub.set_remote_overlay(None);
                host.lifecycle.panes_stale = true;
                host.shell.bump_external_view();
                if let Some(c) = host.compositor.as_mut() {
                    let mon_count = c.monitors().len();
                    host.shell.ui.studio.sync_external_slots(c.slots().to_vec());
                    let host_mon = host
                        .shell
                        .monitor
                        .unwrap_or(0)
                        .min(mon_count.saturating_sub(1));
                    let next_mon =
                        if was_on_companion || host.shell.ui.studio.active_monitor >= mon_count {
                            host_mon
                        } else {
                            host.shell.ui.studio.active_monitor
                        };
                    host.shell.ui.studio.active_monitor = next_mon;
                    host.shell.ui.studio.sync_selected_to_monitor(mon_count);
                    if host.shell.ui.is_visible() {
                        c.set_stage_monitor_on(
                            host_mon,
                            (next_mon != host_mon).then_some(next_mon),
                            &host.instances,
                        );
                    }
                }
                host.shell.ui.show_toast(
                    peerparty_rt::t!("companion.toast_stopped"),
                    peerparty_ui_kit::theme::ACCENT_HI,
                );
            }
        }
        ShellAction::SetCompanionHttps(on) => {
            host.companion.set_prefer_https(on);
            host.shell.bump_external_view();
        }
        ShellAction::SetCompanionQuality(preset) => {
            host.companion.set_quality(&preset);
            host.shell.bump_external_view();
        }
        ShellAction::SetCompanionInputEnabled(on) => {
            host.companion.set_input_enabled(on);
            host.shell.bump_external_view();
        }
        ShellAction::DisconnectCompanion => {
            host.companion.disconnect_client();
            host.input.hub.set_remote_overlay(None);
            host.shell.bump_external_view();
        }
        ShellAction::MovePaneToCompanion(pane) => {
            if host
                .companion
                .move_pane_to_companion(pane, host.compositor.as_mut())
            {
                host.lifecycle.panes_stale = true;
                host.shell.bump_external_view();
                if let Some(c) = host.compositor.as_ref() {
                    host.shell.ui.studio.sync_external_slots(c.slots().to_vec());
                }
                host.shell.ui.show_toast(
                    peerparty_rt::t!("companion.toast_moved", n = pane + 1),
                    peerparty_ui_kit::theme::GOOD,
                );
            }
        }
        ShellAction::MovePaneFromCompanion(pane) => {
            if host
                .companion
                .move_pane_to_primary(pane, host.compositor.as_mut())
            {
                host.lifecycle.panes_stale = true;
                host.shell.bump_external_view();
                if let Some(c) = host.compositor.as_ref() {
                    host.shell.ui.studio.sync_external_slots(c.slots().to_vec());
                }
            }
        }
        ShellAction::CopyCompanionUrl(_url) => {
            host.shell.ui.show_toast(
                peerparty_rt::t!("companion.copy_url"),
                peerparty_ui_kit::theme::GOOD,
            );
        }
        _ => {}
    }
}

/// Default virtual Companion Screen resolution (`1280×720` on SteamOS, `1920×1080` elsewhere).
pub fn companion_default_size() -> (u32, u32) {
    if peerparty_rt::steamos::is_steamos() {
        (1280, 720)
    } else {
        (1920, 1080)
    }
}

/// Default virtual Companion Screen bounds (kept well within signed 16-bit Win32 coordinates).
pub fn companion_virtual_bounds(width: u32, height: u32) -> MonitorBounds {
    // Keep virtual X well within signed 16-bit Win32 coordinates (`i16::MAX = 32_767`).
    MonitorBounds {
        x: 16_384,
        y: 0,
        width: width.max(320),
        height: height.max(240),
        dpi: 96,
    }
}

/// Computes the effective `(monitors, slots)` used to size initial split-screen game
/// processes before `SessionHost` opens. When `companion` is enabled and `count >= 2`,
/// appends the virtual Companion Screen display, remaps any out-of-range custom slots onto
/// it, enforces single-pane Companion ownership, and applies `auto_place_p2` so initial
/// `PEERPARTY_INSTANCE` dimensions match the live post-attach layout 1:1.
pub fn resolve_initial_launch_layout(
    layout: &LayoutPreset,
    physical_monitors: &[MonitorBounds],
    count: usize,
    companion: bool,
) -> (Vec<MonitorBounds>, Vec<PaneSlot>) {
    let mut monitors = if physical_monitors.is_empty() {
        vec![MonitorBounds::primary()]
    } else {
        physical_monitors.to_vec()
    };
    if !companion || count < 2 {
        let slots = layout.to_slots_for(count, monitors.len());
        return (monitors, slots);
    }
    let cm = monitors.len();
    let (dw, dh) = companion_default_size();
    monitors.push(companion_virtual_bounds(dw, dh));
    let eff_layout = match layout {
        LayoutPreset::Slots(raw) => {
            let remapped = raw
                .iter()
                .map(|s| {
                    let mut s = *s;
                    if usize::from(s.monitor) >= cm {
                        s.monitor = cm as u8;
                    }
                    s
                })
                .collect();
            LayoutPreset::Slots(remapped)
        }
        other => other.clone(),
    };
    let mut slots = eff_layout.to_slots_for(count, monitors.len());
    CompositorWindow::enforce_single_companion_pane(&mut slots, cm, monitors.len());
    if !slots.iter().any(|s| usize::from(s.monitor) == cm) {
        peerparty_layout::move_pane_to_monitor(&mut slots, 1, cm, monitors.len());
    }
    (monitors, slots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::session::NormRect;

    fn mon_1080() -> MonitorBounds {
        MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        }
    }

    #[test]
    fn move_pane_to_companion_swaps_existing_pane_to_keep_monitor_0_populated() {
        let mut c = CompositorWindow::new(LayoutPreset::MultiMonitor, mon_1080(), 2);
        let cm = c.attach_companion_monitor(companion_virtual_bounds(1920, 1080), 60);
        assert_eq!(cm, 1);
        assert_eq!(c.pane_monitor(0), 0);
        assert_eq!(c.pane_monitor(1), 1);

        // Switching Companion from P2 -> P1 swaps P2 onto Monitor 0 and keeps both full-screen.
        let mut state = CompanionHostState::default();
        assert!(state.move_pane_to_companion(0, Some(&mut c)));
        assert_eq!(c.pane_monitor(0), 1);
        assert_eq!(c.pane_monitor(1), 0);
        assert_eq!(c.companion_panes(), vec![0]);
        assert_eq!(c.slots()[0].rect, NormRect::FULL);
        assert_eq!(c.slots()[1].rect, NormRect::FULL);

        // Moving the pane already alone on Companion is a no-op.
        assert!(!state.move_pane_to_companion(0, Some(&mut c)));
    }

    #[test]
    fn multimonitor_4p_with_companion_caps_companion_to_one_pane() {
        let mut c = CompositorWindow::new(LayoutPreset::MultiMonitor, mon_1080(), 4);
        let cm = c.attach_companion_monitor(companion_virtual_bounds(1920, 1080), 60);
        assert_eq!(cm, 1);
        let on_cm = c.companion_panes();
        assert_eq!(on_cm.len(), 1, "Companion must host at most 1 pane");
        assert_eq!(c.slots()[on_cm[0]].rect, NormRect::FULL);
        let on_phys = (0..4).filter(|&i| c.pane_monitor(i) == 0).count();
        assert_eq!(on_phys, 3, "remaining 3 panes stay visible on Monitor 0");
    }

    #[test]
    fn attach_companion_remaps_docked_custom_slots_preserving_player_and_geometry() {
        // 3P docked Deck layout: P1+P2 on Deck (0), P3 on Companion (saved at m=2).
        let custom_rect = NormRect::clamped(500, 500, 9000, 9000);
        let s0 = PaneSlot::new(NormRect::clamped(0, 0, 5000, 10_000));
        let s1 = PaneSlot::new(NormRect::clamped(5000, 0, 5000, 10_000));
        let mut s2 = PaneSlot::new(custom_rect);
        s2.monitor = 2;
        let mut c = CompositorWindow::new(LayoutPreset::Slots(vec![s0, s1, s2]), mon_1080(), 3);
        let cm = c.attach_companion_monitor(companion_virtual_bounds(1280, 720), 60);
        assert_eq!(cm, 1);
        assert_eq!(c.pane_monitor(0), 0);
        assert_eq!(c.pane_monitor(1), 0);
        assert_eq!(c.pane_monitor(2), cm);
        assert_eq!(c.companion_panes(), vec![2]);
        assert_eq!(c.slots()[2].rect, custom_rect);

        // 2P docked Deck layout with P1 on Companion (m=2) and P2 on Deck (m=0).
        let mut p1 = PaneSlot::new(custom_rect);
        p1.monitor = 2;
        let p2 = PaneSlot::new(NormRect::FULL);
        let mut c2 = CompositorWindow::new(LayoutPreset::Slots(vec![p1, p2]), mon_1080(), 2);
        let cm2 = c2.attach_companion_monitor(companion_virtual_bounds(1280, 720), 60);
        assert_eq!(c2.pane_monitor(0), cm2);
        assert_eq!(c2.pane_monitor(1), 0);
        assert_eq!(c2.slots()[0].rect, custom_rect);
    }

    #[test]
    fn resolve_initial_launch_layout_avoids_half_screen_spawn_under_companion() {
        let phys = [mon_1080()];
        let (mons, slots) =
            resolve_initial_launch_layout(&LayoutPreset::MultiMonitor, &phys, 2, true);
        assert_eq!(mons.len(), 2);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].monitor, 0);
        assert_eq!(slots[0].rect, NormRect::FULL);
        assert_eq!(slots[1].monitor, 1);
        assert_eq!(slots[1].rect, NormRect::FULL);

        // 4P MultiMonitor + Companion caps Companion to 1 pane at spawn too.
        let (_, slots4) =
            resolve_initial_launch_layout(&LayoutPreset::MultiMonitor, &phys, 4, true);
        assert_eq!(slots4.iter().filter(|s| s.monitor == 1).count(), 1);
        assert_eq!(slots4.iter().filter(|s| s.monitor == 0).count(), 3);

        // Horizontal + Companion auto-places P2 on Companion so Copy 0 spawns full-screen.
        let (_, slots_h) = resolve_initial_launch_layout(&LayoutPreset::Horizontal, &phys, 2, true);
        assert_eq!(slots_h[0].monitor, 0);
        assert_eq!(slots_h[0].rect, NormRect::FULL);
        assert_eq!(slots_h[1].monitor, 1);
        assert_eq!(slots_h[1].rect, NormRect::FULL);

        // Docked custom P1@2, P2@0 remaps P1 to cm=1 without auto_place_p2 overwriting it.
        let mut p1 = PaneSlot::new(NormRect::FULL);
        p1.monitor = 2;
        let p2 = PaneSlot::new(NormRect::FULL);
        let (_, slots_c) =
            resolve_initial_launch_layout(&LayoutPreset::Slots(vec![p1, p2]), &phys, 2, true);
        assert_eq!(slots_c[0].monitor, 1);
        assert_eq!(slots_c[1].monitor, 0);
    }

    #[test]
    fn recompute_syncs_slots_layout_so_detach_keeps_evicted_pane_on_physical_m1() {
        // 3P on 2 physical monitors (M0, M1) + Companion (cm=2):
        // Slots([P1@0, P2@2, P3@2]) -> recompute evicts P3 onto physical M1 (least populated).
        // Detaching Companion must rescue only P2 to M0 and leave P3 intact on physical M1.
        let m0 = mon_1080();
        let m1 = MonitorBounds {
            x: 1920,
            ..mon_1080()
        };
        let s0 = PaneSlot::new(NormRect::FULL);
        let mut s1 = PaneSlot::new(NormRect::FULL);
        s1.monitor = 2;
        let mut s2 = PaneSlot::new(NormRect::FULL);
        s2.monitor = 2;
        let mut c =
            CompositorWindow::new_multi(LayoutPreset::Slots(vec![s0, s1, s2]), vec![m0, m1], 3);
        let cm = c.attach_companion_monitor(companion_virtual_bounds(1920, 1080), 60);
        assert_eq!(cm, 2);
        assert_eq!(c.pane_monitor(0), 0);
        assert_eq!(c.pane_monitor(1), 2);
        assert_eq!(c.pane_monitor(2), 1, "P3 evicted to physical M1");

        assert!(c.detach_companion_monitor());
        assert_eq!(c.pane_monitor(0), 0);
        assert_eq!(c.pane_monitor(1), 0, "P2 rescued from Companion to M0");
        assert_eq!(
            c.pane_monitor(2),
            1,
            "P3 on physical M1 must not be falsely rescued to M0"
        );
    }

    #[test]
    fn studio_commit_and_preset_sync_companion_swap_and_players_tab_never_arms_save() {
        use crate::session_actions;
        use crate::session_tests::multi_monitor_session;
        use peerparty_layout::{StudioAction, StudioSync};
        use peerparty_shell_ui::{ShellAction, ShellTab};

        let mut host = multi_monitor_session();
        host.shell.monitor = Some(0);
        let init_slots = host.compositor.as_ref().unwrap().slots().to_vec();
        host.shell.ui.open(
            ShellTab::Players,
            peerparty_shell_ui::ShellOpenArgs {
                slots: init_slots,
                sync: StudioSync::Full,
                animations: false,
                screen_px: (1920, 1080),
                dpi_scale: 1.0,
                overlay_scale: 1.0,
                cursor_rel_px: None,
                initial_pad: 0,
                show_pointer: true,
            },
        );

        // 1. Toggling Companion ON and moving P1 in the Players tab must NOT arm StudioAction::Save.
        apply_shell_action(&mut host, ShellAction::ToggleCompanion(true));
        let cm = host
            .compositor
            .as_ref()
            .unwrap()
            .companion_monitor()
            .expect("companion attached");
        apply_shell_action(&mut host, ShellAction::MovePaneToCompanion(0));
        assert!(
            host.shell.ui.studio.save_actions().is_empty(),
            "session-only Companion actions must not arm ui.json save on Shell close"
        );
        assert_eq!(host.compositor.as_ref().unwrap().pane_monitor(0), cm);

        // 2. In Layout Studio, moving higher-index P2 (pane 1) onto `cm` while P1 (pane 0) is on `cm`
        // must swap P1 off `cm` onto P2's old monitor AND sync Studio's slots to match compositor.
        let mut studio_slots = host.compositor.as_ref().unwrap().slots().to_vec();
        let p2_old_mon = host.compositor.as_ref().unwrap().pane_monitor(1);
        peerparty_layout::move_pane_to_monitor(
            &mut studio_slots,
            1,
            cm,
            host.compositor.as_ref().unwrap().monitors().len(),
        );
        host.shell.ui.studio.set_slots(studio_slots.clone());
        session_actions::apply_studio_action(&mut host, StudioAction::Commit(studio_slots));
        let c = host.compositor.as_ref().unwrap();
        assert_eq!(
            c.pane_monitor(1),
            cm,
            "higher-index P2 must land on Companion"
        );
        assert_eq!(
            c.pane_monitor(0),
            p2_old_mon,
            "previous P1 swapped to P2's old monitor"
        );
        assert_eq!(c.slots()[1].rect, NormRect::FULL);
        assert_eq!(
            host.shell.ui.studio.slots,
            c.slots(),
            "Layout Studio slots stay synced with enforced compositor slots"
        );

        // 3. Applying MultiMonitor preset syncs enforced slots back into Layout Studio.
        session_actions::apply_studio_action(
            &mut host,
            StudioAction::Preset(LayoutPreset::MultiMonitor),
        );
        assert_eq!(
            host.shell.ui.studio.slots,
            host.compositor.as_ref().unwrap().slots()
        );

        // Clean shutdown of test server.
        apply_shell_action(&mut host, ShellAction::ToggleCompanion(false));
        assert!(host.shell.ui.studio.save_actions().is_empty());

        // 4. 4P MultiMonitor enforced with Companion still recognizes the built-in "monitors" preset.
        let mut c4 = CompositorWindow::new(LayoutPreset::MultiMonitor, mon_1080(), 4);
        let cm4 = c4.attach_companion_monitor(companion_virtual_bounds(1920, 1080), 60);
        assert_eq!(
            crate::session_shell_frame::match_named_layout_preset(c4.slots(), 2, Some(cm4)),
            Some("monitors")
        );
    }
}
