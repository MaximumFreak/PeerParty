//! Snapshot capture, remap, install, backup, copy, swap, reset, and restore operations.

use std::path::{Path, PathBuf};

use peerparty_protocol::saves::{self as layout, Discovered, Zone};

use super::fs_ops::{
    Manifest, copy_tree, copy_tree_if_exists, remove_any, rename_tokens, seed_entries,
};
use super::{GameSaves, KEEP_BACKUPS, MAX_COPY, Report, SaveError, atomic_write, io, reg};

impl GameSaves {
    // ---- snapshots ----

    /// Player `slot`'s saves, copied into `into` (a new folder).
    fn capture(&self, slot: u32, into: &Path, report: &mut Report) -> Result<(), SaveError> {
        std::fs::create_dir_all(into).map_err(|e| io("making", into, e))?;
        let mut lines: Vec<String> = vec![format!("player\t{}", slot + 1)];
        let mut budget = MAX_COPY;
        if slot == 0 {
            let found = self.discovered();
            let mut keys: Vec<String> = Vec::new();
            for d in &found {
                match d {
                    Discovered::Files { zone, rel, real } => {
                        let from = Path::new(real);
                        let to = layout::sandbox_path(&into.join("fs"), *zone, rel);
                        let Some(copied) = copy_tree_if_exists(from, &to, &mut budget, real)?
                        else {
                            continue;
                        };
                        report.files += copied;
                        lines.push(
                            Discovered::Files {
                                zone: *zone,
                                rel: rel.clone(),
                                real: real.clone(),
                            }
                            .to_line(),
                        );
                    }
                    Discovered::Registry(k) => {
                        if reg::exists(k) {
                            keys.push(k.clone());
                            lines.push(Discovered::Registry(k.clone()).to_line());
                        }
                    }
                    Discovered::SteamId(_) | Discovered::SteamRemote => {}
                }
            }
            report.keys += reg::export(&keys, "Software\\", &into.join("registry.json"))?;
            if let Some(remote) = self.steam_cloud_folder(&found) {
                report.files += copy_tree(
                    &remote,
                    &into.join(layout::STEAM_REMOTE),
                    &mut budget,
                    "player 1's Steam Cloud files",
                )?;
            }
        } else {
            let dir = self.player_dir(slot);
            for part in ["fs", layout::STEAM_REMOTE] {
                let src = dir.join(part);
                if let Some(copied) = copy_tree_if_exists(
                    &src,
                    &into.join(part),
                    &mut budget,
                    &format!("player {}'s saves", slot + 1),
                )? {
                    report.files += copied;
                }
            }
            let whiteouts = dir.join(layout::WHITEOUTS);
            match std::fs::copy(&whiteouts, into.join(layout::WHITEOUTS)) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io("copying", &dir, e)),
            }
            report.keys += reg::export(
                &[layout::registry_key(&self.id, slot)],
                &format!("{}\\", layout::registry_key(&self.id, slot)),
                &into.join("registry.json"),
            )?;
        }
        for (path, _) in self.store_entries(slot) {
            let Some(sdk) = path
                .strip_prefix(&self.data)
                .ok()
                .and_then(|r| r.components().next())
                .map(|c| c.as_os_str().to_owned())
            else {
                continue;
            };
            let rel = path
                .strip_prefix(self.data.join(&sdk))
                .unwrap_or(&path)
                .to_path_buf();
            report.files += copy_tree(
                &path,
                &into.join("stores").join(&sdk).join(rel),
                &mut budget,
                "PeerParty's stores",
            )?;
        }
        let text = lines.join("\r\n") + "\r\n";
        atomic_write(&into.join("snapshot.txt"), text.as_bytes())
            .map_err(|e| io("writing", into, e))
    }

    /// Renames `from`'s ids to `to`'s in a snapshot's file and folder names.
    fn remap(&self, snap: &Path, from: u32, to: u32) -> Result<usize, SaveError> {
        let (f, t) = self.remap_pairs(from, to);
        if f.is_empty() {
            return Ok(0);
        }
        let mut n = 0;
        for part in ["fs", layout::STEAM_REMOTE, "stores"] {
            n += rename_tokens(&snap.join(part), &f, &t)?;
        }
        Ok(n)
    }

    /// Puts snapshot `snap` in place as player `slot`'s saves, its own replaced.
    fn install(&self, snap: &Path, slot: u32, report: &mut Report) -> Result<(), SaveError> {
        let mut budget = MAX_COPY;
        let reg_file = snap.join("registry.json");
        if slot == 0 {
            // Clear player 1's existing discovered save folders and registry keys first so
            // entries absent from `snap` (e.g. swapping with an empty player) don't linger.
            let mut known = self.discovered();
            let mut known_changed = false;
            for d in &known {
                match d {
                    Discovered::Files { real, .. } => remove_any(Path::new(real))
                        .map_err(|e| io("replacing", Path::new(real), e))?,
                    Discovered::Registry(k) => reg::delete(k),
                    _ => {}
                }
            }
            // Each game folder of the snapshot goes where player 1's game keeps it.
            let snap_fs = snap.join("fs");
            for (zone, rel) in seed_entries(&snap_fs) {
                let existing = known.iter().find_map(|d| match d {
                    Discovered::Files {
                        zone: z,
                        rel: r,
                        real,
                    } if *z == zone && r.eq_ignore_ascii_case(&rel) => Some(real.clone()),
                    _ => None,
                });
                let is_new = existing.is_none();
                let real = match (zone, existing) {
                    (_, Some(r)) => r,
                    // The game's own folder: only its folders of saves.
                    (Zone::GameDir, None) if layout::strict_in_game_dir(&rel) => {
                        match layout::real_path(&self.roots, zone, &rel) {
                            Some(r) => r,
                            None => continue,
                        }
                    }
                    (Zone::GameDir | Zone::SteamUserdata, None) => {
                        report.notes.push(format!(
                            "{}\\{rel} left out: player 1's game was never seen using it",
                            zone.dir_name()
                        ));
                        continue;
                    }
                    (_, None) => match layout::real_path(&self.roots, zone, &rel) {
                        Some(r) => r,
                        None => continue,
                    },
                };
                let from = layout::sandbox_path(&snap_fs, zone, &rel);
                let to = PathBuf::from(&real);
                // Existing known paths were already removed above; only clear newly discovered
                // destinations to avoid a redundant syscall per entry.
                if is_new {
                    remove_any(&to).map_err(|e| io("replacing", &to, e))?;
                }
                report.files += copy_tree(&from, &to, &mut budget, &real)?;
                if is_new {
                    known.push(Discovered::Files { zone, rel, real });
                    known_changed = true;
                }
            }
            // Keys: each of the snapshot's under Software.
            let (imported_n, imported_keys) = reg::import_with_keys(&reg_file, "Software\\", true)?;
            report.keys += imported_n;
            for key in imported_keys {
                if !known
                    .iter()
                    .any(|d| matches!(d, Discovered::Registry(k) if k.eq_ignore_ascii_case(&key)))
                {
                    known.push(Discovered::Registry(key));
                    known_changed = true;
                }
            }
            if known_changed {
                let dir = self.player_dir(0);
                std::fs::create_dir_all(&dir).map_err(|e| io("making", &dir, e))?;
                let text: String = known.iter().map(|d| d.to_line() + "\r\n").collect();
                atomic_write(&dir.join(layout::DISCOVERED), text.as_bytes())
                    .map_err(|e| io("writing", &dir, e))?;
            }
            if snap.join(layout::STEAM_REMOTE).exists() {
                report
                    .notes
                    .push("Steam Cloud files are left as Steam has them for player 1".into());
            }
        } else {
            let dir = self.player_dir(slot);
            std::fs::create_dir_all(&dir).map_err(|e| io("making", &dir, e))?;
            for part in ["fs", layout::STEAM_REMOTE] {
                let dst = dir.join(part);
                let src = snap.join(part);
                remove_any(&dst).map_err(|e| io("replacing", &dst, e))?;
                report.files += copy_tree_if_exists(
                    &src,
                    &dst,
                    &mut budget,
                    &format!("player {}'s saves", slot + 1),
                )?
                .unwrap_or(0);
            }
            let whiteouts_dst = dir.join(layout::WHITEOUTS);
            let whiteouts_src = snap.join(layout::WHITEOUTS);
            let _ = std::fs::remove_file(&whiteouts_dst);
            if whiteouts_src.exists() {
                std::fs::copy(&whiteouts_src, &whiteouts_dst)
                    .map_err(|e| io("copying", &dir, e))?;
            }
            let key = layout::registry_key(&self.id, slot);
            reg::delete(&key);
            report.keys += reg::import(&reg_file, &format!("{key}\\"), false)?;
        }
        // PeerParty's stores: this player's entries replaced by the snapshot's.
        for (path, _) in self.store_entries(slot) {
            remove_any(&path).map_err(|e| io("replacing", &path, e))?;
        }
        let stores = snap.join("stores");
        if stores.exists() {
            report.files += copy_tree(&stores, &self.data, &mut budget, "PeerParty's stores")?;
        }
        Ok(())
    }

    /// Clears player `slot`'s saves (after a backup).
    fn clear(&self, slot: u32) -> Result<(), SaveError> {
        if slot == 0 {
            for d in self.discovered() {
                match d {
                    Discovered::Files { real, .. } => remove_any(Path::new(&real))
                        .map_err(|e| io("removing", Path::new(&real), e))?,
                    Discovered::Registry(k) => reg::delete(&k),
                    _ => {}
                }
            }
        } else {
            let dir = self.player_dir(slot);
            for part in ["fs", layout::STEAM_REMOTE, layout::WHITEOUTS] {
                let dst = dir.join(part);
                remove_any(&dst).map_err(|e| io("removing", &dst, e))?;
            }
            reg::delete(&layout::registry_key(&self.id, slot));
        }
        for (path, _) in self.store_entries(slot) {
            remove_any(&path).map_err(|e| io("removing", &path, e))?;
        }
        Ok(())
    }

    /// Backs up player `slot`'s saves as `why`; the oldest beyond `KEEP_BACKUPS` go.
    fn backup(&self, slot: u32, why: &str) -> Result<String, SaveError> {
        let [y, mo, d, h, mi, s] = peerparty_rt::os::local_time();
        let mut id = format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{why}");
        let dir = self.player_dir(slot).join(layout::BACKUPS);
        let mut n = 2;
        while dir.join(&id).exists() {
            id = format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{why}-{n}");
            n += 1;
        }
        let into = dir.join(&id);
        let mut r = Report::default();
        if let Err(e) = self.capture(slot, &into, &mut r) {
            let _ = std::fs::remove_dir_all(&into);
            return Err(e);
        }
        for old in self.backups(slot).into_iter().skip(KEEP_BACKUPS) {
            let _ = std::fs::remove_dir_all(&old.path);
        }
        Ok(id)
    }

    pub(super) fn staging(&self, what: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = self
            .game_dir()
            .join(format!(".staging-{what}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    fn check(&self, slots: &[u32]) -> Result<(), SaveError> {
        for s in slots {
            if *s >= layout::MAX_PLAYERS {
                return Err(SaveError::BadPlayer(s + 1));
            }
        }
        self.not_running()
    }

    // ---- what the player asks for ----

    /// Player `from`'s saves become player `to`'s too (0 is player 1); `to`'s own are
    /// backed up first.
    pub fn copy(&self, from: u32, to: u32) -> Result<Report, SaveError> {
        if from == to {
            return Err(SaveError::Same);
        }
        self.check(&[from, to])?;
        let stage = self.staging("copy");
        let mut report = Report::default();
        let staged = self
            .capture(from, &stage, &mut report)
            .and_then(|()| self.remap(&stage, from, to));
        if let Err(e) = staged {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(e);
        }
        let backup = match self.backup(to, &format!("before-copy-from-p{}", from + 1)) {
            Ok(b) => b,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&stage);
                return Err(e);
            }
        };
        report.backup = Some(backup.clone());
        let mut put = Report::default();
        let done = self.install(&stage, to, &mut put);
        let _ = std::fs::remove_dir_all(&stage);
        report.notes.extend(put.notes);
        if let Err(e) = done {
            // What was there comes back.
            let backup_dir = self.player_dir(to).join(layout::BACKUPS).join(&backup);
            if let Some(note) = self.restore_or_note(to, &backup_dir) {
                return Err(SaveError::Io(format!("{e}; {note}")));
            }
            return Err(e);
        }
        Ok(report)
    }

    /// Players `a` and `b` swap saves (both backed up first).
    pub fn swap(&self, a: u32, b: u32) -> Result<Report, SaveError> {
        if a == b {
            return Err(SaveError::Same);
        }
        self.check(&[a, b])?;
        let (sa, sb) = (self.staging("swap-a"), self.staging("swap-b"));
        let mut report = Report::default();
        let staged = self
            .capture(a, &sa, &mut report)
            .and_then(|()| self.capture(b, &sb, &mut report))
            .and_then(|()| self.remap(&sa, a, b))
            .and_then(|_| self.remap(&sb, b, a));
        let cleanup = || {
            let _ = std::fs::remove_dir_all(&sa);
            let _ = std::fs::remove_dir_all(&sb);
        };
        if let Err(e) = staged {
            cleanup();
            return Err(e);
        }
        let ba = match self.backup(a, &format!("before-swap-with-p{}", b + 1)) {
            Ok(id) => id,
            Err(e) => {
                cleanup();
                return Err(e);
            }
        };
        let bb = match self.backup(b, &format!("before-swap-with-p{}", a + 1)) {
            Ok(id) => id,
            Err(e) => {
                let _ = std::fs::remove_dir_all(self.player_dir(a).join(layout::BACKUPS).join(&ba));
                cleanup();
                return Err(e);
            }
        };
        let mut put = Report::default();
        let done = self
            .install(&sa, b, &mut put)
            .and_then(|()| self.install(&sb, a, &mut put));
        cleanup();
        report.notes.extend(put.notes);
        report.backup = Some(format!("{ba}, {bb}"));
        if let Err(e) = done {
            let mut rollback_errs = Vec::new();
            let dir_a = self.player_dir(a).join(layout::BACKUPS).join(&ba);
            let dir_b = self.player_dir(b).join(layout::BACKUPS).join(&bb);
            if let Some(note) = self.restore_or_note(a, &dir_a) {
                rollback_errs.push(note);
            }
            if let Some(note) = self.restore_or_note(b, &dir_b) {
                rollback_errs.push(note);
            }
            if !rollback_errs.is_empty() {
                return Err(SaveError::Io(format!("{e}; {}", rollback_errs.join("; "))));
            }
            return Err(e);
        }
        Ok(report)
    }

    /// Player `slot` starts fresh; what it had is a backup.
    pub fn reset(&self, slot: u32) -> Result<Report, SaveError> {
        self.check(&[slot])?;
        let backup = self.backup(slot, "before-reset")?;
        self.clear(slot)?;
        Ok(Report {
            backup: Some(backup),
            ..Report::default()
        })
    }

    /// Player `slot`'s saves become backup `id` again; what it has now is a backup.
    pub fn restore(&self, slot: u32, id: &str) -> Result<Report, SaveError> {
        self.check(&[slot])?;
        if id.is_empty() || id.contains(['/', '\\', ':', '\0']) || id.starts_with('.') {
            return Err(SaveError::NoBackup(id.to_string()));
        }
        let src = self.player_dir(slot).join(layout::BACKUPS).join(id);
        if !src.join("snapshot.txt").exists() {
            return Err(SaveError::NoBackup(id.to_string()));
        }
        // Copied out first: the backup made next may rotate this one away.
        let stage = self.staging("restore");
        let mut report = Report::default();
        let mut budget = MAX_COPY;
        if let Err(e) = copy_tree(&src, &stage, &mut budget, id) {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(e);
        }
        let backup = match self.backup(slot, "before-restore") {
            Ok(b) => b,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&stage);
                return Err(e);
            }
        };
        let done = self.install(&stage, slot, &mut report);
        let _ = std::fs::remove_dir_all(&stage);
        report.backup = Some(backup.clone());
        if let Err(e) = done {
            // What was there comes back.
            let backup_dir = self.player_dir(slot).join(layout::BACKUPS).join(&backup);
            if let Some(note) = self.restore_or_note(slot, &backup_dir) {
                return Err(SaveError::Io(format!("{e}; {note}")));
            }
            return Err(e);
        }
        Ok(report)
    }

    fn restore_or_note(&self, slot: u32, backup: &Path) -> Option<String> {
        match self.restore_from(slot, backup) {
            Ok(()) => None,
            Err(re) => {
                let msg = format!(
                    "rollback of player {} from {} failed: {re}",
                    slot + 1,
                    backup.display()
                );
                peerparty_rt::logging::shell_note(&format!("saves: {msg}"));
                Some(msg)
            }
        }
    }

    fn restore_from(&self, slot: u32, backup: &Path) -> Result<(), SaveError> {
        self.clear(slot)?;
        self.install(backup, slot, &mut Report::default())
    }

    /// The backups of every player beyond the newest one, removed.
    pub fn clean_backups(&self, slot: u32) -> usize {
        let mut n = 0;
        for old in self.backups(slot).into_iter().skip(1) {
            if std::fs::remove_dir_all(&old.path).is_ok() {
                n += 1;
            }
        }
        n
    }

    /// Player 1's Steam Cloud files on this PC (`<Steam>\userdata\<account>\<app>\remote`),
    /// when the game was seen using them.
    fn steam_cloud_folder(&self, found: &[Discovered]) -> Option<PathBuf> {
        if !found.contains(&Discovered::SteamRemote) {
            return None;
        }
        let account = found.iter().find_map(|d| {
            if let Discovered::SteamId(id) = d {
                Some(*id as u32)
            } else {
                None
            }
        })?;
        let exe = self.exe.as_deref()?;
        let app = crate::steamid::quick_app_id(exe).or_else(|| {
            crate::steamid::Game::look(exe, self.roots.game_dir.as_deref().map(Path::new))
                .app_id(exe)
        })?;
        let dir = reg::steam_path()?
            .join("userdata")
            .join(account.to_string())
            .join(app)
            .join("remote");
        dir.is_dir().then_some(dir)
    }

    /// Notes the game for the save manager (`manifest.json`), at each start.
    pub fn note_start(&self, exe: &Path, game_root: Option<&Path>, save_paths: &[String]) {
        let m = Manifest {
            exe: exe.to_string_lossy().into_owned(),
            game_root: game_root.map(|r| r.to_string_lossy().into_owned()),
            save_paths: save_paths.to_vec(),
        };
        m.write(&self.game_dir());
    }

    /// Whether any later player has saves of its own here.
    pub fn later_players_have_saves(&self) -> bool {
        (1..layout::MAX_PLAYERS).any(|s| {
            self.player_dir(s).join("fs").exists()
                || self.player_dir(s).join(layout::STEAM_REMOTE).exists()
        })
    }

    /// Fast check (no game-folder scan or shell-folder lookup) for whether any later
    /// player has saves of its own for `key` (the listed exe, lowercase: `store::key_of`).
    pub fn has_later_players(key: &str) -> bool {
        let data = peerparty_rt::os::data_dir();
        let id = layout::game_id(key);
        (1..layout::MAX_PLAYERS).any(|s| {
            let dir = layout::player_dir(&data, &id, s);
            dir.join("fs").exists() || dir.join(layout::STEAM_REMOTE).exists()
        })
    }
}
