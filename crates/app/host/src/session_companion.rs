//! Session-host bridge for Companion Screen virtual display streaming, frame tapping,
//! dynamic viewport resizing, and bidirectional remote input injection into `InputHub`.

use std::time::{Duration, Instant};

use peerparty_companion::{
    CompanionConfig, CompanionEvent, CompanionServer, CompanionStatus, QualityPreset,
    merge_into_snapshot,
};
use peerparty_protocol::session::LayoutPreset;
use peerparty_rt::display::MonitorBounds;

use crate::compositor::CompositorWindow;
use crate::instance::InstanceConn;
use crate::shell_ui::ShellCompanionView;

/// Owns the running [`CompanionServer`] for a split-screen session and synchronizes it
/// with [`CompositorWindow`] and [`InstanceConn`].
#[derive(Default)]
pub(crate) struct CompanionHostState {
    server: Option<CompanionServer>,
    last_pane: Option<usize>,
    last_surface_gen: u32,
    last_view_bump: Option<Instant>,
    status_rev: u64,
}

impl CompanionHostState {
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
    ) -> Result<CompanionStatus, String> {
        if let Some(srv) = self.server.as_ref() {
            return Ok(srv.status());
        }
        let default_size = if peerparty_rt::steamos::is_steamos() {
            (1280, 720)
        } else {
            (1920, 1080)
        };
        let cfg = CompanionConfig {
            game_title: game_title.to_string(),
            default_size,
            ..Default::default()
        };
        let srv = CompanionServer::start(cfg)
            .map_err(|e| format!("failed to start Companion Screen server: {e}"))?;
        let status = srv.status();
        if let Some(c) = compositor {
            let bounds = virtual_bounds(default_size.0, default_size.1);
            let cm = c.attach_companion_monitor(bounds, status.refresh_hz);
            if auto_place_p2 && c.panes().len() >= 2 && c.companion_panes().is_empty() {
                let mut slots = c.slots().to_vec();
                peerparty_layout::move_pane_to_monitor(&mut slots, 1, cm, c.monitors().len());
                c.set_zoomed(false);
                c.set_layout(LayoutPreset::Slots(slots));
            }
        }
        peerparty_rt::logging::shell_note(&format!(
            "companion: started Companion Screen server on port {} (pin={})",
            status.port, status.pin
        ));
        self.server = Some(srv);
        self.last_pane = None;
        self.last_surface_gen = 0;
        self.status_rev = self.status_rev.wrapping_add(1);
        Ok(status)
    }

    /// Stops the Companion Screen streaming server and rescues any panes hosted on its
    /// virtual display cleanly back onto Monitor 0.
    pub(crate) fn stop(&mut self, compositor: Option<&mut CompositorWindow>) {
        if self.server.take().is_some() {
            peerparty_rt::logging::shell_note("companion: stopped Companion Screen server");
            if let Some(c) = compositor {
                c.detach_companion_monitor();
            }
            self.last_pane = None;
            self.last_surface_gen = 0;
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

    /// Moves player pane `pane` directly onto the Companion Screen virtual display.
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
        if pane >= c.slots().len() {
            return false;
        }
        let mut slots = c.slots().to_vec();
        peerparty_layout::move_pane_to_monitor(&mut slots, pane, cm, c.monitors().len());
        c.set_zoomed(false);
        c.set_layout(LayoutPreset::Slots(slots));
        self.last_pane = None;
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
                        && c.update_companion_monitor(virtual_bounds(width, height), refresh_hz)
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
                        && c.update_companion_monitor(virtual_bounds(width, height), refresh_hz)
                    {
                        panes_stale = true;
                    }
                }
                CompanionEvent::Disconnected => {
                    peerparty_rt::logging::shell_note("companion: device disconnected");
                }
            }
        }

        // Keep the encoder's frame source synced to the first live pane on the Companion monitor.
        if let Some(c) = compositor.as_deref() {
            let target_pane = c
                .companion_panes()
                .into_iter()
                .find(|&i| instances.get(i).is_some_and(|inst| !inst.is_gone()));
            let cur_gen = target_pane
                .and_then(|i| instances.get(i))
                .and_then(|inst| inst.surface.as_ref())
                .map_or(0, |s| s.generation);
            if target_pane != self.last_pane || cur_gen != self.last_surface_gen {
                let src = target_pane.and_then(|p| c.companion_source_for(p));
                if src.is_some() || target_pane.is_none() {
                    srv.set_source(src);
                    self.last_pane = target_pane;
                    self.last_surface_gen = cur_gen;
                }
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

    /// Merges active remote Companion Screen inputs (Bluetooth gamepad, multi-touch virtual
    /// controller, keyboard, mouse) into the player pane(s) assigned to the Companion display.
    pub(crate) fn merge_remote_inputs(
        &self,
        compositor: Option<&CompositorWindow>,
        instances: &mut [InstanceConn],
    ) {
        let Some(srv) = self.server.as_ref() else {
            return;
        };
        let remote = srv.input_state().snapshot();
        if !remote.any_active {
            return;
        }
        let Some(c) = compositor else {
            return;
        };
        let target_pane = c
            .companion_panes()
            .into_iter()
            .find(|&i| instances.get(i).is_some_and(|inst| !inst.is_gone()));
        let Some(idx) = target_pane else {
            return;
        };
        if let Some(inst) = instances.get_mut(idx)
            && let Some(block) = inst.input.as_mut()
            && let Some(mut snap) = block.last_snapshot()
        {
            merge_into_snapshot(&mut snap, &remote);
            block.publish(&snap);
        }
    }

    /// Builds a lightweight [`ShellCompanionView`] snapshot for the Unified Shell UI.
    pub(crate) fn ui_view(&self, compositor: Option<&CompositorWindow>) -> ShellCompanionView {
        let Some(srv) = self.server.as_ref() else {
            return ShellCompanionView::default();
        };
        let st = srv.status();
        ShellCompanionView {
            active: st.active,
            port: st.port,
            qr_url: st.qr_url().to_string(),
            http_url: st.http_url,
            https_url: st.https_url,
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
            encode_ms: st.telemetry.encode_ms,
            decode_ms: st.telemetry.decode_ms,
            fps: st.telemetry.fps,
            bitrate_kbps: st.telemetry.bitrate_kbps,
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
pub(crate) fn apply_shell_action(host: &mut crate::SessionHost, act: crate::shell_ui::ShellAction) {
    use crate::shell_ui::ShellAction;
    match act {
        ShellAction::ToggleCompanion(on) => {
            if on {
                let title = host.lifecycle.game_title.clone();
                match host.companion.start(host.compositor.as_mut(), &title, true) {
                    Ok(st) => {
                        host.lifecycle.panes_stale = true;
                        host.shell.bump_external_view();
                        if let Some(c) = host.compositor.as_ref() {
                            host.shell.ui.studio.set_slots(c.slots().to_vec());
                        }
                        host.shell.ui.show_toast(
                            peerparty_rt::t!("companion.toast_started", pin = st.pin),
                            peerparty_ui_kit::theme::GOOD,
                        );
                    }
                    Err(err) => {
                        host.shell.ui.show_toast(err, peerparty_ui_kit::theme::WARN);
                    }
                }
            } else {
                host.companion.stop(host.compositor.as_mut());
                host.lifecycle.panes_stale = true;
                host.shell.bump_external_view();
                if let Some(c) = host.compositor.as_ref() {
                    let mon_count = c.monitors().len();
                    host.shell.ui.studio.set_slots(c.slots().to_vec());
                    host.shell.ui.studio.active_monitor = host
                        .shell
                        .ui
                        .studio
                        .active_monitor
                        .min(mon_count.saturating_sub(1));
                    host.shell.ui.studio.sync_selected_to_monitor(mon_count);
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
                    host.shell.ui.studio.set_slots(c.slots().to_vec());
                }
                host.shell.ui.show_toast(
                    peerparty_rt::t!("companion.toast_moved", n = pane + 1),
                    peerparty_ui_kit::theme::GOOD,
                );
            }
        }
        _ => {}
    }
}

fn virtual_bounds(width: u32, height: u32) -> MonitorBounds {
    MonitorBounds {
        x: 32_768,
        y: 0,
        width: width.max(320),
        height: height.max(240),
        dpi: 96,
    }
}
