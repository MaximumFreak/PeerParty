use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Rect};
use peerparty_launcher_scan::compat;

use super::scan::{Found, Game, Source};
use super::store::{GameOptions, Settings};
use super::*;
use crate::firewall;
use crate::platform;
use crate::t;

impl App {
    pub(super) fn rebuild(&mut self) {
        self.lib.rebuild(&self.settings);
    }

    /// `rekey_moved` once a whole scan is in (until then the game may not be).
    pub(super) fn rekey_moved_games(&mut self) {
        if rekey_moved(&mut self.settings, &self.lib.entries) {
            self.save_settings();
            self.rebuild();
        }
    }

    pub(super) fn rescan(&mut self) {
        self.lib.rescan(&self.ctx, &self.settings);
    }

    pub(super) fn hidden(&self, key: &str) -> bool {
        let mut cache = self.lib.cache.lock();
        cache.sync_hidden(&self.settings.hidden);
        cache.hidden_keys.contains(key)
    }

    /// Where a game came from, as the player sees it.
    pub(super) fn origin(&self, g: &Game, key: &str) -> &'static str {
        if g.source == Source::Added && !self.is_added(key) {
            t!("source.recent")
        } else {
            source_name(g.source)
        }
    }

    pub(super) fn is_added(&self, key: &str) -> bool {
        let mut cache = self.lib.cache.lock();
        cache.sync_added(&self.settings.added);
        cache.added_keys.contains(key)
    }

    /// The filters with games in them, in order, and how many each has.
    pub(super) fn categories(&self) -> Vec<(Category, usize)> {
        let mut cache = self.lib.cache.lock();
        cache.sync_counts(&self.lib, &self.settings);
        cache.categories.clone()
    }

    /// What the grid shows: the filter, or All narrowed by the search.
    pub(super) fn visible(&self) -> Vec<usize> {
        let mut cache = self.lib.cache.lock();
        cache.sync_visible(&self.lib, &self.settings);
        cache.visible.clone()
    }

    /// Number of games currently visible in the Library (zero allocation on cache hit).
    pub(super) fn visible_len(&self) -> usize {
        let mut cache = self.lib.cache.lock();
        cache.sync_visible(&self.lib, &self.settings);
        cache.visible.len()
    }

    /// Whether the current Library filter/search has no matching games.
    pub(super) fn visible_is_empty(&self) -> bool {
        self.visible_len() == 0
    }

    pub(super) fn say(&mut self, msg: impl Into<String>, ok: bool) {
        self.say_tone(msg, if ok { SnackTone::Ok } else { SnackTone::Error });
    }

    pub(super) fn say_tone(&mut self, msg: impl Into<String>, tone: SnackTone) {
        self.modals.snack = Some(Snack {
            text: msg.into(),
            tone,
            at: Instant::now(),
        });
    }

    /// peerparty.exe's arguments for a game with these options.
    pub(super) fn command(&self, g: &Game, o: &GameOptions) -> Vec<String> {
        let mut args = Vec::new();
        // Never --copy-saves: that is for one start only (`plan`), not for a command line
        // kept in a .bat or copied from the game's page.
        if o.uses_split_screen() && g.source != Source::Xbox {
            args.push("--split-screen".into());
            args.push("--instances".into());
            args.push(
                o.players
                    .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8)
                    .to_string(),
            );
            args.push("--layout".into());
            args.push(o.split_layout_arg());
            if let Some(inputs) = o.split_inputs_arg() {
                args.push("--inputs".into());
                args.push(inputs);
            }
            if o.split_no_kbm && !o.has_kbm_player() {
                args.push("--no-kbm".into());
            }
            if !o.split_stagger.is_empty() && !o.split_stagger.eq_ignore_ascii_case("smart") {
                args.push("--stagger".into());
                args.push(o.split_stagger.clone());
            }
            if o.split_no_sync {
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
            if o.split_no_upscale {
                args.push("--no-upscale".into());
            }
            if let Some(fps) = o.split_fps.to_arg() {
                args.push("--fps".into());
                args.push(fps);
            }
            if o.split_no_vram_budget {
                args.push("--no-vram-budget".into());
            }
            if o.split_no_cpu_balance {
                args.push("--no-cpu-balance".into());
            }
            if o.split_monitor >= 2 {
                args.push("--monitor".into());
                args.push(o.split_monitor.to_string());
            }
            if o.split_audio_per_display
                .unwrap_or(self.settings.prefs.audio_per_display)
            {
                args.push("--audio-per-display".into());
            }
            if o.split_audio_outputs.iter().any(|s| !s.trim().is_empty()) {
                args.push("--audio-outputs".into());
                args.push(o.split_audio_outputs.join(","));
            }
        } else if o.players >= 2 && g.source != Source::Xbox {
            args.push("--multi-instance".into());
        } else if o.play_as >= 2 && g.source != Source::Xbox {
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

    pub(super) fn play(&mut self, key: &str) {
        let Some(g) = self.lib.game(key).cloned() else {
            return;
        };
        let mut o = self.settings.options(key);
        // An Xbox app game runs one copy per PC.
        if g.source == Source::Xbox {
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
        let split_players = if o.uses_split_screen() && g.source != Source::Xbox {
            o.players
                .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8)
        } else {
            0
        };
        let plan = plan(
            self.command(&g, &o),
            o.players,
            o.split_screen,
            false,
            g.source == Source::Xbox,
        );
        #[cfg(unix)]
        if split_players >= 2 {
            let in_gs = crate::backend::linux::display::in_gamescope();
            let can_ho = crate::backend::linux::handoff::can_handoff_to_plasma();
            let drm_n = if in_gs && can_ho {
                crate::backend::linux::display::connected_drm_count()
            } else {
                0
            };
            let multi_mon = crate::backend::linux::handoff::layout_targets_multiple_monitors(
                o.effective_split_layout(),
                &o.split_custom_layout,
                o.split_monitor,
                split_players,
                drm_n,
            );
            if crate::backend::linux::handoff::needs_gamescope_handoff(
                in_gs,
                can_ho,
                split_players,
                multi_mon,
                drm_n,
            ) {
                let target_exe = o.exe.as_deref().unwrap_or(&g.exe);
                let matched_steam = crate::backend::linux::scan::steam_dir()
                    .map(|root| crate::backend::linux::proton::steam_libraries(&root))
                    .is_some_and(|libs| {
                        crate::backend::linux::proton::match_steam_app(target_exe, &libs).is_some()
                    });
                let requires_steam = crate::backend::linux::handoff::game_requires_steam_client(
                    g.source == Source::Steam,
                    matched_steam,
                    o.official_servers,
                    &plan.now,
                );
                crate::launch::shell_note(&format!(
                    "handoff: classified {:?} -> requires_steam_client={requires_steam} (source={:?}, matched_steam={matched_steam}, official={})",
                    g.name, g.source, o.official_servers
                ));
                match crate::backend::linux::handoff::initiate_handoff(
                    &g.name,
                    plan.now.clone(),
                    requires_steam,
                ) {
                    Ok(()) => {
                        self.say(t!("snack.handoff_switching", game = g.name), true);
                        return;
                    }
                    Err(e) => {
                        self.say(t!("snack.cant_start", error = e), false);
                        return;
                    }
                }
            }
        }
        if self.shell.embedded_live_session {
            self.modals.pending_switch_game = Some(SwitchGameRequest {
                key: key.into(),
                name: g.name.clone(),
                args: plan.now,
                split_players,
            });
            return;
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
                if crate::backend::linux::display::in_gamescope() {
                    self.hide_for_gamescope_session();
                }
            }
            None => {
                self.say(t!("snack.started", game = g.name), true);
                self.minimize_after_start();
                #[cfg(unix)]
                if crate::backend::linux::display::in_gamescope() {
                    self.hide_for_gamescope_session();
                }
            }
        }
    }

    /// Starts a game's waiting copy now (Play, or Start now on the Now playing card).
    pub(super) fn start_pending_now(&mut self, key: &str) {
        let Some(i) = self.sessions.pending.iter().position(|p| p.key == key) else {
            return;
        };
        let p = self.sessions.pending.remove(i);
        if self.spawn(&p.key, &p.name, p.args, p.player, 0) {
            self.sessions.spark = Some((
                Instant::now(),
                self.sessions.next_session.wrapping_mul(7919),
            ));
            self.say(t!("snack.started", game = p.name), true);
            self.minimize_after_start();
            #[cfg(unix)]
            if crate::backend::linux::display::in_gamescope() {
                self.hide_for_gamescope_session();
            }
        }
    }

    /// Close all on the Now playing card.
    pub(super) fn close_all(&mut self) {
        let asked = self.sessions.close_all();
        self.say(t!("snack.closing_all", n = asked), asked > 0);
    }

    /// Cancel on the Now playing card: the waiting copy won't start.
    pub(super) fn cancel_pending(&mut self, key: &str) {
        if let Some(i) = self.sessions.pending.iter().position(|p| p.key == key) {
            let p = self.sessions.pending.remove(i);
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
    pub(super) fn hide_for_gamescope_session(&mut self) {
        if self.window.hidden_for_session {
            return;
        }
        self.window.hidden_for_session = true;
        eprintln!("peerparty: ui: yielding Gamescope launcher focus while child session runs");
        crate::host::set_gamescope_launcher_focus(false);
    }

    /// "After launch: minimize": out of the game's way, once the spark has shown.
    /// Skipped under Gamescope (SteamOS Gaming Mode) where the single fullscreen window
    /// should not be minimized.
    pub(super) fn minimize_after_start(&self) {
        #[cfg(unix)]
        if crate::backend::linux::display::in_gamescope() {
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
    pub(super) fn spawn(
        &mut self,
        key: &str,
        name: &str,
        args: Vec<String>,
        player: u8,
        split_players: u8,
    ) -> bool {
        match self
            .sessions
            .spawn(&self.ctx, key, name, args, player, split_players)
        {
            Ok(()) => true,
            Err(e) => {
                self.say(t!("snack.cant_start", error = e), false);
                false
            }
        }
    }

    /// Picks up settings a running game's overlay changed (they live in the same file).
    pub(super) fn reload_prefs(&mut self) {
        // Looked at twice a second, not every frame (a file's time is a system call).
        thread_local!(static CHECKED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) });
        if let Some((saved, modified)) = self.settings_sync.saver.poll_done()
            && !self.settings_sync.saver.in_flight()
        {
            self.settings = self.settings.merged_with(&self.settings_sync.base, &saved);
            self.settings_sync.base = saved;
            self.settings_sync.seen = modified;
        }
        if self.settings_sync.saver.in_flight() {
            return;
        }
        if CHECKED
            .get()
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(500))
        {
            return;
        }
        CHECKED.set(Some(std::time::Instant::now()));
        let m = store::Settings::modified();
        if m.is_some() && m != self.settings_sync.seen {
            let loaded = Settings::load();
            if loaded.unread {
                return;
            }
            self.settings_sync.seen = m;
            // All of it, not just the preferences: a split-screen session's Layout
            // Studio saves a game's layout and VSync, and the next start from this
            // window built its command line from the options as they were before.
            let merged = self.settings.merged_with(&self.settings_sync.base, &loaded);
            let games_changed = merged.games != self.settings.games;
            self.settings = merged;
            self.settings_sync.base = loaded.clone();
            self.settings_sync.saver.set_base(loaded);
            if games_changed {
                eprintln!(
                    "peerparty: settings: game options changed in ui.json by another PeerParty (a session's Layout Studio, say): taken in"
                );
            }
        }
    }

    pub(super) fn save_settings(&mut self) {
        if !self.settings_sync.saver.save(self.settings.clone()) {
            let saved = self.settings.save_over(&self.settings_sync.base);
            self.settings = saved.clone();
            self.settings_sync.base = saved;
            self.settings_sync.seen = store::Settings::modified();
        }
    }

    /// Starts due second copies, notices games that ended, and keeps the process out of
    /// a game's way while the window is behind it.
    pub(super) fn tick(&mut self) {
        let now = Instant::now();
        self.reload_prefs();
        self.lib.poll_game_scans();
        self.saves_view.poll();
        if let Some(rx) = &self.checks.fixing {
            match rx.try_recv() {
                Ok((msg, ok)) => {
                    self.checks.fixing = None;
                    self.checks.firewall.forget();
                    self.say(msg, ok);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.ctx.request_repaint_after(Duration::from_millis(300))
                }
                Err(_) => self.checks.fixing = None,
            }
        }
        if let Some(rx) = &self.checks.inviting {
            match rx.try_recv() {
                Ok(taken) => {
                    self.checks.inviting = None;
                    self.say(
                        if taken {
                            t!("snack.invite_sent")
                        } else {
                            t!("snack.invite_none")
                        },
                        taken,
                    );
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.ctx.request_repaint_after(Duration::from_millis(100))
                }
                Err(_) => self.checks.inviting = None,
            }
        }
        // Copies that ended first: a first copy that failed at once takes its waiting
        // second copy with it, even when that one is due in this same frame.
        while let Ok((id, code)) = self.sessions.ended_rx.try_recv() {
            let Some(i) = self.sessions.sessions.iter().position(|s| s.id == id) else {
                continue;
            };
            let s = self.sessions.sessions.remove(i);
            // The game's last copy closed before the next one's turn: that one isn't
            // started on its own after everything has closed.
            let last_copy = !self.sessions.sessions.iter().any(|o| o.key == s.key);
            if last_copy {
                self.sessions.pending.retain(|p| p.key != s.key);
            }
            let run_duration = s.started.elapsed();
            let stderr_text = s.stderr.lock().clone();
            // PeerParty returns the game's own exit code; only a quick failure is news.
            if code != Some(0) && run_duration < Duration::from_secs(20) {
                let why = why_text(&stderr_text)
                    .unwrap_or_else(|| t!("snack.exited_at_once").to_string());
                // A split-screen session is one start, not player 1's alone.
                let text = if s.split_players >= 2 {
                    t!("snack.didnt_start_split", game = s.name, why = why)
                } else {
                    t!("snack.didnt_start", game = s.name, n = s.player, why = why)
                };
                self.say(text, false);
            }
            if last_copy {
                let players = s
                    .split_players
                    .max(self.settings.options(&s.key).players.max(1));
                self.analyze_run_end(
                    s.key.clone(),
                    players,
                    s.started_wall,
                    run_duration,
                    code,
                    stderr_text,
                    s.user_closed,
                );
            }
            self.lib.reload_recent();
            self.lib.rebuild(&self.settings);
        }
        self.poll_diagnostics();
        #[cfg(unix)]
        if self.window.hidden_for_session
            && self.sessions.sessions.is_empty()
            && self.sessions.pending.is_empty()
        {
            self.window.hidden_for_session = false;
            self.idle_shell.reset_idle_pointer();
            if self.window.couch_mode || self.steamos.on_steamos {
                self.nav.pad_mode = true;
                widgets::set_nav_mode(true);
            }
            self.window.invalidate_couch_zoom();
            eprintln!("peerparty: ui: session ended; restored Gamescope launcher window");
            crate::host::set_gamescope_launcher_focus(true);
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        let (due, wait): (Vec<PendingStart>, Vec<PendingStart>) =
            std::mem::take(&mut self.sessions.pending)
                .into_iter()
                .partition(|p| p.at <= now);
        self.sessions.pending = wait;
        let mut started = false;
        for p in due {
            started |= self.spawn(&p.key, &p.name, p.args, p.player, 0);
        }
        if started {
            // Two players on this PC: the window kept the countdown in view until now.
            self.minimize_after_start();
        }
        if let Some(next) = self.sessions.pending.iter().map(|p| p.at).min() {
            // The countdown shows seconds.
            self.ctx.request_repaint_after(
                next.saturating_duration_since(now)
                    .min(Duration::from_secs(1)),
            );
        }
        if let Some(lasts) = self
            .modals
            .snack
            .as_ref()
            .and_then(|s| s.lasts().map(|l| (l, s.at)))
        {
            let left = lasts.0.saturating_sub(lasts.1.elapsed());
            if left.is_zero() {
                self.modals.snack = None;
            } else {
                self.ctx.request_repaint_after(left);
            }
        }
        let front = self.ctx.input(|i| i.focused);
        let back = !front && !self.sessions.sessions.is_empty();
        if back != self.sessions.background {
            self.sessions.background = back;
            platform::background(back);
        }
    }

    pub(super) fn apply(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Select(k) => self.select_game(Some(k)),
                Action::Play(k) => {
                    self.select_game(Some(k.clone()));
                    self.play(&k);
                }
                Action::Hide(k, hide) => {
                    self.settings.hidden.retain(|h| *h != k);
                    if hide {
                        if let Some(name) = self.lib.game(&k).map(|g| g.name.clone()) {
                            self.say(
                                t!("snack.hidden", game = name, list = t!("filter.hidden")),
                                true,
                            );
                        }
                        if self.lib.category != Category::Hidden
                            && self.lib.selected.as_deref() == Some(k.as_str())
                        {
                            self.select_game(None);
                        }
                        self.settings.hidden.push(k);
                    }
                    self.save_settings();
                }
                Action::Reveal(p) => platform::reveal(&p),
                Action::MakeBat(k) => self.make_bat(&k),
                Action::FixFirewall(exe, public) => self.fix_firewall(exe, public),
                Action::Saves(k, op) => self.saves_op(&k, op),
                Action::UploadLogs => {
                    let c = self.ctx.clone();
                    crate::log_upload::start_in_background(move || c.request_repaint());
                    self.views.current = View::Settings;
                    self.views.settings_tab = settings::Tab::Help;
                }
                Action::DismissDiag(k) => {
                    self.diag.results.remove(&k);
                }
            }
        }
    }

    /// Runs post-run log analysis off the UI thread after a game session finishes.
    pub(super) fn analyze_run_end(
        &mut self,
        key: String,
        players: u8,
        started_wall: SystemTime,
        run_duration: Duration,
        exit_code: Option<i32>,
        stderr: String,
        user_closed: bool,
    ) {
        let Some(g) = self.lib.game(&key) else { return };
        let o = self.settings.options(&key);
        let exe = o.exe.unwrap_or_else(|| g.exe.clone());
        let official = o.official_servers;
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        let log_dir = crate::platform::logs_dir();
        std::thread::spawn(move || {
            let logs = crate::diagnostics::find_run_logs(&log_dir, &exe, started_wall);
            let diag = crate::diagnostics::analyze_logs(
                &logs,
                exit_code,
                &stderr,
                run_duration,
                official,
                user_closed,
            );
            let _ = tx.send(diag);
            ctx.request_repaint();
        });
        self.diag.pending.push(PendingDiag {
            key,
            players,
            run_duration,
            rx,
        });
    }

    fn poll_diagnostics(&mut self) {
        if self.diag.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.diag.pending);
        let mut waiting = Vec::new();
        for job in pending {
            match job.rx.try_recv() {
                Ok(diag) => {
                    if diag.severity == crate::diagnostics::Severity::Issue {
                        self.diag.results.insert(job.key, diag);
                    } else {
                        self.diag.results.remove(&job.key);
                        if (!diag.sdks.is_empty() || job.players >= 2)
                            && job.run_duration >= Duration::from_secs(15)
                        {
                            let when = SystemTime::now()
                                .duration_since(SystemTime::UNIX_EPOCH)
                                .map_or(0, |d| d.as_secs());
                            let mut o = self.settings.options(&job.key);
                            o.last_good = Some(store::LastGoodRun {
                                players: job.players.max(1),
                                sdks: diag.sdks,
                                when,
                            });
                            self.settings.games.insert(job.key, o);
                            self.save_settings();
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => waiting.push(job),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            }
        }
        self.diag.pending = waiting;
        if !self.diag.pending.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    /// Asks Windows (as administrator) to let `exe` through the firewall, off this
    /// thread; if that's declined or fails, opens the firewall's settings instead.
    pub(super) fn fix_firewall(&mut self, exe: PathBuf, public: bool) {
        if self.checks.fixing.is_some() {
            return;
        }
        let ctx = self.ctx.clone();
        self.checks.fixing = Some(shared::spawn_firewall_fix(
            self.sessions.peerparty.clone(),
            exe,
            public,
            move || ctx.request_repaint(),
        ));
        self.say(t!("snack.firewall_asking"), true);
    }

    /// The firewall's verdict for a game played through PeerParty (none for an Xbox app
    /// game, whose rules are its package's), with its program.
    pub(super) fn firewall_for(&mut self, key: &str) -> Option<(firewall::Verdict, PathBuf)> {
        let g = self.lib.game(key)?;
        if g.source == Source::Xbox {
            return None;
        }
        let exe = self
            .settings
            .options(key)
            .exe
            .unwrap_or_else(|| g.exe.clone());
        let ctx = self.ctx.clone();
        let v = self
            .checks
            .firewall
            .verdict_nonblocking(&exe, move || ctx.request_repaint())?;
        Some((v, exe))
    }

    pub(super) fn make_bat(&mut self, key: &str) {
        let Some(g) = self.lib.game(key).cloned() else {
            return;
        };
        let o = self.settings.options(key);
        let safe: String = g
            .name
            .chars()
            .filter(|c| !r#"\/:*?"<>|"#.contains(*c))
            .collect();
        let split = o.uses_split_screen() && g.source != Source::Xbox;
        let file = if split {
            format!(
                "{safe} ({}p split screen).bat",
                o.players
                    .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8)
            )
        } else if o.players >= 2 && g.source != Source::Xbox {
            format!("{safe} (2 players).bat")
        } else {
            format!("{safe}.bat")
        };
        let dir = self
            .sessions
            .peerparty
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        if self.shell.embedded_live_session {
            self.say(t!("shell.file_dialogs_desktop"), false);
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title(t!("dialog.save_bat"))
            .set_directory(&dir)
            .set_file_name(&file)
            .add_filter("Batch file", &["bat"])
            .save_file()
        else {
            return;
        };
        let pp = if path.parent() == Some(dir.as_path()) {
            "%~dp0peerparty.exe".to_string()
        } else {
            bat_text(&self.sessions.peerparty.display().to_string())
        };
        let args = self.command(&g, &o);
        let second_after = (!split && o.players >= 2 && g.source != Source::Xbox)
            .then_some(self.settings.second_delay);
        let text = bat_file(&g.name, &pp, &args, second_after);
        match std::fs::write(&path, text) {
            Ok(()) => self.say(t!("snack.saved", path = path.display()), true),
            Err(e) => self.say(
                t!("snack.cant_save", path = path.display(), error = e),
                false,
            ),
        }
    }

    pub(super) fn add_game(&mut self) {
        if self.shell.embedded_live_session {
            self.say(t!("shell.file_dialogs_desktop"), false);
            return;
        }
        let Some(exe) = rfd::FileDialog::new()
            .set_title(t!("dialog.add_game"))
            .add_filter("Programs", &["exe"])
            .pick_file()
        else {
            return;
        };
        let key = store::key_of(&exe);
        if !self.settings.added.iter().any(|p| store::key_of(p) == key) {
            self.settings.added.push(exe.clone());
            self.save_settings();
        }
        self.rebuild();
        self.views.current = View::Library;
        self.select_game(Some(key));
        self.lib.search.clear();
        if self.visible_is_empty() {
            self.lib.category = Category::All;
        }
    }

    pub(super) fn add_folder(&mut self) {
        if self.shell.embedded_live_session {
            self.say(t!("shell.file_dialogs_desktop"), false);
            return;
        }
        let Some(dir) = rfd::FileDialog::new()
            .set_title(t!("dialog.add_folder"))
            .pick_folder()
        else {
            return;
        };
        if !self.settings.folders.contains(&dir) {
            self.settings.folders.push(dir);
            self.save_settings();
            self.rescan();
        }
    }

    /// Asks the game that was last in front (this window is, now) to invite everyone
    /// on the network, off this thread; `tick` says whether a game took it up.
    pub(super) fn invite_everyone(&mut self) {
        if self.checks.inviting.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::signal_invite(true).unwrap_or(false));
            ctx.request_repaint();
        });
        self.checks.inviting = Some(rx);
    }

    pub(super) fn request_icons(&mut self, keys: Vec<String>) {
        for key in keys {
            if self.icons.icons.contains_key(&key) {
                continue;
            }
            let Some(g) = self.lib.game(&key) else {
                continue;
            };
            let exe = self
                .settings
                .options(&key)
                .exe
                .unwrap_or_else(|| g.exe.clone());
            let png = g
                .art
                .clone()
                .filter(|a| a.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")));
            let picture = g.cover.clone().or_else(|| g.art.clone());
            self.icons.icons.insert(key.clone(), IconSlot::Loading);
            let _ = self.icons.tx.send(IconJob {
                key,
                exe,
                png,
                picture,
            });
        }
    }

    // ---- controller and keyboard ----
}

pub(super) fn bat_text(s: &str) -> String {
    s.replace('%', "%%")
}

/// One argument on a .bat file's command line, read twice: by cmd, which acts on
/// `& | < > ^ ( )` outside quotes (a folder named `Rock & Stone` would end the command
/// at its `&` and run the rest as another), then by peerparty.exe, which splits the
/// line by the C runtime's rules (`main::quote`): there `\"` is a quote inside the
/// argument, so backslashes before a quote are doubled (`-dir=C:\My Saves\` would
/// otherwise run into the next argument). Quoted when it's empty or holds a space or
/// a character cmd acts on.
///
/// An argument with a `"` in it can't simply be quoted: each `"` turns cmd's own
/// quoting on or off, so `a"&x&"b` would run `x`. Then every character cmd acts on,
/// the quotes included, gets cmd's escape `^`: cmd never sees a quote, acts on
/// nothing and drops the carets. A line break can't be in a .bat line at all; control
/// characters other than a tab are left out.
pub(super) fn bat_arg(a: &str) -> String {
    let a: String = bat_text(a)
        .chars()
        .filter(|c| *c == '\t' || !c.is_control())
        .collect();
    if a.contains('"') {
        let mut out = String::new();
        for c in crate::crt_quote(&a).chars() {
            if "\"&|<>^()".contains(c) {
                out.push('^');
            }
            out.push(c);
        }
        out
    } else if a.is_empty() || a.contains(|c: char| c.is_whitespace() || "&|<>^()!,;=".contains(c)) {
        crate::crt_quote(&a)
    } else {
        a
    }
}

/// What Play starts, from the game's command (`App::command`).
#[derive(Debug, PartialEq)]
pub(super) struct Plan {
    /// The copy started now.
    pub(super) now: Vec<String>,
    /// Two players on this PC: the second copy, started after the wait.
    pub(super) later: Option<Vec<String>>,
}

/// Drops leading `--split-screen` and its companion split-screen flags from a command
/// line so adding one more copy alongside a running session starts a single
/// `--multi-instance` copy rather than a second split-screen session.
pub(super) fn strip_split_flags(args: &[String]) -> Vec<String> {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--split-screen" | "--no-kbm" | "--no-sync" | "--no-upscale" | "--no-vram-budget"
            | "--no-cpu-balance" => i += 1,
            "--instances" | "--layout" | "--inputs" | "--names" | "--stagger"
            | "--render-scale" | "--fps" | "--monitor" => i += 2,
            _ => break,
        }
    }
    args[i.min(args.len())..].to_vec()
}

