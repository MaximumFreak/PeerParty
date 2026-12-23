//! Who this copy of the game is on the LAN.
//!
//! A player is a signing key, kept per machine *slot* under
//! `%LOCALAPPDATA%\peerparty\identity`, and a peer id is 128 bits of that key's hash:
//! saying "I am this id" means proving the key, which every way of connecting asks for
//! (the mesh's hello, a room's and a public session's handshake), so an id can't be
//! claimed by anyone but its player. Each running copy holds an exclusive lock on the
//! slot it took, so two copies on one PC get two identities and the same copy keeps its
//! id across runs (games that key saves or "last host" by user id keep working).
//!
//! A slot's id used to be random bytes in `slot-N.id`. Those ids aren't dropped: each
//! one a slot had is listed in `slot-N.previous` (newest first, one hex id a line), so
//! saves a game keyed by the old id can be carried over to the new one (the hook's
//! saves.rs). `slot-N.id` is only deleted once its id is listed.
//!
//! Slots are held per game (`claim_for`: the lock and owner files carry a tag of the
//! game's key): the player is the same player in two different games running at once
//! (their keys are the slot's), and a second copy of the same game takes the next slot.
//!
//! A dedicated server takes slots of its own (`server-N.*`, `claim_server`), so it
//! never holds a player's slot: a server started before the game would otherwise be
//! the PC's first copy, with the player's name and the PC's own ids, and push the
//! player to a second slot.
//!
//! A game started again straight after quitting can find its slot still held by the
//! run that is quitting (a game can take seconds to close after its window has gone).
//! The next slot would make it a different player: another id, a LAN SteamID, other
//! saves. So a slot's holder says who it is (`slot-N.owner`: its process id and
//! program), and a slot held by an earlier run of the same program that has no window
//! left is waited for (EXITING_WAIT). The hook also lets the slot go as soon as the
//! game starts exiting (`Lan::release_slot`).
//!
//! A starter that waited long enough to take itself for the game (a menu before the
//! game starts, with internet play set up) holds the first slot when the game it
//! starts comes up. It lets the slot go once the game says it is the game, and the game
//! waits for a slot its starter holds (`take_slot_from`), so the game is still this
//! PC's first player.

use std::fmt;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::identity_key::IdentityKey;

/// A stable 128-bit player identifier (the first 16 bytes of the SHA-256 hash of the
/// player's public key).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PeerId(
    /// Raw 16-byte peer identifier.
    pub [u8; 16],
);

impl PeerId {
    /// The id of the player with this public key.
    pub fn of_key(key: &[u8; 32]) -> Self {
        let h = Sha256::new()
            .chain_update(b"peerparty peer id")
            .chain_update(key)
            .finalize();
        PeerId(std::array::from_fn(|i| h[i]))
    }

    /// Random bytes in an id's shape (lobby ids and the like; a player's id is `of_key`),
    /// from the OS's secure random source.
    pub fn random() -> Self {
        PeerId(crate::crypto::random_array())
    }

    /// 32 lowercase hex digits, which is also the format of an EOS ProductUserId.
    pub fn hex(&self) -> String {
        crate::hex(&self.0)
    }

    /// Parses a 32-character hexadecimal string into a `PeerId`.
    pub fn from_hex(s: &str) -> Option<Self> {
        crate::unhex(s).map(PeerId)
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.hex())
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", &self.hex()[..8])
    }
}

/// A claimed player or dedicated server identity and its backing slot lock.
pub struct Identity {
    /// `PeerId::of_key` of `key`.
    pub id: PeerId,
    /// Display name for this player or server copy.
    pub name: String,
    /// Identity slot index on this machine (`u32::MAX` for ephemeral identities).
    pub slot: u32,
    /// A dedicated server's identity (`claim_server`): its slots are apart from players'.
    pub server: bool,
    /// What proves the id is ours.
    pub key: Arc<IdentityKey>,
    _lock: Option<File>,
}

impl Identity {
    /// The default location: `%LOCALAPPDATA%\peerparty\identity` (on Linux under
    /// `$XDG_DATA_HOME` or `~/.local/share`).
    pub fn default_dir() -> PathBuf {
        crate::sys::data_dir_or_temp().join("identity")
    }

    /// Takes the first free player slot in `dir`. Falls back to a throwaway id if the
    /// folder can't be used, so a read-only profile still gets onto the LAN.
    pub fn claim(dir: &Path) -> Identity {
        Self::claim_as(dir, false, None, wanted())
    }

