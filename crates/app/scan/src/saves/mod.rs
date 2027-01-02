//! The save manager: every player's saves for a game, and copying, swapping, resetting
//! and restoring them between any two players while the game isn't running.
//!
//! Player 1's saves are where the game keeps them (the folders its copy was seen writing,
//! `discovered.txt`, and its registry keys); players 2–4's are in PeerParty's data folder
//! (protocol/src/saves.rs has the layout, the hook sends their game there). Everything a
//! player has is taken as one snapshot:
//!
//! ```text
//! fs\<Zone>\<rel>\...   files, by zone (player 1's real folders are copied in)
//! registry.json         the game's keys under HKCU\Software, as data
//! steam-remote\         Steam Remote Storage files
//! stores\<sdk>\<name>   PeerParty's stand-ins' stores of this player (EOS, Galaxy,
//!                       PlayFab, Unity Gaming Services), by the player's ids
//! snapshot.txt          what it holds and, for player 1's, where each came from
//! ```
//!
//! A copy makes the source's snapshot in a staging folder, renames the ids in it (a save
//! keyed by player 1's SteamID becomes player 2's), backs up the destination's own as a
//! snapshot in `player-N\backups\<time>-<why>` (the newest `KEEP_BACKUPS` are kept), and
//! only then puts it in place: a copy that fails part-way leaves the destination as it
//! was. Links and junctions inside saves are never followed, and a save over `MAX_COPY`
//! isn't copied.
//!
//! Player 1's Steam Cloud files are Steam's: they are copied to other players, never
//! written.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use peerparty_protocol::saves::{self as layout, Discovered, Roots, Zone};
use peerparty_rt::store::atomic_write;

mod fs_ops;
mod ops;
mod reg;
#[cfg(test)]
mod tests;

pub use fs_ops::{MAX_COPY, PlayerLock, SaveError, known_roots};
use fs_ops::{Manifest, io, tree_stats};

/// Backups kept per player.
pub const KEEP_BACKUPS: usize = 5;
/// PeerParty's stand-ins' stores that keep a player's data by its ids.
const STORES: &[(&str, SourceKind)] = &[
    ("eos-storage", SourceKind::Eos),
    ("galaxy", SourceKind::Galaxy),
    ("playfab", SourceKind::PlayFab),
    ("ugs", SourceKind::Ugs),
];

/// What a player's saves are made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// Regular filesystem save files.
    Files,
    /// Windows registry preference keys.
    Prefs,
    /// Steam Remote Storage cloud files.
    Steam,
    /// Epic Online Services stand-in storage.
    Eos,
    /// GOG Galaxy stand-in storage.
    Galaxy,
    /// PlayFab stand-in storage.
    PlayFab,
    /// Unity Gaming Services stand-in storage.
    Ugs,
}

impl SourceKind {
    /// Short display label for this save source kind.
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Files => "Files",
            SourceKind::Prefs => "Prefs",
            SourceKind::Steam => "Steam",
            SourceKind::Eos => "EOS",
            SourceKind::Galaxy => "Galaxy",
            SourceKind::PlayFab => "PlayFab",
            SourceKind::Ugs => "UGS",
        }
    }
}

/// One backup of a player's saves.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    /// Its folder's name, `<yyyymmdd-hhmmss>-<why>`.
    pub id: String,
    /// Full path to the backup snapshot directory.
    pub path: PathBuf,
    /// Creation or modification timestamp, if readable.
    pub when: Option<SystemTime>,
}

/// One player's saves, as the manager lists them.
#[derive(Clone, Debug, Default)]
pub struct PlayerSaves {
    /// 0 for player 1.
    pub slot: u32,
    /// Total number of save files found.
    pub files: usize,
    /// Total size of save files in bytes.
    pub bytes: u64,
    /// Timestamp of the most recently modified save file.
    pub newest: Option<SystemTime>,
    /// Distinct save source kinds present for this player.
    pub kinds: Vec<SourceKind>,
    /// Available backups for this player, newest first.
    pub backups: Vec<Backup>,
    /// Its folder (player 1's: the first of its saves' folders, if known).
    pub folder: Option<PathBuf>,
    /// Whether an instance of the game is currently holding this player's lock.
    pub running: bool,
}

