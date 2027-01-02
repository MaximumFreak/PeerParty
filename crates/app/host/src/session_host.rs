use super::*;
use peerparty_display::desktop;
use peerparty_gfx::gpu_egui;
use peerparty_overlay as ui;
use peerparty_perf::hud as perf_hud;
use peerparty_shell_ui as shell_ui;

/// This process's part before a session starts: real pixels, the keyboard and mouse
/// hooks, the player's language and effects.
pub(super) fn prepare(prefs: &Prefs) {
    desktop::dpi_aware();
    input::start();
    peerparty_rt::i18n::set(&prefs.language);
    peerparty_ui_kit::theme::set_effects(prefs.ui.effects);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellPresentMode {
    Normal,
    WarmupOnly,
    AtomicHandoff,
}

impl SessionHost {
    pub(super) fn new(
        instances: Vec<InstanceConn>,
        compositor: Option<CompositorWindow>,
        exe: &Path,
        prefs: Prefs,
        packaged: bool,
        backend: std::sync::Arc<dyn shell_ui::backend::AppBackend>,
    ) -> SessionHost {
        let name = exe.file_stem().map_or(
            std::borrow::Cow::Borrowed(""),
            std::ffi::OsStr::to_string_lossy,
        );
        let pid = instances.first().map_or(0, |i| i.pid);
        let title = game_title(exe, &name);
        let total_count = instances.len();
        let panes_stale = compositor.is_some();
        let overlay = OverlayController::new(total_count, &title);
        let mut host = SessionHost {
            instances,
            compositor,
            focus: Tracked::new(0),
            input: InputController::new(total_count),
            overlay,
            shell: ShellState {
                ui: shell_ui::ShellUi::new_with_backend(backend),
                studio: LayoutStudio::new(),
                studio_platform: platform::StudioPlatformState::new(),
                monitor: None,
                invoker: None,
                tex_cache: gpu_egui::EguiTextureCache::default(),
                last_gpu_mon: None,
                monitor_overlay_owner: Vec::new(),
                opened_by_guide_at: None,
                unfocused: false,
                pending_after_close: Vec::new(),
                external_view_gen: 0,
                last_fast_sig: 0,
                studio_players: Vec::new(),
                studio_pictures: Vec::new(),
            },
            perf: PerfState {
                monitor: perf::BackgroundPerfMonitor::default(),
                hud_renderer: perf_hud::HudRenderer::default(),
                platform_hud: platform::PerfHudPlatformState::default(),
                pane_fps_caps: Tracked::new(Vec::new()),
                vram_budget_at_launch: Tracked::new(true),
                vram_budget_saved: Tracked::new(true),
                cpu_balance_at_launch: Tracked::new(true),
                cpu_balance_live: Tracked::new(true),
                priority_boost: Tracked::new(false),
                monitor_refresh_hz: Vec::new(),
                monitor_refresh_at: None,
                sync_frames: Tracked::new(true),
                fps_cap: Tracked::new(peerparty_rt::launch_types::FpsCap::Display),
                auto_fps_cap: Tracked::new(None),
                auto_pacer: perf::AutoFairPacer::default(),
                auto_pace_at: None,
                auto_pace_logged: false,
            },
            audio: AudioState::new(),
            prefs: PrefsState::new(exe, prefs),
            firewall: FirewallState::new(
                peerparty_rt::os::process_exe(pid).unwrap_or_else(|| exe.to_path_buf()),
                packaged,
            ),
            lifecycle: SessionLifecycle::new(title, total_count, panes_stale),
            companion: session_companion::CompanionHostState::default(),
            scratch: TickScratch::default(),
        };
        if let Some(slot) = crate::session_handoff::take_handoff_slot() {
            host.shell.ui.set_desktop_slot(slot);
            host.shell.ui.sync_prefs(&host.prefs);
        }
        host.refresh_hints();
        host
    }

    /// View generation fingerprint aggregated from every `Tracked<T>` UI-visible host field
    /// plus external invalidations (monitor/pad hotplug and `shell_fast_sig` deltas).
    /// Read-only access never changes this value; any state mutation changes it using
    /// non-commutative FNV-1a mixing so cancelling counter deltas still invalidate the view.
    pub(crate) fn view_gen(&self) -> u64 {
        let mut rev = FNV1A64_OFFSET;
        rev = fnv1a_mix_u64(rev, self.shell.external_view_gen);
        rev = fnv1a_mix_u64(rev, self.focus.rev());
        rev = fnv1a_mix_u64(rev, self.prefs.view_rev());
        rev = fnv1a_mix_u64(rev, self.lifecycle.view_rev());
        rev = fnv1a_mix_u64(rev, self.audio.view_rev());
        rev = fnv1a_mix_u64(rev, self.firewall.view_rev());
        rev = fnv1a_mix_u64(rev, self.input.view_rev());
        rev = fnv1a_mix_u64(rev, self.perf.view_rev());
        rev = fnv1a_mix_u64(rev, self.companion.view_rev());
        rev = fnv1a_mix_u64(rev, self.instances.len() as u64);
        for inst in &self.instances {
            rev = fnv1a_mix_u64(rev, inst.view_rev());
        }
        rev
    }

    /// Records which UI layer currently owns monitor `mon`'s GPU Layer 2 texture cache.
    #[cfg_attr(
        all(windows, not(test)),
        expect(dead_code, reason = "used only off Windows or in tests")
    )]
    pub(crate) fn set_monitor_overlay_owner(&mut self, mon: usize, owner: Option<OverlayOwner>) {
        self.shell.set_monitor_overlay_owner(mon, owner);
    }

    /// Whether pane `i`'s game input is currently blocked by an open UI layer:
    /// its own compact overlay, standalone `LayoutStudio` on the same monitor, or
    /// `ShellUi` on the same monitor (or the pane that invoked `ShellUi` if moved off
    /// `shell_monitor`, or all panes if `shell_monitor` was emptied without a seated invoker).
    pub(crate) fn pane_blocked_by_ui(&self, i: usize) -> bool {
        if self.overlay.under_steam_overlay || self.overlay.is_open(i) {
            return true;
        }
        if self.shell.studio.active {
            let studio_mon = self.compositor.as_ref().map_or(0, |c| {
                self.shell
                    .studio
                    .active_monitor
                    .min(c.monitors().len().saturating_sub(1))
            });
            if self
                .compositor
                .as_ref()
                .is_none_or(|c| c.pane_monitor(i) == studio_mon)
            {
                return true;
            }
        }
        if !self.shell.ui.is_visible() {
            return false;
        }
        let shell_mon = self.shell.monitor.unwrap_or(0);
        if self
            .compositor
            .as_ref()
            .is_none_or(|c| c.pane_monitor(i) == shell_mon)
            || self.shell.invoker == Some(i)
        {
            return true;
        }
        self.shell.uses_all_pads_fallback(
            shell_mon,
            &self.instances,
            &self.input.routing,
            self.compositor.as_ref(),
            &self.input.pads,
        )
    }

    /// Refresh rate (Hz) of the monitor hosting copy `i` (`60` if no compositor).
    pub(crate) fn pane_refresh_hz(&self, i: usize) -> u32 {
        self.compositor
            .as_ref()
            .map_or(60, |c| c.pane_refresh_hz(i))
    }

    pub(crate) fn cur(&self) -> Option<&InstanceConn> {
        self.instances
            .get(*self.focus)
            .or_else(|| self.instances.first())
    }

    pub(crate) fn send_cur(&self, msg: &HostMsg) {
        if let Some(cur) = self.cur() {
            cur.send(msg);
        }
    }

    pub(crate) fn in_front(&self) -> bool {
        session_loop::focus::front_copy(self.compositor.as_ref(), &self.instances)
            == Some(*self.focus)
    }

    pub(crate) fn shell_active(&self) -> bool {
        self.shell.is_active()
    }

    pub(crate) fn uses_compositor_overlay(&self, i: usize) -> bool {
        platform::uses_compositor_overlay(self.compositor.as_ref(), self.shell.monitor, i)
    }

    pub(crate) fn diag_context(&self) -> perf::DiagContext {
        self.perf
            .diag_context(self.compositor.as_ref(), &self.instances)
    }

    #[cfg(test)]
    pub(crate) fn effective_fps_cap_for(&self, i: usize) -> peerparty_rt::launch_types::FpsCap {
        self.perf.effective_fps_cap_for(i)
    }

    #[cfg(test)]
    pub(crate) fn clear_auto_fps_cap(&mut self, reason: &str) {
        self.perf.clear_auto_fps_cap(reason);
    }

    pub(crate) fn sync_all_fps_caps(&self) {
        self.perf
            .sync_all_fps_caps(&self.instances, self.compositor.as_ref());
    }

    pub(crate) fn cached_monitor_refresh_hz(&mut self, mon: usize) -> u32 {
        self.perf
            .cached_monitor_refresh_hz(mon, self.compositor.as_ref())
    }

    pub(crate) fn studio_sync(&self) -> StudioSync {
        self.perf.studio_sync()
    }

    pub(crate) fn pane_rect(&mut self, i: usize) -> Option<Rect> {
        session_loop::focus::pane_rect(self.compositor.as_ref(), &mut self.instances, i)
    }

    pub(crate) fn game_rect(&mut self) -> Option<Rect> {
        self.pane_rect(*self.focus)
    }

    pub(crate) fn canvas_size(&self, i: usize, r: &Rect) -> (usize, usize) {
        let Some(inst) = self.instances.get(i) else {
            return (0, 0);
        };
        session_loop::focus::canvas_size(
            inst,
            r,
            self.uses_compositor_overlay(i),
            session_overlay::use_ingame_for(inst, &self.prefs),
        )
    }

    pub(crate) fn sync_audio_monitors(&mut self) {
        let total = self.lifecycle.stagger.total_count.max(self.instances.len());
        platform::sync_audio_monitors(&mut self.audio, self.compositor.as_ref(), total);
    }

    #[cfg_attr(
        all(windows, not(test)),
        expect(dead_code, reason = "used only on non-Windows or in unit tests")
    )]
    pub(crate) fn unix_shell_dpi_scale_ex(
        mon: MonitorBounds,
        per_output_dpi: bool,
        couch: bool,
        env_scale: Option<&str>,
    ) -> f32 {
        ShellState::unix_dpi_scale_ex(mon, per_output_dpi, couch, env_scale)
    }

    pub(crate) fn refresh_hints(&mut self) {
        self.overlay
            .refresh_hints(&self.prefs, *self.focus, self.compositor.is_some());
    }

    pub(crate) fn save_prefs(&mut self) {
        self.prefs.save();
    }

    pub(crate) fn maybe_show_overlay_hint_toast(&mut self) {
        self.overlay.maybe_show_hint_toast(
            &self.prefs,
            *self.focus,
            self.shell_active(),
            &self.instances,
            self.compositor.as_ref(),
            &self.input.pads,
        );
    }

    pub(crate) fn pane_pad(&self, i: usize) -> u32 {
        self.input
            .pane_pad(i, *self.focus, &self.instances, self.compositor.as_ref())
    }

    pub(crate) fn shell_pad(&mut self, target_mon: usize) -> StudioPad {
        session_shell::shell_pad(
            target_mon,
            *self.focus,
            &self.instances,
            self.compositor.as_ref(),
            &self.shell,
            &self.prefs,
            &mut self.input,
        )
    }

    pub(crate) fn seats(&mut self, me: usize) -> Option<ui::Seats> {
        self.input
            .seats(me, *self.focus, &self.instances, self.compositor.is_some())
    }

    pub(crate) fn multi_mouse_active(&self) -> bool {
        self.input
            .routing
            .multi_mouse_active(*self.focus, &self.instances)
    }

    pub(crate) fn has_unblocked_kbm_instance(&self) -> bool {
        self.input
            .routing
            .has_unblocked_kbm_instance(*self.focus, &self.instances, |i| {
                self.pane_blocked_by_ui(i)
            })
    }

    pub(crate) fn other_monitor_has_unblocked_pinned_kbm(&self) -> bool {
        let ui_mon = session_loop::focus::active_ui_monitor(
            &self.shell,
            &self.overlay,
            *self.focus,
            self.compositor.as_ref(),
        );
        self.input.routing.other_monitor_has_unblocked_pinned_kbm(
            ui_mon,
            &self.instances,
            self.compositor.as_ref(),
            |i| self.pane_blocked_by_ui(i),
        )
    }

    pub(crate) fn sync_direct_routing(&mut self, front: bool) {
        let shell_on = self.shell.ui.is_visible();
        let shell_mon = self.shell.monitor.unwrap_or(0);
        let focus = *self.focus;
        let mut blocked = std::mem::take(&mut self.scratch.blocked);
        blocked.clear();
        for i in 0..self.instances.len() {
            blocked.push(self.pane_blocked_by_ui(i));
        }
        self.input.sync_direct_routing(
            crate::session_input::DirectRoutingArgs {
                front,
                focus,
                shell_on,
                shell_mon,
                instances: &mut self.instances,
                compositor: self.compositor.as_ref(),
            },
            |i| blocked.get(i).copied().unwrap_or(false),
        );
        self.scratch.blocked = blocked;
    }

    pub(crate) fn set_kbm_off(&mut self, off: bool) {
        if let Some(inst) = self.instances.get(*self.focus) {
            self.input.routing.set_kbm_off(off, inst);
        }
    }

    pub(crate) fn set_inputs(&mut self, inputs: Vec<SlotInput>) {
        if let Some(new_focus) =
            self.input
                .set_inputs(inputs, *self.lifecycle.stagger.total_count, &self.instances)
        {
            self.set_focus(new_focus);
        }
    }

    pub(crate) fn apply_live_profile(&mut self, k: usize, profile: InstanceInputs) {
        self.input.apply_live_profile(
            k,
            profile,
            *self.lifecycle.stagger.total_count,
            &self.instances,
        );
    }

    pub(crate) fn poll_pads(&mut self) {
        let outcome = self.input.poll_pads(
            *self.focus,
            *self.lifecycle.stagger.total_count,
            self.compositor.is_some(),
            self.prefs.ui.toasts,
            &self.instances,
        );
        if outcome.view_changed {
            self.input.pads_log_dirty = true;
            self.shell.bump_external_view();
        }
        for (inst_idx, name) in outcome.seat_toasts {
            if let Some(pane) = self.overlay.panes.get_mut(inst_idx) {
                pane.overlay.toast(
                    peerparty_rt::t!("toast.pad_connected", name = name),
                    peerparty_rt::t!("toast.pad_connected_detail", n = inst_idx + 1),
                );
            } else {
                self.lifecycle
                    .stagger
                    .pending_seat_toasts
                    .retain(|(s, _)| *s != inst_idx);
                self.lifecycle
                    .stagger
                    .pending_seat_toasts
                    .push((inst_idx, name));
            }
        }
    }

    pub(crate) fn focus_pane_projection(
        &self,
        focus: Option<usize>,
        front: bool,
    ) -> peerparty_protocol::input_shm::PaneProjection {
        session_loop::focus::focus_pane_projection(
            self.compositor.as_ref(),
            focus,
            front,
            self.overlay.any_open() || self.shell_active(),
            *self.input.routing.kbm_off,
        )
    }

    pub(crate) fn pane_compositor_hwnds(&self) -> Vec<u64> {
        session_loop::focus::pane_compositor_hwnds(self.compositor.as_ref(), self.instances.len())
    }

    pub(crate) fn update_pointer(&mut self, front: bool, shell_front: bool) {
        let focus = *self.focus;
        let focus_blocked = self.pane_blocked_by_ui(focus);
        self.input
            .routing
            .update_pointer(crate::session_input::PointerUpdateArgs {
                front,
                shell_front,
                focus,
                focus_blocked,
                instances: &self.instances,
                compositor: &mut self.compositor,
                overlay: &self.overlay,
                shell: &self.shell,
            });
    }

    pub(crate) fn update_capture(&mut self) {
        let focus = *self.focus;
        let avoid_swallow = self.other_monitor_has_unblocked_pinned_kbm();
        let focus_blocked = self.pane_blocked_by_ui(focus);
        session_loop::focus::update_capture(
            focus,
            &self.overlay,
            &self.shell,
            self.compositor.as_ref(),
            avoid_swallow,
            focus_blocked,
        );
    }

    pub(crate) fn set_focus(&mut self, i: usize) {
        self.set_focus_inner(i, true);
    }

    pub(crate) fn set_focus_inner(&mut self, i: usize, activate: bool) {
        if i >= self.instances.len() || i == *self.focus {
            return;
        }
        let prev = *self.focus;
        self.focus.set(i);
        if let Some(inst) = self.instances.get(i)
            && let Some(exe) = peerparty_rt::os::process_exe(inst.pid)
        {
            self.firewall.watcher.set_exe(exe);
        }
        if let Some(c) = self.compositor.as_mut() {
            c.focus_pane(i);
            if activate {
                c.activate_pane(i, &self.instances);
            }
        }
        self.input.routing.pointer_to_focus = true;
        self.update_capture();
        if self.instances.len() > 1
            && let Some(inst) = self.instances.get_mut(i)
        {
            let text = format!(
                "session: keyboard and mouse focus moved from player {} to player {}",
                prev + 1,
                i + 1
            );
            inst.send(&HostMsg::Note { text });
        }
    }

    pub(crate) fn set_shell_unfocused(&mut self, unfocused: bool) {
        if self.shell.unfocused == unfocused {
            return;
        }
        self.shell.unfocused = unfocused;
        if !unfocused {
            let _ = input::take();
            let shell_mon = self.shell.monitor.unwrap_or(0);
            let pad_btns = self.shell_pad(shell_mon).buttons;
            self.shell.ui.sync_pad_held(pad_btns);
            if let Some(mon_bounds) = self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                c.monitors()
                    .get(shell_mon)
                    .copied()
                    .unwrap_or_else(|| c.bounds())
            }) {
                self.shell.ui.sync_cursor_rel(
                    (mon_bounds.width, mon_bounds.height),
                    current_cursor_rel_to(shell_mon, mon_bounds),
                );
            }
        }
        self.update_capture();
    }
}

use peerparty_core::hash::{FNV1A64_OFFSET, FNV1A64_PRIME};

fn fnv1a_mix_u64(mut hash: u64, value: u64) -> u64 {
    for b in value.to_le_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV1A64_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_mix_u64_is_order_and_delta_sensitive() {
        let ab = fnv1a_mix_u64(fnv1a_mix_u64(FNV1A64_OFFSET, 1), 2);
        let ba = fnv1a_mix_u64(fnv1a_mix_u64(FNV1A64_OFFSET, 2), 1);
        assert_ne!(ab, ba, "FNV-1a mixing must be non-commutative");

        let balanced_a = fnv1a_mix_u64(fnv1a_mix_u64(FNV1A64_OFFSET, 10), 20);
        let balanced_b = fnv1a_mix_u64(fnv1a_mix_u64(FNV1A64_OFFSET, 11), 19);
        assert_ne!(
            balanced_a, balanced_b,
            "zero-sum counter deltas must produce distinct hashes"
        );
    }
}