/// With a copy running, Play starts exactly one more, with --multi-instance (else the
/// game's single-instance check hands focus to the running copy and quits). With
/// nothing running and split screen on, one peerparty.exe starts every copy in a shared
/// window; with split screen off and two players on this PC, the second copy follows
/// later. (Which player each copy is, and its saves, the launch decides: launch.rs
/// `players_saves`.)
pub(super) fn plan(
    command: Vec<String>,
    players: u8,
    split_screen: bool,
    running: bool,
    xbox: bool,
) -> Plan {
    let split = split_screen && players >= 2 && !xbox;
    if running {
        let now = if command.first().is_some_and(|a| a == "--split-screen") {
            let mut rest = strip_split_flags(&command);
            rest.insert(0, "--multi-instance".into());
            rest
        } else {
            let mut cmd = command;
            if !xbox && cmd.first().is_none_or(|a| a != "--multi-instance") {
                cmd.insert(0, "--multi-instance".into());
            }
            cmd
        };
        return Plan { now, later: None };
    }
    if split {
        return Plan {
            now: command,
            later: None,
        };
    }
    let later = (players >= 2 && !xbox).then(|| command.clone());
    Plan {
        now: command,
        later,
    }
}

/// The .bat that starts a game through peerparty (`pp`, as the file names it) with
/// `args`; with `second_after`, twice, that many seconds apart, for two players on this
/// PC (`start /b`: peerparty.exe is a windowed program, so it changes nothing for it,
/// and a console program in its place gets no window of its own). Names beyond ASCII
/// are written as UTF-8, which cmd reads once told to (it reads
/// the file in the console's own code page otherwise, and wouldn't find the game).
pub(super) fn bat_file(name: &str, pp: &str, args: &[String], second_after: Option<u32>) -> String {
    let line = args
        .iter()
        .map(|a| bat_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    // A comment, on one line.
    let name: String = bat_text(name).chars().filter(|c| !c.is_control()).collect();
    let body = match second_after {
        Some(delay) => format!(
            "rem Two instances of {name} on this PC through peerparty, for two players.\r\nstart \"\" /b \"{pp}\" {line}\r\ntimeout /t {delay} /nobreak >nul\r\nstart \"\" /b \"{pp}\" {line}\r\n"
        ),
        None => format!(
            "rem {name} through peerparty.\r\n\"{pp}\" {line} %*\r\nif errorlevel 1 pause\r\n"
        ),
    };
    let utf8 = if body.is_ascii() {
        ""
    } else {
        "chcp 65001 >nul\r\n"
    };
    format!("@echo off\r\nsetlocal\r\n{utf8}{body}")
}

/// The name of a game's source.
pub(crate) fn source_name(s: Source) -> &'static str {
    match s {
        Source::Steam => "Steam",
        Source::Epic => "Epic",
        Source::Gog => "GOG",
        Source::Xbox => "Xbox",
        Source::Folder => t!("source.folder"),
        Source::Added => t!("source.added"),
    }
}