impl PlayerSaves {
    /// Returns `true` if any save source kind is present for this player.
    pub fn has_saves(&self) -> bool {
        !self.kinds.is_empty()
    }
}

/// What a copy, swap, reset or restore did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// Number of files copied or installed.
    pub files: usize,
    /// Number of registry keys exported or imported.
    pub keys: usize,
    /// The backup made of what was replaced.
    pub backup: Option<String>,
    /// What was left out, and why.
    pub notes: Vec<String>,
}

/// One game's saves.
pub struct GameSaves {
    /// Stable game identifier derived from the launcher key.
    pub id: String,
    /// Root PeerParty data directory.
    pub data: PathBuf,
    /// Known filesystem roots for save zone classification.
    pub roots: Roots,
    /// Where the game's identity keys are (`Identity::default_dir`).
    pub identity: PathBuf,
    /// The game's exe (for Steam's app id).
    pub exe: Option<PathBuf>,
}

impl GameSaves {
    /// The saves of the game the launcher knows by `key` (its listed exe, lowercase:
    /// `store::key_of`), in `game_dir` (its folder, else the exe's).
    pub fn for_game(key: &str, exe: Option<&Path>, game_dir: Option<&Path>) -> GameSaves {
        let id = layout::game_id(key);
        let data = peerparty_rt::os::data_dir();
        let mut roots = known_roots();
        roots.game_dir = game_dir
            .map(|d| d.to_string_lossy().into_owned())
            .or_else(|| {
                exe.and_then(|e| e.parent())
                    .map(|d| d.to_string_lossy().into_owned())
            });
        roots.shared = vec![
            data.to_string_lossy().into_owned(),
            std::env::temp_dir().to_string_lossy().into_owned(),
        ];
        // The launcher's own record of where the game was last started from wins.
        if let Some(m) = Manifest::read(&layout::game_dir(&data, &id)) {
            if roots.game_dir.is_none() || m.game_root.is_some() {
                roots.game_dir = m.game_root.or(roots.game_dir);
            }
            roots.extra = m.save_paths;
        }
        GameSaves {
            id,
            data,
            roots,
            identity: peerparty_core::Identity::default_dir(),
            exe: exe.map(Path::to_path_buf),
        }
    }

    fn game_dir(&self) -> PathBuf {
        layout::game_dir(&self.data, &self.id)
    }

    fn player_dir(&self, slot: u32) -> PathBuf {
        layout::player_dir(&self.data, &self.id, slot)
    }

    /// Where player 1's saves were seen (logs and caches in the game's folder left
    /// out), and where a Unity game keeps them before it was ever seen there.
    pub fn discovered(&self) -> Vec<Discovered> {
        self.discovered_with_verified_reg().0
    }

    fn discovered_with_verified_reg(&self) -> (Vec<Discovered>, Option<String>) {
        let text = crate::read_to_string_bounded(
            &self.player_dir(0).join(layout::DISCOVERED),
            crate::MAX_SCAN_FILE_BYTES,
        )
        .unwrap_or_default();
        let mut all: Vec<Discovered> = Discovered::parse_all(&text)
            .into_iter()
            .filter(|d| !matches!(d, Discovered::Files { zone: Zone::GameDir, rel, .. } if layout::noise_in_game_dir(rel)))
            .collect();
        let (guesses, verified_reg) = self.unity_saves();
        for guess in guesses {
            let same = |d: &Discovered| match (d, &guess) {
                (
                    Discovered::Files {
                        zone: a, rel: r, ..
                    },
                    Discovered::Files {
                        zone: b, rel: s, ..
                    },
                ) => a == b && r.eq_ignore_ascii_case(s),
                (Discovered::Registry(a), Discovered::Registry(b)) => a.eq_ignore_ascii_case(b),
                _ => false,
            };
            if !all.iter().any(same) {
                all.push(guess);
            }
        }
        (all, verified_reg)
    }