    /// Takes the first player slot in `dir` that no other copy of `game` holds: copies
    /// of other games don't count (the player is the same one in each).
    pub fn claim_for(dir: &Path, game: &str) -> Identity {
        Self::claim_as(dir, false, Some(game), wanted())
    }

    /// Takes the first free server slot in `dir` (a dedicated server's), named
    /// `<player>'s server`, or `<player>'s server (N)` after the first.
    pub fn claim_server(dir: &Path) -> Identity {
        Self::claim_as(dir, true, None, None)
    }

    /// Reads (or creates) slot `slot`'s stable `PeerId` without claiming its lock file.
    /// Used at hook start so virtual LAN addresses match the identity `Lan::global` claims
    /// later (and still work identically when the LAN engine is off).
    pub fn slot_peer_id(dir: &Path, slot: u32) -> PeerId {
        if slot < SLOTS && fs::create_dir_all(dir).is_ok() {
            let key = IdentityKey::load_or_create(&dir.join(format!("slot-{slot}.ed25519")));
            return PeerId::of_key(&key.public());
        }
        let host = crate::sys::user_name().unwrap_or_default();
        let h = Sha256::new()
            .chain_update(b"peerparty fallback slot id")
            .chain_update(slot.to_le_bytes())
            .chain_update(host.as_bytes())
            .finalize();
        PeerId(std::array::from_fn(|i| h[i]))
    }

    /// Reads (or creates) server slot `slot`'s stable `PeerId` without claiming its lock
    /// file. Mirrors `slot_peer_id` for dedicated and companion servers so virtual LAN
    /// addresses match the identity `claim_server` / `claim_server_for` claims later.
    pub fn server_peer_id(dir: &Path, slot: u32) -> PeerId {
        if slot < SLOTS && fs::create_dir_all(dir).is_ok() {
            let key = IdentityKey::load_or_create(&dir.join(format!("server-{slot}.ed25519")));
            return PeerId::of_key(&key.public());
        }
        let host = crate::sys::user_name().unwrap_or_default();
        let h = Sha256::new()
            .chain_update(b"peerparty fallback server id")
            .chain_update(slot.to_le_bytes())
            .chain_update(host.as_bytes())
            .finalize();
        PeerId(std::array::from_fn(|i| h[i]))
    }

    /// As `claim_server`, held per game.
    pub fn claim_server_for(dir: &Path, game: &str) -> Identity {
        Self::claim_as(dir, true, Some(game), None)
    }

    /// `want`: the slot to try first (`want_slot`).
    fn claim_as(dir: &Path, server: bool, game: Option<&str>, want: Option<u32>) -> Identity {
        let tag = game
            .map(|g| format!(".{}", game_tag(g)))
            .unwrap_or_default();
        // The player's chosen name (the launcher's Settings), else the account's name.
        let user = std::env::var(crate::env::NAME)
            .ok()
            .map(|n| n.trim().chars().take(32).collect::<String>())
            .filter(|n| !n.is_empty())
            .or_else(crate::sys::user_name)
            .unwrap_or_else(|| "Player".into());
        let (prefix, base) = if server {
            ("server", format!("{user}'s server"))
        } else {
            ("slot", user)
        };
        if fs::create_dir_all(dir).is_ok() {
            // A split-screen session's copy tries the slot the session gave it first
            // (`want_slot`), so its player is the same one each run whichever copy
            // starts first; taken, it takes the first free one as any copy does.
            let first = want.filter(|&w| !server && w < SLOTS);
            for slot in first
                .into_iter()
                .chain((0..SLOTS).filter(|s| Some(*s) != first))
            {
                let path = dir.join(format!("{prefix}-{slot}{tag}.lock"));
                let owner = dir.join(format!("{prefix}-{slot}{tag}.owner"));
                let mut lock = open_lock(&path);
                // Held by an earlier run of this program on its way out: wait for it,
                // for as long as it stays without a window (players' slots). Held by
                // this game's starter: wait for it to let the slot go.
                let until = Instant::now() + EXITING_WAIT;
                while lock.is_err()
                    && !server
                    && Instant::now() < until
                    && (leaving(&owner) || held_by_starter(&owner))
                {
                    std::thread::sleep(Duration::from_millis(100));
                    lock = open_lock(&path);
                }
                let Ok(lock) = lock else { continue };
                let _ = fs::write(
                    &owner,
                    format!(
                        "{}\r\n{}\r\n",
                        std::process::id(),
                        own_exe().unwrap_or_default()
                    ),
                );
                let key = Arc::new(IdentityKey::load_or_create(
                    &dir.join(format!("{prefix}-{slot}.ed25519")),
                ));
                let id = PeerId::of_key(&key.public());
                // The id used to be random bytes in a file of its own: listed among the
                // slot's previous ids first, then the file goes (players' slots only:
                // server slots came later).
                if !server {
                    retire_old_id(dir, slot, id);
                }
                let name = if server {
                    copy_name(&base, slot, None)
                } else {
                    wanted_name().unwrap_or_else(|| copy_name(&base, slot, other_name()))
                };
                return Identity {
                    id,
                    name,
                    slot,
                    server,
                    key,
                    _lock: Some(lock),
                };
            }
        }
        let mut me = Identity::ephemeral(&base);
        me.server = server;
        me
    }
}

