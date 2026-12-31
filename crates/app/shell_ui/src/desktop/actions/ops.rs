//! Post-run diagnostics, firewall checks/fixes, and `.bat` script generation for `App`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, SystemTime};

use crate::backend::GameSource;
use crate::desktop::actions_helpers::{bat_file, bat_text};
use crate::desktop::{App, PendingDiag, store};
use peerparty_rt::t;
use peerparty_sys::firewall;

pub(in crate::desktop) struct AnalyzeRunEndArgs {
    pub(in crate::desktop) key: String,
    pub(in crate::desktop) players: u8,
    pub(in crate::desktop) started_wall: SystemTime,
    pub(in crate::desktop) run_duration: Duration,
    pub(in crate::desktop) exit_code: Option<i32>,
    pub(in crate::desktop) stderr: String,
    pub(in crate::desktop) user_closed: bool,
}

impl App {
    /// Runs post-run log analysis off the UI thread after a game session finishes.
    pub(in crate::desktop) fn analyze_run_end(&mut self, args: AnalyzeRunEndArgs) {
        let AnalyzeRunEndArgs {
            key,
            players,
            started_wall,
            run_duration,
            exit_code,
            stderr,
            user_closed,
        } = args;
        let Some(g) = self.lib.game(&key) else { return };
        let o = self.settings.options(&key);
        let official_servers = o.official_servers;
        let exe = o.exe.unwrap_or_else(|| g.exe.clone());
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        let backend = Arc::clone(&self.backend);
        std::thread::spawn(move || {
            let diag = backend.analyze_run_logs(crate::backend::RunLogAnalysisRequest {
                exe: &exe,
                started: started_wall,
                dur: run_duration,
                code: exit_code,
                stderr: &stderr,
                official_servers,
                user_closed,
            });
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

    pub(in crate::desktop::actions) fn poll_diagnostics(&mut self) {
        if self.diag.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.diag.pending);
        let mut waiting = Vec::new();
        for job in pending {
            match job.rx.try_recv() {
                Ok(Some(diag)) => {
                    if diag.severity == peerparty_sys::diagnostics::Severity::Issue {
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
                Ok(None) => {}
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
    pub(in crate::desktop) fn fix_firewall(&mut self, exe: PathBuf, public: bool) {
        if self.checks.fixing.is_some() {
            return;
        }
        let ctx = self.ctx.clone();
        let peerparty = self.sessions.peerparty.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(firewall::fix_or_open(&peerparty, &exe, public));
            ctx.request_repaint();
        });
        self.checks.fixing = Some(rx);
        self.say(t!("snack.firewall_asking"), true);
    }

    /// The firewall's verdict for a game played through PeerParty (none for an Xbox app
    /// game, whose rules are its package's), with its program.
    pub(in crate::desktop) fn firewall_for(
        &mut self,
        key: &str,
    ) -> Option<(firewall::Verdict, PathBuf)> {
        let g = self.lib.game(key)?;
        if g.source == GameSource::Xbox {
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

    pub(in crate::desktop) fn make_bat(&mut self, key: &str) {
        let Some(g) = self.lib.game(key).cloned() else {
            return;
        };
        let o = self.settings.options(key);
        let safe = sanitize_bat_stem(&g.name);
        let split = o.uses_split_screen() && g.source != GameSource::Xbox;
        let file = if split {
            format!(
                "{safe} ({}p split screen).bat",
                o.players.clamp(
                    2,
                    peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8
                )
            )
        } else if o.players >= 2 && g.source != GameSource::Xbox {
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
        let Some(path) = self
            .backend
            .pick_save_bat(&dir, &file, t!("dialog.save_bat"))
        else {
            return;
        };
        let pp = if path.parent() == Some(dir.as_path()) {
            "%~dp0peerparty.exe".to_string()
        } else {
            bat_text(&self.sessions.peerparty.display().to_string())
        };
        let args = self.command(&g, &o);
        let second_after = (!split && o.players >= 2 && g.source != GameSource::Xbox)
            .then_some(self.settings.second_delay.max(1));
        let text = bat_file(&g.name, &pp, &args, second_after, |a| {
            self.backend.crt_quote(a)
        });
        match std::fs::write(&path, text) {
            Ok(()) => self.say(t!("snack.saved", path = path.display()), true),
            Err(e) => self.say(
                t!("snack.cant_save", path = path.display(), error = e),
                false,
            ),
        }
    }
}

fn sanitize_bat_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control() && !r#"\/:*?"<>|"#.contains(*c))
        .collect();
    let trimmed = cleaned.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "game".to_string();
    }
    let base = trimmed.split('.').next().unwrap_or(trimmed);
    let reserved = matches!(
        base.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if reserved {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_bat_stem;

    #[test]
    fn sanitize_bat_stem_handles_controls_trailing_and_reserved() {
        assert_eq!(sanitize_bat_stem("My:Game\t1... "), "MyGame1");
        assert_eq!(sanitize_bat_stem("con"), "_con");
        assert_eq!(sanitize_bat_stem("NUL.txt"), "_NUL.txt");
        assert_eq!(sanitize_bat_stem("com1.bat"), "_com1.bat");
        assert_eq!(sanitize_bat_stem("LPT9"), "_LPT9");
        assert_eq!(sanitize_bat_stem("CONSOLE"), "CONSOLE");
        assert_eq!(sanitize_bat_stem("... \0\n"), "game");
    }
}