    /// A Unity game's saves before player 1 ran it under PeerParty: its
    /// `persistentDataPath` (`LocalLow\<company>\<product>`) and its PlayerPrefs key
    /// (`HKCU\Software\<company>\<product>`), named by `<exe>_Data\app.info`, when they're
    /// there. Without it the card said player 1 had no saves until the first run.
    fn unity_saves(&self) -> (Vec<Discovered>, Option<String>) {
        let Some(exe) = self.exe.as_deref() else {
            return (Vec::new(), None);
        };
        let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else {
            return (Vec::new(), None);
        };
        let mut data = stem.to_os_string();
        data.push("_Data");
        let info = dir.join(data).join("app.info");
        // Two short lines, company then product; anything else isn't Unity's.
        let text = crate::read_to_string_bounded(&info, 4096).unwrap_or_default();
        let mut lines = text.lines().map(str::trim);
        let ok = |s: &&str| {
            !s.is_empty()
                && s.len() <= 128
                && *s != "."
                && *s != ".."
                && !s.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        };
        let (Some(company), Some(product)) = (lines.next().filter(ok), lines.next().filter(ok))
        else {
            return (Vec::new(), None);
        };
        let rel = format!("{company}\\{product}");
        let mut out = Vec::new();
        if let Some(real) =
            layout::real_path(&self.roots, Zone::LocalLow, &rel).filter(|r| Path::new(r).is_dir())
        {
            out.push(Discovered::Files {
                zone: Zone::LocalLow,
                rel: rel.clone(),
                real,
            });
        }
        let key = format!("Software\\{rel}");
        let verified_reg = if layout::game_registry_key(&key).is_some() && reg::exists(&key) {
            out.push(Discovered::Registry(key.clone()));
            Some(key)
        } else {
            None
        };
        (out, verified_reg)
    }

    fn place_rank(zone: Zone, rel: &str) -> u8 {
        match zone {
            Zone::GameDir if layout::strict_in_game_dir(rel) => 1,
            Zone::GameDir => 2,
            _ => 0,
        }
    }

    /// Notes where player 1's saves are by hand (a folder the player picked).
    pub fn add_discovered_folder(&self, folder: &Path) -> Result<(), SaveError> {
        let full = folder.to_string_lossy().into_owned();
        let Some((zone, rel)) = layout::classify(&self.roots, &full) else {
            return Err(SaveError::Io(format!(
                "{full} isn't a folder of the game's saves (Windows' data folders, Saved Games, Documents or the game's folder)"
            )));
        };
        let mut all = self.discovered();
        let line = Discovered::Files {
            zone,
            rel,
            real: full,
        };
        if !all.contains(&line) {
            all.push(line);
        }
        let dir = self.player_dir(0);
        std::fs::create_dir_all(&dir).map_err(|e| io("making", &dir, e))?;
        let text: String = all.iter().map(|d| d.to_line() + "\r\n").collect();
        atomic_write(&dir.join(layout::DISCOVERED), text.as_bytes())
            .map_err(|e| io("writing", &dir, e))
    }

    // ---- who's running ----

    /// Holds player `slot` for a run of the game: another start as that player is
    /// refused while it's held (`PlayerLock`).
    pub fn lock_player(&self, slot: u32) -> Result<PlayerLock, SaveError> {
        if slot >= layout::MAX_PLAYERS {
            return Err(SaveError::BadPlayer(slot + 1));
        }
        let dir = self.player_dir(slot);
        std::fs::create_dir_all(&dir).map_err(|e| io("making", &dir, e))?;
        PlayerLock::take(&dir.join("running.lock")).ok_or(SaveError::Running(slot + 1))
    }

    /// The first player no run holds, from `from` up, held for this run.
    pub fn lock_first_free(&self, from: u32) -> Option<(u32, PlayerLock)> {
        (from..layout::MAX_PLAYERS).find_map(|s| self.lock_player(s).ok().map(|l| (s, l)))
    }

    /// The players a run of the game holds now.
    pub fn running(&self) -> Vec<u32> {
        (0..layout::MAX_PLAYERS)
            .filter(|s| {
                let p = self.player_dir(*s).join("running.lock");
                p.exists() && PlayerLock::take(&p).is_none()
            })
            .collect()
    }

    fn not_running(&self) -> Result<(), SaveError> {
        match self.running().first() {
            Some(s) => Err(SaveError::Running(s + 1)),
            None => Ok(()),
        }
    }

    // ---- listing ----

    /// Every player's saves (players 1 to 4).
    pub fn inspect(&self) -> Vec<PlayerSaves> {
        self.inspect_with_known().0
    }

