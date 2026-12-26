//! Launch command construction, session spawning, pending second-copy control,
//! and post-launch window behavior for `App`.

use std::time::{Duration, Instant};

use eframe::egui;

use crate::backend::{GameEntry, GameSource};
use crate::desktop::actions_helpers::plan;
use crate::desktop::{App, PendingStart, START_GUARD, SwitchGameRequest, store};
use peerparty_rt::store::GameOptions;
use peerparty_rt::t;

impl App {
    /// peerparty.exe's arguments for a game with these options.
    pub(in crate::desktop) fn command(&self, g: &GameEntry, o: &GameOptions) -> Vec<String> {
        let mut args = Vec::new();
        // Never --copy-saves: that is for one start only (`plan`), not for a command line
        // kept in a .bat or copied from the game's page.
        if o.uses_split_screen() && g.source != GameSource::Xbox {
            args.push("--split-screen".into());
            args.push("--instances".into());
            args.push(
                o.players
                    .clamp(
                        2,
                        peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
                    )
                    .to_string(),
            );
            args.push("--layout".into());
            args.push(o.split_layout_arg());
            if let Some(inputs) = o.split_inputs_arg() {
                args.push("--inputs".into());
                args.push(inputs);
            }
            if o.split.split_no_kbm && !o.has_kbm_player() {
                args.push("--no-kbm".into());
            }
            if !o.split_stagger.is_empty() && !o.split_stagger.eq_ignore_ascii_case("smart") {
                args.push("--stagger".into());
                args.push(o.split_stagger.clone());
            }
            if o.split.split_no_sync {
                args.push("--no-sync".into());
            }
            let scale = o.effective_split_render_scale();
            if scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
                args.push("--render-scale".into());
                args.push("auto".into());
            } else if scale < 100 {
                args.push("--render-scale".into());
                args.push(scale.to_string());
            }
            if o.split.split_no_upscale {
                args.push("--no-upscale".into());
            }
            if let Some(fps) = o.split_fps.to_arg() {
                args.push("--fps".into());
                args.push(fps);
            }
            if o.split.split_no_vram_budget {
                args.push("--no-vram-budget".into());
            }
            if o.split.split_no_cpu_balance {
                args.push("--no-cpu-balance".into());
            }
            if o.split_monitor >= 2 {
                args.push("--monitor".into());
                args.push(o.split_monitor.to_string());
            }
            if o.split_audio_per_display
                .unwrap_or(self.settings.prefs.ui.audio_per_display)
            {
                args.push("--audio-per-display".into());
            }
            if let Some(outputs) = o.split_audio_outputs_arg() {
                args.push("--audio-outputs".into());
                args.push(outputs);
            }
            if o.split_companion {
                args.push("--companion".into());
            }
        } else if o.players >= 2 && g.source != GameSource::Xbox {
            args.push("--multi-instance".into());
        } else if o.play_as >= 2 && g.source != GameSource::Xbox {
            // Alone, as another player: that player's saves and name.
            args.push("--player".into());
            args.push(
                o.play_as
                    .min(peerparty_protocol::saves::MAX_PLAYERS as u8)
                    .to_string(),
            );
        }
        // The game page's network switch, said on the command line too, so a .bat or a
        // copied command keeps it even where ui.json says otherwise.
        if o.official_servers {
            args.push("--set".into());
            args.push("network=official".into());
        }
        args.push(
            o.exe
                .clone()
                .unwrap_or_else(|| g.exe.clone())
                .to_string_lossy()
                .into_owned(),
        );
        args.extend(store::split_args(&o.args));
        args
    }

    pub(in crate::desktop) fn play(&mut self, key: &str) {
        let Some(g) = self.lib.game(key).cloned() else {
            return;
        };
        let mut o = self.settings.options(key);
        // An Xbox app game runs one copy per PC.
        if g.source == GameSource::Xbox {
            o.players = 1;
            o.split_screen = false;
        }
        // No bursts of copies, whatever asks (a stuck key, a held button, a script):
        // another instance only once the last one has had a few seconds to start.
        if self
            .sessions
            .sessions
            .iter()
            .any(|s| s.key == key && s.started.elapsed() < START_GUARD)
        {
            self.say(t!("snack.still_starting", game = g.name), false);
            return;
        }
        // A copy waiting for its turn (the two-player start's second): Play starts it
        // now, rather than turning the player away or adding a third.
        if self.sessions.pending.iter().any(|p| p.key == key) {
            self.start_pending_now(key);
            return;
        }
        let running = self.sessions.running(key);
        if !running.is_empty() {
            return;
        }
        self.diag.results.remove(key);
        self.diag.pending.retain(|d| d.key != key);
        let first = 1;
        let split_players = if o.uses_split_screen() && g.source != GameSource::Xbox {
            o.players.clamp(
                2,
                peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
            )
        } else {
            0
        };
        let plan = plan(
            self.command(&g, &o),
            o.players,
            o.split_screen,
            false,
            g.source == GameSource::Xbox,
        );
        if self.shell.embedded_live_session {
            self.modals.pending_switch_game = Some(SwitchGameRequest {
                key: key.into(),
                name: g.name.clone(),
                args: plan.now,
                split_players,
                solo_slot: None,
            });
            return;
        }
        #[cfg(unix)]
        if split_players >= 2 {
            let target_exe = o.exe.as_deref().unwrap_or(&g.exe);
            match self
                .backend
                .linux_check_and_run_handoff(crate::backend::LinuxHandoffRequest {
                    game_name: &g.name,
                    source: g.source,
                    official_servers: o.official_servers,
                    exe: target_exe,
                    args: &plan.now,
                    split_layout: o.effective_split_layout(),
                    split_custom_layout: &o.split_custom_layout,
                    split_monitor: o.split_monitor,
                    split_companion: o.split_companion,
                    players: split_players,
                }) {
                Ok(true) => {
                    self.say(t!("snack.handoff_switching", game = g.name), true);
                    return;
                }
                Ok(false) => {}
                Err(e) => {
                    self.say(t!("snack.cant_start", error = e), false);
                    return;
                }
            }
        }
        if self.shell.inprocess_split_enabled && split_players >= 2 {
            // Defer `ctx.forget_all_images()` to `shell_win`'s launch handoff so this click
            // frame never frees cover textures while its own Library meshes are still in flight.
            self.sessions.spark = Some((
                Instant::now(),
                self.sessions.next_session.wrapping_mul(7919),
            ));
            self.say(
                t!("snack.started_split", game = g.name, n = split_players),
                true,
            );
            self.shell.pending_inprocess_split =
                Some((key.into(), g.name.clone(), plan.now, split_players));
            return;
        }
        // Evict all decoded library cover art immediately before launching so game RAM/VRAM stays clean.
        self.ctx.forget_all_images();
        if !self.spawn(key, &g.name, plan.now, first, split_players) {
            return;
        }
        self.sessions.spark = Some((
            Instant::now(),
            self.sessions.next_session.wrapping_mul(7919),
        ));
        match plan.later {
            Some(args) => {
                let delay = self.settings.second_delay.max(1);
                self.sessions.pending.push(PendingStart {
                    at: Instant::now() + Duration::from_secs(delay as u64),
                    key: key.into(),
                    name: g.name.clone(),
                    args,
                    player: first + 1,
                });
                self.sessions.sync_pending_count();
                // The window minimizes once the second copy has started (`tick`): until
                // then its countdown, Start now and Cancel stay in view.
                self.say(t!("snack.started_two", game = g.name, n = delay), true);
            }
            None if split_players >= 2 => {
                self.say(
                    t!("snack.started_split", game = g.name, n = split_players),
                    true,
                );
                self.minimize_after_start();
                #[cfg(unix)]
                if self.backend.linux_in_gamescope() {
                    self.hide_for_gamescope_session();
                }
            }
            None => {
                self.say(t!("snack.started", game = g.name), true);
                self.minimize_after_start();
                #[cfg(unix)]
                if self.backend.linux_in_gamescope() {
                    self.hide_for_gamescope_session();
                }
            }
        }
    }

    /// Starts a game's waiting copy now (Play, or Start now on the Now playing card).
    pub(in crate::desktop) fn start_pending_now(&mut self, key: &str) {
        let Some(i) = self.sessions.pending.iter().position(|p| p.key == key) else {
            return;
        };
        let p = self.sessions.pending.remove(i);
        self.sessions.sync_pending_count();
        if self.spawn(&p.key, &p.name, p.args, p.player, 0) {
            self.sessions.spark = Some((
                Instant::now(),
                self.sessions.next_session.wrapping_mul(7919),
            ));
            self.say(t!("snack.started", game = p.name), true);
            self.minimize_after_start();
            #[cfg(unix)]
            if self.backend.linux_in_gamescope() {
                self.hide_for_gamescope_session();
            }
        }
    }

    /// Close all on the Now playing card.
    pub(in crate::desktop) fn close_all(&mut self) {
        let asked = self.sessions.close_all(&*self.backend);
        self.say(t!("snack.closing_all", n = asked), asked > 0);
    }

    /// Cancel on the Now playing card: the waiting copy won't start.
    pub(in crate::desktop) fn cancel_pending(&mut self, key: &str) {
        if let Some(i) = self.sessions.pending.iter().position(|p| p.key == key) {
            let p = self.sessions.pending.remove(i);
            self.sessions.sync_pending_count();
            self.say(
                t!("snack.copy_cancelled", game = p.name, player = p.player),
                true,
            );
        }
    }

    /// Under Gamescope (SteamOS Game Mode), yields Gamescope focus from the launcher window
    /// while a child session owns the single display by stamping `STEAM_GAME = 0` and lowering
    /// it — keeping the window mapped so Gamescope never drops back to Steam UI and eframe's
    /// redraw loop never stalls when the session closes.
    #[cfg(unix)]
    pub(in crate::desktop) fn hide_for_gamescope_session(&mut self) {
        if self.window.hidden_for_session {
            return;
        }
        self.window.hidden_for_session = true;
        peerparty_rt::logging::shell_note(
            "ui: yielding Gamescope launcher focus while child session runs",
        );
        self.backend.set_gamescope_app_focus(false);
    }

    /// "After launch: minimize": out of the game's way, once the spark has shown.
    /// Skipped under Gamescope (SteamOS Gaming Mode) where the single fullscreen window
    /// should not be minimized.
    pub(in crate::desktop) fn minimize_after_start(&self) {
        #[cfg(unix)]
        if self.backend.linux_in_gamescope() {
            return;
        }
        if self.settings.after_launch == "minimize" {
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(700));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            });
        }
    }

    /// Starts peerparty.exe for a game; a thread of its own waits for it to end.
    pub(in crate::desktop) fn spawn(
        &mut self,
        key: &str,
        name: &str,
        args: Vec<String>,
        player: u8,
        split_players: u8,
    ) -> bool {
        match self
            .sessions
            .spawn(super::super::session_mgr::SpawnSessionArgs {
                ctx: &self.ctx,
                backend: &self.backend,
                key,
                name,
                args,
                player,
                split_players,
            }) {
            Ok(()) => true,
            Err(e) => {
                self.say(t!("snack.cant_start", error = e), false);
                false
            }
        }
    }
}
