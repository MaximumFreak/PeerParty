//! Running game session tracking, spawning, and close-all coordination.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;

use crate::backend::AppBackend;
use crate::sync::Mutex;

pub(crate) struct Session {
    pub(crate) id: u64,
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) player: u8,
    /// Number of players inside one split-screen session (0 for a normal single-copy process).
    pub(crate) split_players: u8,
    pub(crate) started: Instant,
    pub(crate) started_wall: SystemTime,
    pub(crate) user_closed: bool,
    pub(crate) stderr: Arc<Mutex<String>>,
    /// peerparty.exe's process id: Close all reaches it by `platform::close_game`.
    pub(crate) pid: u32,
}

/// After a game is started, Play does nothing for it for this long (see `play`).
pub(crate) const START_GUARD: Duration = Duration::from_secs(10);

pub(crate) struct PendingStart {
    pub(crate) at: Instant,
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) args: Vec<String>,
    pub(crate) player: u8,
}

pub(crate) struct CloseConfirm {
    pub(crate) focus: bool,
}

/// Running game sessions, queued second copies, and per-start save-copy toggles.
pub(crate) struct SessionManager {
    pub(crate) sessions: Vec<Session>,
    pub(crate) next_session: u64,
    pub(crate) ended_tx: Sender<(u64, Option<i32>)>,
    pub(crate) ended_rx: Receiver<(u64, Option<i32>)>,
    pub(crate) pending: Vec<PendingStart>,
    /// Close all on the Now playing card asked first: Close all again closes everything.
    pub(crate) confirm_close: Option<CloseConfirm>,
    pub(crate) peerparty: PathBuf,
    /// The Play button's spark: when it was pressed, and a seed for its arcs.
    pub(crate) spark: Option<(Instant, u64)>,
    /// In background mode (a game runs, the window is behind it).
    pub(crate) background: bool,
    /// Live child session count shared with waiter threads so the last exiting session in
    /// Gamescope restores the hidden launcher window directly via `ViewportCommand`.
    #[cfg(unix)]
    pub(crate) live_children: Arc<std::sync::atomic::AtomicUsize>,
    /// Queued pending start count shared with waiter threads so Gamescope focus/fullscreen
    /// is not restored prematurely while another session is waiting to start.
    #[cfg(unix)]
    pub(crate) pending_count: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(unix)]
fn should_restore_gamescope_on_exit(
    remaining_children: usize,
    pending_count: usize,
    restore_gamescope: bool,
) -> bool {
    remaining_children == 0 && pending_count == 0 && restore_gamescope
}

pub(crate) struct SpawnSessionArgs<'a> {
    pub(crate) ctx: &'a egui::Context,
    pub(crate) backend: &'a Arc<dyn AppBackend>,
    pub(crate) key: &'a str,
    pub(crate) name: &'a str,
    pub(crate) args: Vec<String>,
    pub(crate) player: u8,
    pub(crate) split_players: u8,
}