/// PeerParty's mark: delegates to the shared 3-node brand mark (`ui/shared.rs`).
pub(crate) fn brand_mark(p: &egui::Painter, r: Rect) {
    shared::brand_mark(p, r);
}

/// egui's file loader wants `file:///C:/...` on Windows.
pub(crate) fn file_uri(p: &Path) -> String {
    format!("file:///{}", p.display().to_string().replace('\\', "/"))
}

pub(crate) fn start_scan(ctx: &egui::Context, folders: Vec<PathBuf>, tx: Sender<Found>) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let (inner_tx, inner_rx) = channel();
        let forward = std::thread::spawn(move || {
            for f in inner_rx {
                let done = matches!(f, Found::Done);
                if tx.send(f).is_err() {
                    return;
                }
                ctx.request_repaint();
                if done {
                    return;
                }
            }
        });
        scan::scan(folders, inner_tx);
        let _ = forward.join();
    });
}

/// Icons and glow colours, off the UI thread: a folder's icon.png, else the program's
/// own icon; the glow from the game's picture (or that icon).
pub(crate) fn icon_worker(ctx: egui::Context) -> (Sender<IconJob>, Receiver<IconDone>) {
    let (req_tx, req_rx) = channel::<IconJob>();
    let (res_tx, res_rx) = channel();
    std::thread::spawn(move || {
        for job in req_rx {
            let thumb = |p: &Path, side: u32| {
                image::open(p).ok().map(|img| {
                    let img = img.thumbnail(side, side).to_rgba8();
                    platform::Rgba {
                        width: img.width() as usize,
                        height: img.height() as usize,
                        pixels: img.into_raw(),
                    }
                })
            };
            let icon = job
                .png
                .as_deref()
                .and_then(|p| thumb(p, 128))
                .or_else(|| platform::exe_icon(&job.exe, 128));
            let glow = job
                .picture
                .as_deref()
                .and_then(|p| thumb(p, 24))
                .map(|t| t.pixels)
                .or_else(|| icon.as_ref().map(|i| i.pixels.clone()));
            let glow = glow.and_then(|px| theme::glow_of(&px));
            if res_tx
                .send(IconDone {
                    key: job.key,
                    icon,
                    glow,
                })
                .is_err()
            {
                return;
            }
            ctx.request_repaint();
        }
    });
    (req_tx, res_rx)
}

