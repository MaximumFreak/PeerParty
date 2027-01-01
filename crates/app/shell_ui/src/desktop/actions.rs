use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use super::*;
use crate::backend::{GameEntry as Game, GameSource as Source};
use peerparty_rt::store::Settings;
use peerparty_rt::t;

mod launch;
mod ops;
pub(in crate::desktop) use ops::AnalyzeRunEndArgs;

#[cfg(test)]
pub(super) use super::actions_helpers::{Plan, bat_arg, plan};
#[cfg(all(test, windows))]
pub(super) use super::actions_helpers::{bat_file, bat_text};
pub(super) use super::actions_helpers::{
    compat_worker, icon_worker, source_name, start_scan, why_text,
};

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
        self.lib.rescan(&self.ctx, &self.settings, &self.backend);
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
    pub(super) fn visible(&self) -> Arc<[usize]> {
        let mut cache = self.lib.cache.lock();
        cache.sync_visible(&self.lib, &self.settings);
        Arc::clone(&cache.visible)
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

    /// Picks up settings a running game's overlay changed (they live in the same file).
    pub(super) fn reload_prefs(&mut self) {
        // Looked at twice a second, not every frame (a file's time is a system call).
        let polled = self.settings_sync.saver.poll_done();
        match self
            .settings_sync
            .apply_poll_done(&mut self.settings, polled)
        {
            settings_sync::PollAction::FlushSync => self.save_settings(),
            settings_sync::PollAction::ForceReload => self.settings_sync.checked_at = None,
            settings_sync::PollAction::None => {}
        }
        if self.settings_sync.saver.in_flight() {
            return;
        }
        if !self.settings_sync.should_check_disk(Instant::now()) {
            return;
        }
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
                peerparty_rt::logging::shell_note(
                    "settings: game options changed in ui.json by another PeerParty (a session's Layout Studio, say): taken in",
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
                    self.ctx.request_repaint_after(Duration::from_millis(300));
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
                    self.ctx.request_repaint_after(Duration::from_millis(100));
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
                self.sessions.sync_pending_count();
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
                self.analyze_run_end(AnalyzeRunEndArgs {
                    key: s.key.clone(),
                    players,
                    started_wall: s.started_wall,
                    run_duration,
                    exit_code: code,
                    stderr: stderr_text,
                    user_closed: s.user_closed,
                });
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
            self.nav.reset_idle_pointer = true;
            if self.window.couch_mode || self.steamos.on_steamos {
                self.nav.pad_mode = true;
                widgets::set_nav_mode(&self.ctx, true);
            }
            self.window.invalidate_couch_zoom();
            peerparty_rt::logging::shell_note(
                "ui: session ended; restored Gamescope launcher window",
            );
            self.backend.set_gamescope_app_focus(true);
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.sessions.pending.iter().any(|p| p.at <= now) {
            let (due, wait): (Vec<PendingStart>, Vec<PendingStart>) =
                std::mem::take(&mut self.sessions.pending)
                    .into_iter()
                    .partition(|p| p.at <= now);
            self.sessions.pending = wait;
            let mut started = false;
            for p in due {
                started |= self.spawn(&p.key, &p.name, p.args, p.player, 0);
            }
            self.sessions.sync_pending_count();
            if started {
                // Two players on this PC: the window kept the countdown in view until now.
                self.minimize_after_start();
                #[cfg(unix)]
                if self.backend.linux_in_gamescope() {
                    self.hide_for_gamescope_session();
                }
            }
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
            self.backend.set_background(back);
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
                Action::Reveal(p) => self.backend.reveal(&p),
                Action::MakeBat(k) => self.make_bat(&k),
                Action::FixFirewall(exe, public) => self.fix_firewall(exe, public),
                Action::Saves(k, op) => {
                    self.saves_op(&k, op);
                }
                Action::UploadLogs => {
                    let c = self.ctx.clone();
                    self.backend
                        .start_log_upload(Box::new(move || c.request_repaint()));
                    self.views.current = crate::ShellTab::Settings;
                    self.views.settings_tab = settings::Tab::Help;
                }
                Action::DismissDiag(k) => {
                    self.diag.results.remove(&k);
                }
            }
        }
    }

    pub(super) fn add_game(&mut self) {
        if self.shell.embedded_live_session {
            self.say(t!("shell.file_dialogs_desktop"), false);
            return;
        }
        let Some(exe) = self.backend.pick_exe(None, t!("dialog.add_game")) else {
            return;
        };
        let key = store::key_of(&exe);
        if !self.settings.added.iter().any(|p| store::key_of(p) == key) {
            self.settings.added.push(exe.clone());
            self.save_settings();
        }
        self.rebuild();
        self.views.current = crate::ShellTab::Library;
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
        let Some(dir) = self.backend.pick_folder(t!("dialog.add_folder")) else {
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
        let backend = Arc::clone(&self.backend);
        std::thread::spawn(move || {
            let _ = tx.send(backend.signal_invite(true));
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
}