impl SessionManager {
    pub(crate) fn new() -> SessionManager {
        let (ended_tx, ended_rx) = channel();
        let peerparty = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("peerparty.exe"));
        SessionManager {
            sessions: Vec::new(),
            next_session: 1,
            ended_tx,
            ended_rx,
            pending: Vec::new(),
            confirm_close: None,
            peerparty,
            spark: None,
            background: false,
            #[cfg(unix)]
            live_children: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(unix)]
            pending_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    pub(crate) fn sync_pending_count(&self) {
        #[cfg(unix)]
        self.pending_count
            .store(self.pending.len(), std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn running(&self, key: &str) -> Vec<u8> {
        let mut p: Vec<u8> = Vec::new();
        for s in self.sessions.iter().filter(|s| s.key == key) {
            let count = s.split_players.max(1);
            for offset in 0..count {
                p.push(s.player.saturating_add(offset));
            }
        }
        p.sort();
        p
    }

    /// Starts peerparty.exe for a game; a thread of its own waits for it to end.
    pub(crate) fn spawn(&mut self, spawn: SpawnSessionArgs<'_>) -> Result<(), std::io::Error> {
        let SpawnSessionArgs {
            ctx,
            backend,
            key,
            name,
            args,
            player,
            split_players,
        } = spawn;
        let id = self.next_session;
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = stderr.clone();
        let tx = self.ended_tx.clone();
        let ctx = ctx.clone();
        #[cfg(unix)]
        let restore_gamescope = backend.linux_in_gamescope();
        #[cfg(unix)]
        let backend_exit = Arc::clone(backend);
        #[cfg(unix)]
        let (live_children, pending_count) = {
            self.sync_pending_count();
            self.live_children
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            (self.live_children.clone(), self.pending_count.clone())
        };
        let pid = match backend.spawn_session(
            args,
            Box::new(move |code, buf| {
                if !buf.is_empty() {
                    sink.lock().push_str(&buf);
                }
                let _ = tx.send((id, code));
                #[cfg(unix)]
                let remaining = live_children
                    .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
                    .saturating_sub(1);
                #[cfg(unix)]
                if should_restore_gamescope_on_exit(
                    remaining,
                    pending_count.load(std::sync::atomic::Ordering::Acquire),
                    restore_gamescope,
                ) {
                    backend_exit.set_gamescope_app_focus(true);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                ctx.request_repaint();
            }),
        ) {
            Ok(pid) => pid,
            Err(e) => {
                #[cfg(unix)]
                self.live_children
                    .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                return Err(e);
            }
        };
        self.next_session += 1;
        self.sessions.push(Session {
            id,
            key: key.into(),
            name: name.into(),
            player,
            split_players,
            started: Instant::now(),
            started_wall: SystemTime::now(),
            user_closed: false,
            stderr,
            pid,
        });
        Ok(())
    }

    /// Close all on the Now playing card: returns how many running copies were asked to close.
    pub(crate) fn close_all(&mut self, backend: &dyn AppBackend) -> usize {
        self.pending.clear();
        self.sync_pending_count();
        let mut asked = 0;
        for s in &mut self.sessions {
            s.user_closed = true;
            if backend.close_game(s.pid) {
                asked += 1;
            }
        }
        asked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_session(id: u64, key: &str, player: u8, split_players: u8) -> Session {
        Session {
            id,
            key: key.into(),
            name: "Game".into(),
            player,
            split_players,
            started: Instant::now(),
            started_wall: SystemTime::now(),
            user_closed: false,
            stderr: Arc::new(Mutex::new(String::new())),
            pid: id as u32,
        }
    }

    #[test]
    fn running_collects_and_sorts_single_and_split_players() {
        let mut mgr = SessionManager::new();
        assert!(mgr.running("game-a").is_empty());

        // Single-copy players 3 and 1 for game-a, plus unrelated game-b.
        mgr.sessions.push(fake_session(1, "game-a", 3, 0));
        mgr.sessions.push(fake_session(2, "game-b", 1, 2));
        mgr.sessions.push(fake_session(3, "game-a", 1, 0));
        assert_eq!(mgr.running("game-a"), vec![1, 3]);
        assert_eq!(mgr.running("game-b"), vec![1, 2]);

        // Split-screen session starting at player 1 with 4 players expands to 1..=4.
        mgr.sessions.push(fake_session(4, "game-c", 1, 4));
        assert_eq!(mgr.running("game-c"), vec![1, 2, 3, 4]);
    }

    #[cfg(unix)]
    #[test]
    fn gamescope_restore_waits_for_pending_sessions() {
        assert!(should_restore_gamescope_on_exit(0, 0, true));
        assert!(!should_restore_gamescope_on_exit(0, 1, true));
        assert!(!should_restore_gamescope_on_exit(1, 0, true));
        assert!(!should_restore_gamescope_on_exit(0, 0, false));
    }
}