/// Static SDK & anti-cheat compatibility scanner, off the UI thread.
pub(crate) fn compat_worker(ctx: egui::Context) -> (Sender<CompatJob>, Receiver<CompatDone>) {
    let (req_tx, req_rx) = channel::<CompatJob>();
    let (res_tx, res_rx) = channel();
    std::thread::spawn(move || {
        for job in req_rx {
            let info = compat::inspect(&job.exe, &job.dir);
            if res_tx
                .send(CompatDone {
                    key: job.key,
                    exe: job.exe,
                    info,
                })
                .is_err()
            {
                return;
            }
            ctx.request_repaint();
        }
    });
    (req_tx, res_rx)
}

/// Why a game didn't start, from what peerparty.exe wrote: its `peerparty-why:` line in
/// the player's language, else its last line as it is (English), else None.
pub(super) fn why_text(stderr: &str) -> Option<String> {
    let reason = stderr
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("peerparty-why: "))
        .map(|r| {
            let (key, value) = r.split_once('\t').unwrap_or((r, ""));
            (key.trim().to_string(), value.trim().to_string())
        });
    let said = match reason.as_ref().map(|(k, v)| (k.as_str(), v.clone())) {
        Some(("missing", v)) => Some(t!("why.missing", path = v)),
        Some(("not_program", v)) => Some(t!("why.not_program", path = v)),
        Some(("machine", _)) => Some(t!("why.machine").to_string()),
        Some(("elevation", _)) => Some(t!("why.elevation").to_string()),
        Some(("os", v)) => Some(t!("why.os", error = v)),
        Some(("room", _)) => Some(t!("why.room").to_string()),
        Some(("inject", _)) => Some(t!("why.inject").to_string()),
        Some(("exit", v)) => Some(t!("why.exit", code = v)),
        Some(("exit_dll", _)) => Some(t!("why.exit_dll").to_string()),
        Some(("anticheat", v)) => Some(t!("why.anticheat", file = v)),
        _ => None,
    };
    said.or_else(|| {
        let last = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty() && !l.starts_with("peerparty-why: "))?;
        Some(last.trim_start_matches("peerparty: ").to_string())
    })
}