    /// Every player's saves (players 1 to 4) along with whether player 1 has any
    /// discovered save locations, reading `discovered()` only once.
    pub fn inspect_with_known(&self) -> (Vec<PlayerSaves>, bool) {
        let running = self.running();
        let (discovered, verified_reg) = self.discovered_with_verified_reg();
        let known = !discovered.is_empty();
        let mut best: Option<(Zone, &str, &str)> = None;
        let mut best_rank = u8::MAX;
        let store_candidates = self.store_candidates();
        let marker = ["\u{1}".to_string()];
        let players = (0..layout::MAX_PLAYERS)
            .map(|slot| {
                let mut p = PlayerSaves {
                    slot,
                    running: running.contains(&slot),
                    backups: self.backups(slot),
                    ..PlayerSaves::default()
                };
                let add = |path: &Path, kind: SourceKind, p: &mut PlayerSaves| -> bool {
                    let (n, bytes, newest) = tree_stats(path);
                    if n > 0 {
                        p.files += n;
                        p.bytes += bytes;
                        p.newest = p.newest.max(newest);
                        if !p.kinds.contains(&kind) {
                            p.kinds.push(kind);
                        }
                        return true;
                    }
                    false
                };
                if slot == 0 {
                    for d in &discovered {
                        if let Discovered::Files { zone, rel, real } = d
                            && add(Path::new(real), SourceKind::Files, &mut p)
                        {
                            let r = Self::place_rank(*zone, rel);
                            if r < best_rank {
                                best_rank = r;
                                best = Some((*zone, rel.as_str(), real.as_str()));
                            }
                        }
                        if let Discovered::Registry(k) = d
                            && (verified_reg
                                .as_deref()
                                .is_some_and(|vk| vk.eq_ignore_ascii_case(k))
                                || reg::exists(k))
                            && !p.kinds.contains(&SourceKind::Prefs)
                        {
                            p.kinds.push(SourceKind::Prefs);
                        }
                    }
                    p.folder = best.as_ref().map(|(.., real)| PathBuf::from(*real));
                } else {
                    let dir = self.player_dir(slot);
                    add(&dir.join("fs"), SourceKind::Files, &mut p);
                    add(&dir.join(layout::STEAM_REMOTE), SourceKind::Steam, &mut p);
                    if reg::exists(&layout::registry_key(&self.id, slot)) {
                        p.kinds.push(SourceKind::Prefs);
                    }
                    // The same game folder as player 1's, when this player has it.
                    let fs = dir.join("fs");
                    p.folder = best
                        .as_ref()
                        .map(|(zone, rel, _)| layout::sandbox_path(&fs, *zone, rel))
                        .filter(|f| f.exists())
                        .or_else(|| Some(fs).filter(|f| f.exists()));
                }
                let disc_slice: &[Discovered] = if slot == 0 { &discovered } else { &[] };
                let tokens: Vec<String> = self
                    .tokens_with(slot, disc_slice)
                    .into_iter()
                    .flatten()
                    .collect();
                let matches = |name: &str| {
                    tokens.iter().any(|t| {
                        layout::remap_name(name, std::slice::from_ref(t), &marker).is_some()
                    })
                };
                for (path, name, kind, children) in &store_candidates {
                    if matches(name) {
                        add(path, *kind, &mut p);
                        continue;
                    }
                    for (child_path, child_name) in children {
                        if matches(child_name) {
                            add(child_path, *kind, &mut p);
                        }
                    }
                }
                p
            })
            .collect();
        (players, known)
    }