/// The name the second and later player copies on this PC go by (the launcher's
/// "Second player's name", `PEERPARTY_OTHER_NAME`), when one is set.
fn other_name() -> Option<String> {
    std::env::var(crate::env::OTHER_NAME)
        .ok()
        .map(|n| n.trim().chars().take(32).collect::<String>())
        .filter(|n| !n.is_empty())
}

/// The name of the copy in `slot` on this PC: the first is `base`; the second `other`
/// when one is set (the second player's name), and the rest `base` numbered, "Alex (3)":
/// the third player is someone else again, not the second one's second copy.
fn copy_name(base: &str, slot: u32, other: Option<String>) -> String {
    match (slot, other) {
        (0, _) => base.to_string(),
        (1, Some(o)) => o,
        (n, _) => format!("{base} ({})", n + 1),
    }
}

/// The name a split-screen session gave this copy's player (`want_name`).
static WANTED_NAME: crate::sync::Mutex<Option<String>> = crate::sync::Mutex::new(None);

/// This process's player goes by `name` (a split-screen session's name for its player,
/// over the PC's naming of its copies). Blank: no name of its own.
pub fn want_name(name: &str) {
    let name: String = name.trim().chars().take(32).collect();
    *WANTED_NAME.lock() = (!name.is_empty()).then_some(name);
}

fn wanted_name() -> Option<String> {
    WANTED_NAME.lock().clone()
}

impl Identity {
    /// Makes the PC's first player's key (`slot-0`) in `dir` if there's none yet: a
    /// split-screen session does before its copies start, so a later player's copy
    /// finds the first one's id at once (its saves start from the first player's),
    /// not only after that copy got round to making it.
    pub fn ensure_first(dir: &Path) {
        let _ = Self::ensure_slot(dir, 0);
    }

    /// Makes player `slot`'s key in `dir` if there's none yet, and gives its id: the
    /// launcher knows every player's ids (to rename a save keyed by one when copying it
    /// to another player) before that player has ever played.
    pub fn ensure_slot(dir: &Path, slot: u32) -> Option<PeerId> {
        if slot >= SLOTS || fs::create_dir_all(dir).is_err() {
            return None;
        }
        let key = IdentityKey::load_or_create(&dir.join(format!("slot-{slot}.ed25519")));
        Some(PeerId::of_key(&key.public()))
    }

    /// Player `slot`'s id, from its key in `dir` (None while it has none).
    pub fn slot_id(dir: &Path, slot: u32) -> Option<PeerId> {
        let text = fs::read_to_string(dir.join(format!("slot-{slot}.ed25519"))).ok()?;
        IdentityKey::from_text(&text).map(|k| PeerId::of_key(&k.public()))
    }
}

impl Identity {
    /// The ids of every identity slot on this PC (players' and servers'), from their
    /// key files in `dir`: a peer with one of these is another copy on this PC.
    pub fn ids_on_this_pc(dir: &Path) -> Vec<PeerId> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            let slot_file = (name.starts_with("slot-") || name.starts_with("server-"))
                && name.ends_with(".ed25519");
            if !slot_file {
                continue;
            }
            let key = fs::read_to_string(e.path())
                .ok()
                .and_then(|t| IdentityKey::from_text(&t));
            if let Some(key) = key {
                out.push(PeerId::of_key(&key.public()));
            }
        }
        out
    }

    /// The ids `slot` had before its current one, newest first (`slot-N.previous`).
    pub fn previous_ids(dir: &Path, slot: u32) -> Vec<PeerId> {
        fs::read_to_string(dir.join(format!("slot-{slot}.previous")))
            .map(|t| t.lines().filter_map(PeerId::from_hex).collect())
            .unwrap_or_default()
    }

    /// Lists `old` among `slot`'s previous ids (newest first), unless it is `now` or
    /// listed already. False if the list couldn't be written.
    pub fn remember_previous(dir: &Path, slot: u32, old: PeerId, now: PeerId) -> bool {
        let mut ids = Self::previous_ids(dir, slot);
        if old == now || ids.contains(&old) {
            return true;
        }
        ids.insert(0, old);
        let text: String = ids.iter().map(|i| format!("{}\r\n", i.hex())).collect();
        static PREV_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let pid = std::process::id();
        let n = PREV_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("slot-{slot}.previous"));
        let tmp = dir.join(format!("slot-{slot}.previous.{pid}.{n}.tmp"));
        if fs::write(&tmp, text).is_err() || fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        true
    }

    /// A throwaway identity: a fresh key, nothing on disk.
    pub fn ephemeral(name: &str) -> Identity {
        let key = Arc::new(IdentityKey::generate());
        Identity {
            id: PeerId::of_key(&key.public()),
            name: name.into(),
            slot: u32::MAX,
            server: false,
            key,
            _lock: None,
        }
    }
}

