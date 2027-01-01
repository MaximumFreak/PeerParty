//! Launch arguments, session spawning, invites, room codes, and peer blocklist.

use std::path::Path;

use peerparty_rt::launch_types::SlotInput;
use peerparty_rt::store::{GameOptions, Prefs};

use super::error::BackendError;

/// Normalized and fingerprinted room code metadata.
#[derive(Clone, Debug)]
pub struct RoomCodeInfo {
    /// Canonical normalized room code.
    pub normalized: String,
    /// Short fingerprint for display/comparison.
    pub fingerprint: String,
}

/// Parameters required to construct launch arguments for a game instance.
#[derive(Clone)]
pub struct LaunchArgsRequest<'a> {
    /// Path to the game executable.
    pub exe: &'a Path,
    /// Optional explicit game directory override.
    pub game_dir: Option<&'a Path>,
    /// Display name of the game.
    pub game_name: &'a str,
    /// Per-game options.
    pub options: &'a GameOptions,
    /// Global user preferences.
    pub prefs: &'a Prefs,
    /// Zero-based player index to launch.
    pub player: u8,
    /// Total split-screen player count.
    pub split_players: u8,
    /// Per-slot input bindings.
    pub slot_inputs: &'a [SlotInput],
    /// Optional Steam app ID.
    pub app_id: Option<u32>,
}

/// Backend operations for launching game sessions, handling invites, managing room codes,
/// and updating the public-session peer blocklist.
pub trait SessionBackend: Send + Sync + 'static {
    /// Builds command-line launch arguments for one instance.
    fn build_launch_args(&self, _req: LaunchArgsRequest<'_>) -> Vec<String> {
        Vec::new()
    }
    /// Quotes a single argument using platform CRT escaping rules.
    fn crt_quote(&self, arg: &str) -> String {
        arg.to_string()
    }
    /// Spawns a new session process and invokes `on_exit` when it terminates.
    fn spawn_session(
        &self,
        _args: Vec<String>,
        _on_exit: Box<dyn FnOnce(Option<i32>, String) + Send>,
    ) -> Result<u32, std::io::Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "spawn_session unsupported in NoopAppBackend",
        ))
    }
    /// Signals acceptance or rejection of a pending invite.
    fn signal_invite(&self, _accept: bool) -> bool {
        false
    }

    /// Generates a new room code.
    fn generate_room_code(&self) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        format!("TEST-{n:04X}-{:04X}", n.wrapping_mul(0x9E37) & 0xFFFF)
    }

    /// Parses and validates a raw room code string.
    fn parse_room_code(&self, raw: &str) -> Option<RoomCodeInfo> {
        let trimmed = raw.trim();
        if trimmed.len() >= 4
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            let fp_end = trimmed.len().min(6);
            let fp = trimmed.get(..fp_end).unwrap_or(trimmed).to_string();
            Some(RoomCodeInfo {
                normalized: trimmed.to_string(),
                fingerprint: fp,
            })
        } else {
            None
        }
    }

    /// Returns the number of blocked peers.
    fn blocklist_len(&self) -> usize {
        0
    }

    /// Clears all blocked peers and returns the removed entries.
    fn blocklist_clear(&self) -> Result<Vec<(String, String)>, BackendError> {
        Ok(Vec::new())
    }

    /// Adds multiple peers to the blocklist and returns the updated entries.
    fn blocklist_add_many(
        &self,
        _entries: &[(String, String)],
    ) -> Result<Vec<(String, String)>, BackendError> {
        Ok(Vec::new())
    }
}