    /// A player's backups, newest first.
    pub fn backups(&self, slot: u32) -> Vec<Backup> {
        let dir = self.player_dir(slot).join(layout::BACKUPS);
        let mut v: Vec<Backup> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| Backup {
                id: e.file_name().to_string_lossy().into_owned(),
                path: e.path(),
                when: e
                    .metadata()
                    .ok()
                    .and_then(|m| m.created().or_else(|_| m.modified()).ok()),
            })
            .collect();
        // Newest first: by the id's second, then by when the folder was made. By id alone,
        // two made in one second went by their reasons' names ("before-restore" ahead of
        // a later "before-reset"), and pruning to the newest five could drop the newest.
        fn second(b: &Backup) -> &str {
            b.id.get(..15).unwrap_or("")
        }
        v.sort_by(|a, b| {
            second(b)
                .cmp(second(a))
                .then(b.when.cmp(&a.when))
                .then(b.id.cmp(&a.id))
        });
        v
    }

    // ---- ids ----

    /// The tokens player `slot`'s ids are in save names as; player 1's include the
    /// game's own Steam account's, which its saves may be keyed by.
    fn tokens(&self, slot: u32) -> Vec<Vec<String>> {
        let discovered = if slot == 0 {
            self.discovered()
        } else {
            Vec::new()
        };
        self.tokens_with(slot, &discovered)
    }

    fn tokens_with(&self, slot: u32, discovered: &[Discovered]) -> Vec<Vec<String>> {
        let Some(peer) = peerparty_core::Identity::ensure_slot(&self.identity, slot) else {
            return Vec::new();
        };
        let mut v = Vec::new();
        if slot == 0 {
            for d in discovered {
                if let Discovered::SteamId(real) = d {
                    v.push(layout::id_tokens(&peer.0, *real));
                }
            }
        }
        v.push(layout::id_tokens(&peer.0, layout::lan_steam_id(&peer.0)));
        v.push(layout::id_tokens(
            &peer.0,
            layout::legacy_lan_steam_id(&peer.0),
        ));
        v
    }

    /// (from, to) token lists for renaming `from`'s ids to `to`'s.
    fn remap_pairs(&self, from: u32, to: u32) -> (Vec<String>, Vec<String>) {
        let to_set = self.tokens(to).into_iter().next().unwrap_or_default();
        let (mut f, mut t) = (Vec::new(), Vec::new());
        for set in self.tokens(from) {
            for (a, b) in set.into_iter().zip(to_set.iter()) {
                f.push(a);
                t.push(b.clone());
            }
        }
        (f, t)
    }

    /// PeerParty's stores' entries for player `slot` (named by one of its ids).
    fn store_entries(&self, slot: u32) -> Vec<(PathBuf, SourceKind)> {
        let discovered = if slot == 0 {
            self.discovered()
        } else {
            Vec::new()
        };
        self.store_entries_with(slot, &discovered)
    }

    /// Enumerates candidate entries across `STORES` (at most two folders deep) once
    /// so `inspect_with_known` avoids repeating `read_dir` walks for each player slot.
    #[expect(
        clippy::type_complexity,
        reason = "internal candidate tuple scoped to saves/mod.rs"
    )]
    fn store_candidates(&self) -> Vec<(PathBuf, String, SourceKind, Vec<(PathBuf, String)>)> {
        let Some(game) = self
            .exe
            .as_deref()
            .and_then(|e| e.file_stem())
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (sdk, kind) in STORES {
            let base = self.data.join(sdk).join(&game);
            for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let mut children = Vec::new();
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    for child in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
                        let child_name = child.file_name().to_string_lossy().into_owned();
                        children.push((child.path(), child_name));
                    }
                }
                out.push((e.path(), name, *kind, children));
            }
        }
        out
    }

    fn store_entries_with(
        &self,
        slot: u32,
        discovered: &[Discovered],
    ) -> Vec<(PathBuf, SourceKind)> {
        let tokens: Vec<String> = self
            .tokens_with(slot, discovered)
            .into_iter()
            .flatten()
            .collect();
        let Some(game) = self
            .exe
            .as_deref()
            .and_then(|e| e.file_stem())
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
        else {
            return Vec::new();
        };
        let marker = ["\u{1}".to_string()];
        let matches = |name: &str| {
            tokens
                .iter()
                .any(|t| layout::remap_name(name, std::slice::from_ref(t), &marker).is_some())
        };
        let mut out = Vec::new();
        for (sdk, kind) in STORES {
            let base = self.data.join(sdk).join(&game);
            // Entries keyed by id are at most two folders down (`<game>\<id>`,
            // `<game>\<scope>\<id>.json`). Skip descending into a directory that already
            // matched so nested files containing the same id aren't double-counted or copied.
            for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if matches(&name) {
                    out.push((e.path(), *kind));
                    continue;
                }
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    for child in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
                        let child_name = child.file_name().to_string_lossy().into_owned();
                        if matches(&child_name) {
                            out.push((child.path(), *kind));
                        }
                    }
                }
            }
        }
        out
    }
}
