use eframe::egui;
use peerparty_protocol::ipc::HostMsg;
use peerparty_shell_ui as shell_ui;

use crate::{CompositorWindow, InstanceConn, PerfState, PrefsState, StudioSync, perf};

#[derive(Default)]
pub(crate) struct PerfActionEffects {
    pub(crate) panes_stale: bool,
    pub(crate) follow_up: Vec<shell_ui::ShellAction>,
    pub(crate) toast_other_monitors: Option<(String, String)>,
    pub(crate) shell_toast: Option<(String, egui::Color32)>,
    pub(crate) studio_dirty: bool,
}

impl PerfState {
    pub(crate) fn apply_sync_mode(
        &mut self,
        mode: StudioSync,
        instances: &[InstanceConn],
        mut compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
    ) -> &'static str {
        self.clear_auto_fps_cap("manual VSync change");
        let on = mode.is_on();
        self.sync_frames.set(on);
        match mode {
            StudioSync::Full | StudioSync::Off => {
                if self.fps_cap.sync_divisor() > 1 {
                    self.fps_cap
                        .set(peerparty_rt::launch_types::FpsCap::Display);
                }
            }
            StudioSync::Half => {
                self.fps_cap
                    .set(peerparty_rt::launch_types::FpsCap::Divisor(2));
            }
            StudioSync::Third => {
                self.fps_cap
                    .set(peerparty_rt::launch_types::FpsCap::Divisor(3));
            }
        }
        let interval = if on { self.fps_cap.sync_divisor() } else { 0 };
        if let Some(c) = compositor.as_deref_mut() {
            c.set_sync_interval(interval);
        }
        let comp_ref = compositor.as_deref();
        for (i, inst) in instances.iter().enumerate() {
            inst.set_sync(on);
            let hz = comp_ref.map_or(60, |c| c.pane_refresh_hz(i));
            inst.set_fps_cap(self.effective_fps_cap_for(i), on, hz);
        }
        let msg = match mode {
            StudioSync::Full => "session: VSync set to full display refresh",
            StudioSync::Half => "session: VSync set to 1/2 display refresh",
            StudioSync::Third => "session: VSync set to 1/3 display refresh",
            StudioSync::Off => "session: VSync turned off (copies render at their own frame rate)",
        };
        cur.send(&HostMsg::Note { text: msg.into() });
        match mode {
            StudioSync::Full => "Full refresh",
            StudioSync::Half => "1/2 refresh",
            StudioSync::Third => "1/3 refresh",
            StudioSync::Off => "Off",
        }
    }

    pub(crate) fn apply_shell_action(
        &mut self,
        act: shell_ui::ShellAction,
        instances: &[InstanceConn],
        mut compositor: Option<&mut CompositorWindow>,
        prefs: &mut PrefsState,
        cur: &InstanceConn,
    ) -> PerfActionEffects {
        use shell_ui::ShellAction;
        let mut effects = PerfActionEffects::default();
        match act {
            ShellAction::SetSync(mode) => {
                let short = self.apply_sync_mode(mode, instances, compositor, cur);
                effects.toast_other_monitors = Some(("VSync updated".into(), short.into()));
                effects.studio_dirty = true;
            }
            ShellAction::SetFpsCap(cap) => {
                self.apply_fps_cap(cap, instances, compositor, cur, &mut effects);
            }
            ShellAction::SetUpscale(on) => {
                if let Some(c) = compositor.as_deref_mut() {
                    let rs = c.render_scale();
                    c.set_quality(rs, on);
                }
            }
            ShellAction::SetRenderScale(pct) => {
                self.apply_render_scale(pct, compositor, cur, &mut effects);
            }
            ShellAction::SetPaneRenderScale { index, scale } => {
                self.apply_pane_render_scale(index, scale, compositor, cur, &mut effects);
            }
            ShellAction::SetPaneFpsCap { index, cap } => {
                self.apply_pane_fps_cap(index, cap, instances, compositor, cur, &mut effects);
            }
            ShellAction::SetVramBudget(on) => {
                self.apply_vram_budget(on, prefs, cur, &mut effects);
            }
            ShellAction::SetCpuBalance(on) => {
                self.apply_cpu_balance(on, instances, prefs, cur, &mut effects);
            }
            ShellAction::SetPriorityBoost(on) => {
                self.apply_priority_boost(on, instances, cur, &mut effects);
            }
            ShellAction::SetPerfHudMode(mode) => {
                self.apply_perf_hud_mode(mode, prefs, cur, &mut effects);
            }
            ShellAction::SetPerfHudGraph(on) => {
                prefs.edit_if(|p| {
                    if p.ui.perf_hud_graph == on {
                        false
                    } else {
                        p.ui.perf_hud_graph = on;
                        true
                    }
                });
                prefs.save();
                self.platform_hud.invalidate_hud();
            }
            ShellAction::ApplyPerfPreset(preset) => {
                self.apply_perf_preset(preset, &mut effects);
            }
            ShellAction::ApplyPerfFix(fix) => {
                self.apply_perf_fix(fix, &mut effects);
            }
            ShellAction::SavePerfDefaults => {
                self.save_perf_defaults(compositor.as_deref(), prefs, cur, &mut effects);
            }
            _ => {}
        }
        effects
    }

    fn apply_fps_cap(
        &mut self,
        cap: u16,
        instances: &[InstanceConn],
        mut compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.clear_auto_fps_cap("manual FPS cap");
        self.pane_fps_caps.set(Vec::new());
        self.fps_cap.set(if cap == 0 {
            peerparty_rt::launch_types::FpsCap::Display
        } else {
            peerparty_rt::launch_types::FpsCap::Fixed(cap.clamp(15, 240))
        });
        let interval = if *self.sync_frames {
            self.fps_cap.sync_divisor()
        } else {
            0
        };
        if let Some(c) = compositor.as_deref_mut() {
            c.set_sync_interval(interval);
        }
        self.sync_all_fps_caps(instances, compositor.as_deref());
        let label = if cap == 0 {
            "Auto".to_string()
        } else {
            format!("{cap} FPS")
        };
        cur.send(&HostMsg::Note {
            text: format!("session: FPS cap updated to {label}"),
        });
        effects.toast_other_monitors = Some(("FPS cap updated".into(), label));
    }

    fn apply_render_scale(
        &self,
        pct: u8,
        compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        if let Some(c) = compositor {
            let up = c.upscale();
            c.clear_pane_render_scales();
            c.set_quality(pct, up);
        }
        effects.panes_stale = true;
        let lbl = if pct == peerparty_protocol::session::RENDER_SCALE_AUTO {
            "Auto".to_string()
        } else {
            format!("{pct}%")
        };
        cur.send(&HostMsg::Note {
            text: format!("session: resolution scale set to {lbl} for all players"),
        });
        effects.toast_other_monitors = Some(("Resolution scale updated".into(), lbl));
    }

    fn apply_pane_render_scale(
        &self,
        index: usize,
        scale: Option<u8>,
        mut compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        if let Some(c) = compositor.as_deref_mut() {
            c.set_pane_render_scale(index, scale);
        }
        effects.panes_stale = true;
        let lbl = match scale {
            Some(p) => format!("{p}%"),
            None => format!(
                "Auto ({}%)",
                compositor
                    .as_deref()
                    .map_or(100, |c| c.pane_render_scale(index))
            ),
        };
        cur.send(&HostMsg::Note {
            text: format!("session: P{} resolution scale set to {lbl}", index + 1),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_pane_scale", n = index + 1, scale = lbl),
            peerparty_ui_kit::theme::ACCENT_HI,
        ));
    }

    fn apply_pane_fps_cap(
        &mut self,
        index: usize,
        cap: Option<u16>,
        instances: &[InstanceConn],
        compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.clear_auto_fps_cap("per-player FPS cap");
        let clamped = cap.filter(|&c| c > 0).map(|c| c.clamp(15, 240));
        self.pane_fps_caps.edit_if(|caps| {
            if caps.len() <= index {
                caps.resize(index + 1, None);
            }
            if let Some(slot) = caps.get_mut(index)
                && *slot != clamped
            {
                *slot = clamped;
                true
            } else {
                false
            }
        });
        self.sync_all_fps_caps(instances, compositor.as_deref());
        let lbl = match self.pane_fps_caps.get(index).copied().flatten() {
            Some(fps) => format!("{fps} FPS"),
            None => "Auto".to_string(),
        };
        cur.send(&HostMsg::Note {
            text: format!("session: P{} FPS cap set to {lbl}", index + 1),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_pane_fps", n = index + 1, cap = lbl),
            peerparty_ui_kit::theme::ACCENT_HI,
        ));
    }

    fn apply_vram_budget(
        &mut self,
        on: bool,
        prefs: &PrefsState,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.vram_budget_saved.set(on);
        let key = prefs.key.clone();
        peerparty_rt::store::Settings::update(|s| {
            s.games.entry(key).or_default().split.split_no_vram_budget = !on;
        });
        cur.send(&HostMsg::Note {
            text: format!(
                "session: Share GPU memory budget saved as {} (takes effect on next session restart)",
                if on { "on" } else { "off" }
            ),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_vram_saved").to_string(),
            peerparty_ui_kit::theme::WARN,
        ));
    }

    fn apply_cpu_balance(
        &mut self,
        on: bool,
        instances: &[InstanceConn],
        prefs: &PrefsState,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.cpu_balance_live.set(on);
        let key = prefs.key.clone();
        peerparty_rt::store::Settings::update(|s| {
            s.games.entry(key).or_default().split.split_no_cpu_balance = !on;
        });
        let count = perf::apply_cpu_balance_live(instances, on);
        cur.send(&HostMsg::Note {
            text: format!(
                "session: Balance CPU cores {} (applied core affinity live to {count} copies; worker thread cap applies on restart)",
                if on { "enabled" } else { "disabled" }
            ),
        });
        let msg = if on {
            peerparty_rt::t!("perf.toast_cpu_on")
        } else {
            peerparty_rt::t!("perf.toast_cpu_off")
        };
        effects.shell_toast = Some((msg.to_string(), peerparty_ui_kit::theme::GOOD));
    }

    fn apply_priority_boost(
        &mut self,
        on: bool,
        instances: &[InstanceConn],
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.priority_boost.set(on);
        let count = perf::apply_priority_boost_live(instances, on);
        cur.send(&HostMsg::Note {
            text: format!(
                "session: game process priority boost {} ({count} copies updated live)",
                if on { "enabled" } else { "restored to normal" }
            ),
        });
        let msg = if on {
            peerparty_rt::t!("perf.toast_priority_on")
        } else {
            peerparty_rt::t!("perf.toast_priority_off")
        };
        effects.shell_toast = Some((msg.to_string(), peerparty_ui_kit::theme::GOOD));
    }

    fn apply_perf_hud_mode(
        &mut self,
        mode: perf::PerfHudMode,
        prefs: &mut PrefsState,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        prefs.edit_if(|p| {
            let next = mode.as_pref();
            if p.perf_hud == next {
                false
            } else {
                p.perf_hud = next.into();
                true
            }
        });
        prefs.save();
        self.platform_hud.invalidate_hud();
        cur.send(&HostMsg::Note {
            text: format!("session: in-game performance HUD set to {}", mode.as_pref()),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_hud_mode", mode = mode.label()),
            peerparty_ui_kit::theme::ACCENT_HI,
        ));
    }

    fn apply_perf_preset(&mut self, preset: perf::PerfPreset, effects: &mut PerfActionEffects) {
        use perf::PerfPreset;
        use shell_ui::ShellAction;
        match preset {
            PerfPreset::Native => {
                effects
                    .follow_up
                    .push(ShellAction::SetSync(StudioSync::Full));
                effects.follow_up.push(ShellAction::SetFpsCap(0));
                effects.follow_up.push(ShellAction::SetRenderScale(100));
                effects.follow_up.push(ShellAction::SetUpscale(true));
            }
            PerfPreset::Balanced => {
                effects
                    .follow_up
                    .push(ShellAction::SetSync(StudioSync::Full));
                effects.follow_up.push(ShellAction::SetFpsCap(0));
                effects.follow_up.push(ShellAction::SetRenderScale(85));
                effects.follow_up.push(ShellAction::SetUpscale(true));
            }
            PerfPreset::Performance => {
                effects
                    .follow_up
                    .push(ShellAction::SetSync(StudioSync::Full));
                effects.follow_up.push(ShellAction::SetFpsCap(60));
                effects.follow_up.push(ShellAction::SetRenderScale(75));
                effects.follow_up.push(ShellAction::SetUpscale(true));
                if !*self.priority_boost {
                    effects.follow_up.push(ShellAction::SetPriorityBoost(true));
                }
            }
            PerfPreset::Quiet => {
                // Intentionally omits an explicit `SetFpsCap`: `SetSync(StudioSync::Half)`
                // already sets the FPS cap to `FpsCap::Divisor(2)` (half display refresh).
                effects
                    .follow_up
                    .push(ShellAction::SetSync(StudioSync::Half));
                effects.follow_up.push(ShellAction::SetRenderScale(65));
                effects.follow_up.push(ShellAction::SetUpscale(true));
            }
        }
        self.pane_fps_caps.set(Vec::new());
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_preset", preset = preset.label()),
            peerparty_ui_kit::theme::GOOD,
        ));
    }

    fn apply_perf_fix(&mut self, fix: perf::PerfFix, effects: &mut PerfActionEffects) {
        use perf::PerfFix;
        use shell_ui::ShellAction;
        effects.follow_up = match fix {
            PerfFix::LockSharedFps(fps) => {
                self.pane_fps_caps.set(Vec::new());
                vec![ShellAction::SetFpsCap(fps)]
            }
            PerfFix::SetRenderScale(pct) => vec![
                ShellAction::SetRenderScale(pct),
                ShellAction::SetUpscale(true),
            ],
            PerfFix::SetHalfRefresh => {
                self.pane_fps_caps.set(Vec::new());
                vec![ShellAction::SetSync(StudioSync::Half)]
            }
            PerfFix::EnableVramBudget => vec![ShellAction::SetVramBudget(true)],
            PerfFix::EnableCpuBalance => vec![ShellAction::SetCpuBalance(true)],
            PerfFix::EnablePriorityBoost => vec![ShellAction::SetPriorityBoost(true)],
        };
    }

    fn save_perf_defaults(
        &self,
        compositor: Option<&CompositorWindow>,
        prefs: &PrefsState,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        let key = prefs.key.clone();
        let sync_on = *self.sync_frames;
        let fps = *self.fps_cap;
        let scale = compositor.map_or(100, CompositorWindow::render_scale);
        let upscale = compositor.is_none_or(CompositorWindow::upscale);
        let vram_on = *self.vram_budget_saved;
        let cpu_on = *self.cpu_balance_live;
        peerparty_rt::store::Settings::update(|s| {
            let g = s.games.entry(key).or_default();
            g.split.split_no_sync = !sync_on;
            g.split_fps = fps;
            g.split_render_scale = scale;
            g.split.split_no_upscale = !upscale;
            g.split.split_no_vram_budget = !vram_on;
            g.split.split_no_cpu_balance = !cpu_on;
        });
        let scale_lbl = if scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
            "Auto".to_string()
        } else {
            format!("{scale}%")
        };
        cur.send(&HostMsg::Note {
            text: format!("session: saved performance settings as game defaults (scale={scale_lbl}, upscale={upscale}, sync={sync_on})"),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_saved_defaults").to_string(),
            peerparty_ui_kit::theme::GOOD,
        ));
    }
}