/// How long a new copy waits for its slot's holder to finish quitting (see the top).
const EXITING_WAIT: Duration = Duration::from_secs(8);

/// How many player (or server) slots there are.
const SLOTS: u32 = 32;

/// The slot a split-screen session gave this copy (`want_slot`); `u32::MAX`: none.
static WANTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// This process is copy `slot` of a split-screen session: its player claim tries that
/// slot first (player 1 is slot 0, with the PC's player's name and saves), not
/// whichever is free when its engine starts.
pub fn want_slot(slot: u32) {
    WANTED.store(slot, std::sync::atomic::Ordering::Relaxed);
}

/// The slot `want_slot` asked for, if any.
fn wanted() -> Option<u32> {
    Some(WANTED.load(std::sync::atomic::Ordering::Relaxed)).filter(|&s| s != u32::MAX)
}

/// The process (the game's starter) whose slot this one takes over: 0 for none.
static STARTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// This process is the game that `pid` (its starter) started: a slot `pid` holds is
/// waited for, as a quitting run's is, since the starter lets it go once this process
/// says it is the game.
pub fn take_slot_from(pid: u32) {
    STARTER.store(pid, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a held slot's owner (from its owner file) is the running starter set by
/// `take_slot_from`.
fn held_by_starter(owner: &Path) -> bool {
    let starter = STARTER.load(std::sync::atomic::Ordering::Relaxed);
    if starter == 0 || starter == std::process::id() {
        return false;
    }
    let Ok(text) = fs::read_to_string(owner) else {
        return false;
    };
    let Some(pid) = text
        .lines()
        .next()
        .and_then(|p| p.trim().parse::<u32>().ok())
    else {
        return false;
    };
    let Some(exe) = text.lines().nth(1) else {
        return false;
    };
    // The owner file names a process id; that id may since belong to another program.
    pid == starter && process_exe(pid).is_some_and(|e| e.eq_ignore_ascii_case(exe.trim()))
}

/// A short, file-name-safe tag for a game's key (its slot locks are per game).
pub fn game_tag(game: &str) -> String {
    Sha256::digest(game.as_bytes())[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn open_lock(path: &Path) -> std::io::Result<File> {
    crate::sys::lock_exclusive(path)
}

/// This process's program, as `QueryFullProcessImageNameW` gives it.
fn own_exe() -> Option<String> {
    std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Whether a held slot's owner (from its owner file) is an earlier run of this program
/// that is quitting: still running, the same program as us, and with no visible window.
fn leaving(owner: &Path) -> bool {
    let Ok(text) = fs::read_to_string(owner) else {
        return false;
    };
    let mut lines = text.lines();
    let (Some(pid), Some(exe)) = (
        lines.next().and_then(|p| p.trim().parse::<u32>().ok()),
        lines.next(),
    ) else {
        return false;
    };
    let Some(ours) = own_exe() else { return false };
    if pid == std::process::id() || !exe.trim().eq_ignore_ascii_case(&ours) {
        return false;
    }
    let Some(theirs) = process_exe(pid) else {
        return false;
    };
    // The owner file names a process id; that id may since belong to another program.
    theirs.eq_ignore_ascii_case(&ours) && !has_visible_window(pid)
}

use crate::sys::{has_visible_window, process_exe};

/// `slot-N.id`, from before ids were their key's: its id goes on the slot's previous
/// list, and only once it's there is the file deleted. A file that doesn't read as an id
/// is left alone.
fn retire_old_id(dir: &Path, slot: u32, now: PeerId) {
    let path = dir.join(format!("slot-{slot}.id"));
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    if let Some(old) = PeerId::from_hex(&text)
        && Identity::remember_previous(dir, slot, old, now)
    {
        let _ = fs::remove_file(&path);
    }
}

#[cfg(test)]
mod tests;
