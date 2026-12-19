//! The overlay's settings changes, saved into ui.json off the overlay's thread (reading
//! and writing it takes a few milliseconds), only the latest when changes come faster.
//!
//! Every copy of a game hosts its own overlay, and the launcher window saves too: each
//! save is `Settings::update`, a read, a merge and a write under ui.json's lock, and what
//! goes in is only what the overlay changed since its last save
//! (`Settings::apply_overlay_edit`), so two overlays, or an overlay and the window,
//! saving at once each keep the other's changes.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use peerparty_launcher_rt::store::{Prefs, Settings};

/// Saves the overlay's prefs on a thread of its own (`save`), and waits for the last one
/// when the game ends (`finish`).
pub struct PrefsSync {
    tx: Option<Sender<(String, Prefs)>>,
    thread: Option<JoinHandle<()>>,
}

impl PrefsSync {
    /// `prefs`: the overlay's settings as the session starts, what its first save's
    /// changes are told from.
    pub fn start(prefs: &Prefs) -> PrefsSync {
        let (tx, rx) = channel::<(String, Prefs)>();
        let mut base = prefs.clone();
        let thread = std::thread::Builder::new()
            .name("peerparty-save".into())
            .spawn(move || {
                run_coalesced(rx, &mut base, |key, base, prefs| {
                    Settings::update(|s| s.apply_overlay_edit(&key, base, prefs));
                });
            })
            .ok();
        PrefsSync {
            tx: Some(tx),
            thread,
        }
    }

    /// Saves the overlay's `prefs` for the game `key` (soon, on the saving thread).
    pub fn save(&self, key: &str, prefs: &Prefs) {
        if let Some(tx) = &self.tx {
            let _ = tx.send((key.to_string(), prefs.clone()));
        }
    }

    /// Waits for the last save (the process ends when the game does).
    pub fn finish(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PrefsSync {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Coalesces consecutive saves only when they target the same game key so an earlier
/// game's key is never dropped before `apply_overlay_edit` runs for it.
fn run_coalesced<T>(
    rx: Receiver<(String, T)>,
    base: &mut T,
    mut flush: impl FnMut(String, &T, &T),
) {
    while let Ok(mut job) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            if newer.0 == job.0 {
                job = newer;
            } else {
                let (key, prefs) = job;
                flush(key, base, &prefs);
                *base = prefs;
                job = newer;
            }
        }
        let (key, prefs) = job;
        flush(key, base, &prefs);
        *base = prefs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_same_key_and_flushes_on_key_change() {
        let (tx, rx) = channel();
        tx.send(("game_a".to_string(), 1)).unwrap();
        tx.send(("game_a".to_string(), 2)).unwrap();
        tx.send(("game_b".to_string(), 3)).unwrap();
        tx.send(("game_b".to_string(), 4)).unwrap();
        tx.send(("game_a".to_string(), 5)).unwrap();
        drop(tx);

        let mut base = 0;
        let mut flushed = Vec::new();
        run_coalesced(rx, &mut base, |key, prev, next| {
            flushed.push((key, *prev, *next));
        });

        assert_eq!(
            flushed,
            vec![
                ("game_a".to_string(), 0, 2),
                ("game_b".to_string(), 2, 4),
                ("game_a".to_string(), 4, 5),
            ]
        );
        assert_eq!(base, 5);
    }
}
