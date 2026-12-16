//! Coalescing off-thread `ui.json` writer and 3-way merge baseline tracker.

use eframe::egui;

use peerparty_launcher_rt::store::{self, Settings};

enum SaveCmd {
    Save(u64, Settings),
    SetBase(Settings),
}

/// Coalescing off-thread `ui.json` writer (mirroring `host/prefs_sync.rs`) so UI clicks,
/// sliders, and window resizes never block the egui thread on `ui.json.lock` or disk I/O.
pub(crate) struct SettingsSaver {
    tx: Option<std::sync::mpsc::Sender<SaveCmd>>,
    done: std::sync::mpsc::Receiver<(u64, Settings, Option<std::time::SystemTime>)>,
    sent_seq: u64,
    done_seq: u64,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SettingsSaver {
    pub(crate) fn start(initial_base: Settings, ctx: egui::Context) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<SaveCmd>();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("peerparty-ui-save".into())
            .spawn(move || {
                let mut base = initial_base;
                while let Ok(cmd) = rx.recv() {
                    let mut pending = match cmd {
                        SaveCmd::SetBase(new_base) => {
                            base = new_base;
                            None
                        }
                        SaveCmd::Save(seq, next) => Some((seq, next)),
                    };
                    while let Ok(newer) = rx.try_recv() {
                        match newer {
                            SaveCmd::SetBase(new_base) => {
                                base = new_base;
                            }
                            SaveCmd::Save(seq, next) => {
                                pending = Some((seq, next));
                            }
                        }
                    }
                    if let Some((seq, next)) = pending {
                        let saved = next.save_over(&base);
                        base = saved.clone();
                        let modified = store::Settings::modified();
                        let _ = done_tx.send((seq, saved, modified));
                        ctx.request_repaint();
                    }
                }
            })
            .ok();
        let tx = thread.is_some().then_some(tx);
        Self {
            tx,
            done: done_rx,
            sent_seq: 0,
            done_seq: 0,
            thread,
        }
    }

    pub(crate) fn set_base(&self, base: Settings) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SaveCmd::SetBase(base));
        }
    }

    pub(crate) fn save(&mut self, settings: Settings) -> bool {
        let next_seq = self.sent_seq.wrapping_add(1);
        if let Some(tx) = &self.tx
            && tx.send(SaveCmd::Save(next_seq, settings)).is_ok()
        {
            self.sent_seq = next_seq;
            return true;
        }
        false
    }

    pub(crate) fn in_flight(&self) -> bool {
        self.sent_seq != self.done_seq
    }

    pub(crate) fn poll_done(&mut self) -> Option<(Settings, Option<std::time::SystemTime>)> {
        let mut latest = None;
        while let Ok((seq, saved, modified)) = self.done.try_recv() {
            self.done_seq = seq;
            latest = Some((saved, modified));
        }
        latest
    }
}

impl Drop for SettingsSaver {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Tracks `ui.json` 3-way merge baseline, last-seen mtime, background saver, and reset undo.
pub(crate) struct SettingsSync {
    /// The settings as last loaded or saved here, for 3-way locked merging (`save_over`).
    pub(crate) base: Settings,
    /// When `ui.json` was last read or written here (the overlay changes it too).
    pub(crate) seen: Option<std::time::SystemTime>,
    pub(crate) saver: SettingsSaver,
    /// The settings "Reset to recommended" replaced, offered back until one of them
    /// changes again or the window closes.
    pub(crate) reset_undo: Option<store::Prefs>,
}

impl SettingsSync {
    pub(crate) fn new(base: Settings, ctx: egui::Context) -> Self {
        let saver = SettingsSaver::start(base.clone(), ctx);
        Self {
            base,
            seen: store::Settings::modified(),
            saver,
            reset_undo: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_saver_tracks_in_flight_and_coalesces_completions() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let mut saver = SettingsSaver {
            tx: Some(tx),
            done: done_rx,
            sent_seq: 0,
            done_seq: 0,
            thread: None,
        };

        assert!(!saver.in_flight());
        assert!(saver.poll_done().is_none());

        assert!(saver.save(Settings::default()));
        assert!(saver.in_flight());
        assert!(saver.save(Settings::default()));
        assert_eq!(saver.sent_seq, 2);

        // Drain queued commands and verify sequence numbering.
        match rx.try_recv().expect("first cmd") {
            SaveCmd::Save(seq, _) => assert_eq!(seq, 1),
            SaveCmd::SetBase(_) => panic!("expected Save"),
        }
        match rx.try_recv().expect("second cmd") {
            SaveCmd::Save(seq, _) => assert_eq!(seq, 2),
            SaveCmd::SetBase(_) => panic!("expected Save"),
        }

        // Partial completion leaves saver still in flight.
        done_tx.send((1, Settings::default(), None)).unwrap();
        assert!(saver.poll_done().is_some());
        assert!(saver.in_flight());

        // Final completion clears in_flight.
        let mtime = Some(std::time::SystemTime::UNIX_EPOCH);
        done_tx.send((2, Settings::default(), mtime)).unwrap();
        let (_, got_mtime) = saver.poll_done().expect("second completion");
        assert_eq!(got_mtime, mtime);
        assert!(!saver.in_flight());
    }

    #[test]
    fn settings_saver_returns_false_when_worker_unavailable() {
        let (_done_tx, done_rx) = std::sync::mpsc::channel();
        let mut saver = SettingsSaver {
            tx: None,
            done: done_rx,
            sent_seq: 0,
            done_seq: 0,
            thread: None,
        };
        assert!(!saver.save(Settings::default()));
        assert!(!saver.in_flight());
    }
}
