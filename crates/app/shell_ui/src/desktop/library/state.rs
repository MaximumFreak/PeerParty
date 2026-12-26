//! Library scan state, category/search filter cache, and moved-executable rekeying.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;

use crate::sync::Mutex;

use crate::backend::{
    AppBackend, CompatInfo, GameEntry as Game, GameSource as Source, ScanEvent as Found,
};
use crate::desktop::actions::{compat_worker, start_scan};
use crate::desktop::state::{Category, CompatDone, CompatJob, ProgramsState, RootExesState};
use peerparty_rt::store::{self, Settings};

/// Scanned games, recent history, filter, search, and selection state.
pub(crate) struct LibraryState {
    pub(crate) backend: Arc<dyn AppBackend>,
    pub(crate) scanned: Vec<Game>,
    /// A rescan's finds so far: they replace `scanned` once it's done, so the library
    /// (its filter, the open game) doesn't empty out while it runs.
    pub(crate) rescanned: Option<Vec<Game>>,
    pub(crate) entries: Vec<Game>,
    pub(crate) recent: HashMap<String, u64>,
    pub(crate) scanning: bool,
    pub(crate) found_rx: Receiver<Found>,
    pub(crate) category: Category,
    pub(crate) search: String,
    pub(crate) selected: Option<String>,
    /// Columns in the grid as last drawn (up / down move by a row).
    pub(crate) grid_cols: usize,
    /// Scroll the grid to the selected game.
    pub(crate) scroll_to_selected: bool,
    pub(crate) focus_search: bool,
    /// Widget ID of the Library search input this frame (for search-to-results controller flow).
    pub(crate) search_id: Option<egui::Id>,
    /// Selection active right before focusing search via controller, restored on B cancel.
    pub(crate) pre_search_selected: Option<String>,
    /// The top bar's controls this frame (search, view toggle, rescan, add).
    pub(crate) top_bar_ids: HashSet<egui::Id>,
    /// Category chip IDs this frame (below top_bar, above SteamOS banner / grid).
    pub(crate) chip_ids: HashSet<egui::Id>,
    /// SteamOS setup banner button IDs this frame (below chips, above grid).
    pub(crate) steamos_banner_ids: HashSet<egui::Id>,
    /// Primary button ID of the SteamOS setup banner when visible & interactive.
    pub(crate) steamos_banner_first: Option<egui::Id>,
    /// First interactive button ID in `empty_state` (`Clear` or `Add game`) when shown.
    pub(crate) empty_state_first: Option<egui::Id>,
    /// Rect of the right-side Game Details drawer when open this frame.
    pub(crate) details_rect: Option<egui::Rect>,
    /// The programs in a game's folder (`mainexe::programs`), scanned off the UI thread
    /// when its panel's program list opens.
    pub(crate) programs: ProgramsState,
    /// Non-tool `.exe` files in a scanned game's root folder (`mainexe::root_programs`),
    /// scanned off the UI thread while its panel is open so a subfolder pick can offer a
    /// subtle root-folder hint without stalling on disk I/O.
    pub(crate) root_exes: RootExesState,
    /// Static SDK & anti-cheat scan results keyed by `store::key_of(&g.exe)`.
    pub(crate) compat: HashMap<String, CompatInfo>,
    /// Game keys already queued for static compatibility inspection.
    pub(crate) compat_queued: HashSet<String>,
    pub(crate) compat_tx: Option<Sender<CompatJob>>,
    pub(crate) compat_rx: Receiver<CompatDone>,
    /// Monotonic counters bumped when `entries` or `compat` change, paired with
    /// lightweight structural signatures so direct mutations in tests also invalidate.
    pub(crate) entries_gen: u64,
    pub(crate) compat_gen: u64,
    /// Cached normalized keys/names, hidden/added sets, category counts, and filtered
    /// visible indices so steady-state frames do no per-entry `store::key_of` or
    /// `to_lowercase` allocations.
    pub(crate) cache: Mutex<LibraryCache>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EntriesSig {
    pub(crate) rev: u64,
    pub(crate) ptr: usize,
    pub(crate) len: usize,
    pub(crate) hash: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct CountsSig {
    pub(crate) entries: EntriesSig,
    pub(crate) recent: u64,
    pub(crate) compat_gen: u64,
    pub(crate) compat_len: usize,
    pub(crate) hidden: u64,
    pub(crate) added: u64,
}

#[derive(Default)]
pub(crate) struct LibraryCache {
    pub(crate) entries_sig: Option<EntriesSig>,
    pub(crate) entry_keys: Vec<Arc<str>>,
    pub(crate) entry_names_lower: Vec<String>,
    pub(crate) key_to_index: HashMap<Arc<str>, usize>,
    pub(crate) hidden_sig: Option<u64>,
    pub(crate) hidden_keys: HashSet<String>,
    pub(crate) added_sig: Option<u64>,
    pub(crate) added_keys: HashSet<String>,
    pub(crate) counts_sig: Option<CountsSig>,
    pub(crate) categories: Vec<(Category, usize)>,
    pub(crate) visible_sig: Option<CountsSig>,
    pub(crate) visible_shown: Option<Category>,
    pub(crate) visible_search: String,
    pub(crate) visible: Vec<usize>,
}

fn hash_one<T: std::hash::Hash>(val: &T) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    val.hash(&mut h);
    h.finish()
}

fn entries_sig(rev: u64, entries: &[Game]) -> EntriesSig {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for g in entries {
        g.exe.hash(&mut h);
        g.name.hash(&mut h);
        g.source.hash(&mut h);
    }
    EntriesSig {
        rev,
        ptr: entries.as_ptr() as usize,
        len: entries.len(),
        hash: h.finish(),
    }
}

fn recent_sig(recent: &HashMap<String, u64>) -> u64 {
    let mut acc = recent.len() as u64;
    for (k, v) in recent {
        acc = acc.wrapping_add(hash_one(&(k.as_str(), *v)));
    }
    acc
}

fn in_category_cached(
    g: &Game,
    key: &str,
    c: Category,
    hidden: &HashSet<String>,
    added: &HashSet<String>,
    recent: &HashMap<String, u64>,
    compat: &HashMap<String, CompatInfo>,
) -> bool {
    let is_hidden = hidden.contains(key);
    match c {
        Category::Hidden => is_hidden,
        _ if is_hidden => false,
        Category::All => true,
        Category::Recent => recent.contains_key(key),
        Category::Multiplayer => compat
            .get(key)
            .is_some_and(CompatInfo::is_multiplayer_ready),
        Category::Source(s) => g.source == s && !(s == Source::Added && !added.contains(key)),
    }
}

impl LibraryCache {
    pub(crate) fn sync_entries(&mut self, rev: u64, entries: &[Game]) -> EntriesSig {
        let sig = entries_sig(rev, entries);
        if self.entries_sig != Some(sig) {
            self.entries_sig = Some(sig);
            self.entry_keys.clear();
            self.entry_keys.reserve(entries.len());
            self.entry_names_lower.clear();
            self.entry_names_lower.reserve(entries.len());
            self.key_to_index.clear();
            self.key_to_index.reserve(entries.len());
            for (i, g) in entries.iter().enumerate() {
                let key: Arc<str> = Arc::from(store::key_of(&g.exe));
                self.key_to_index.entry(Arc::clone(&key)).or_insert(i);
                self.entry_keys.push(key);
                self.entry_names_lower.push(g.name.to_lowercase());
            }
        }
        sig
    }

    pub(crate) fn sync_hidden(&mut self, hidden: &[String]) -> u64 {
        let sig = hash_one(&hidden);
        if self.hidden_sig != Some(sig) {
            self.hidden_sig = Some(sig);
            self.hidden_keys.clear();
            self.hidden_keys.extend(hidden.iter().cloned());
        }
        sig
    }

    pub(crate) fn sync_added(&mut self, added: &[PathBuf]) -> u64 {
        let sig = hash_one(&added);
        if self.added_sig != Some(sig) {
            self.added_sig = Some(sig);
            self.added_keys.clear();
            self.added_keys
                .extend(added.iter().map(|p| store::key_of(p)));
        }
        sig
    }

    pub(crate) fn sync_counts(&mut self, lib: &LibraryState, settings: &Settings) -> CountsSig {
        let entries = self.sync_entries(lib.entries_gen, &lib.entries);
        let hidden = self.sync_hidden(&settings.hidden);
        let added = self.sync_added(&settings.added);
        let sig = CountsSig {
            entries,
            recent: recent_sig(&lib.recent),
            compat_gen: lib.compat_gen,
            compat_len: lib.compat.len(),
            hidden,
            added,
        };
        if self.counts_sig != Some(sig) {
            let mut counts: [(Category, usize); 10] = [
                (Category::All, 0),
                (Category::Recent, 0),
                (Category::Multiplayer, 0),
                (Category::Source(Source::Steam), 0),
                (Category::Source(Source::Epic), 0),
                (Category::Source(Source::Gog), 0),
                (Category::Source(Source::Xbox), 0),
                (Category::Source(Source::Folder), 0),
                (Category::Source(Source::Added), 0),
                (Category::Hidden, 0),
            ];
            for (i, g) in lib.entries.iter().enumerate() {
                let key = self.entry_keys[i].as_ref();
                for (c, n) in counts.iter_mut() {
                    if in_category_cached(
                        g,
                        key,
                        *c,
                        &self.hidden_keys,
                        &self.added_keys,
                        &lib.recent,
                        &lib.compat,
                    ) {
                        *n += 1;
                    }
                }
            }
            self.categories.clear();
            for &(c, n) in &counts {
                if matches!(c, Category::All | Category::Recent) || n > 0 {
                    self.categories.push((c, n));
                }
            }
            self.counts_sig = Some(sig);
        }
        sig
    }

    pub(crate) fn sync_visible(&mut self, lib: &LibraryState, settings: &Settings) {
        let sig = self.sync_counts(lib, settings);
        let shown = lib.shown();
        if self.visible_sig == Some(sig)
            && self.visible_shown == Some(shown)
            && self.visible_search == lib.search
        {
            return;
        }
        let needle = lib.search.trim().to_lowercase();
        self.visible.clear();
        for (i, g) in lib.entries.iter().enumerate() {
            let key = self.entry_keys[i].as_ref();
            if in_category_cached(
                g,
                key,
                shown,
                &self.hidden_keys,
                &self.added_keys,
                &lib.recent,
                &lib.compat,
            ) && (needle.is_empty()
                || self.entry_names_lower[i].contains(&needle)
                || key.contains(&needle))
            {
                self.visible.push(i);
            }
        }
        if shown == Category::Recent {
            let keys = &self.entry_keys;
            self.visible
                .sort_by_key(|&i| std::cmp::Reverse(lib.recent.get(keys[i].as_ref()).copied()));
        }
        self.visible_sig = Some(sig);
        self.visible_shown = Some(shown);
        self.visible_search.clear();
        self.visible_search.push_str(&lib.search);
    }
}

impl LibraryState {
    pub(crate) fn is_header_id(&self, id: egui::Id) -> bool {
        self.top_bar_ids.contains(&id)
            || self.chip_ids.contains(&id)
            || self.steamos_banner_ids.contains(&id)
    }

    pub(crate) fn new(
        ctx: &egui::Context,
        folders: Vec<PathBuf>,
        scan: bool,
        backend: &Arc<dyn AppBackend>,
    ) -> LibraryState {
        let found_rx = if scan {
            start_scan(ctx, &folders, backend)
        } else {
            let (_tx, rx) = channel();
            rx
        };
        let (compat_tx, compat_rx) = if scan {
            let (tx, rx) = compat_worker(ctx.clone(), Arc::clone(backend));
            (Some(tx), rx)
        } else {
            let (_tx, rx) = channel();
            (None, rx)
        };
        let mut lib = LibraryState {
            backend: Arc::clone(backend),
            scanned: Vec::new(),
            rescanned: None,
            entries: Vec::new(),
            recent: HashMap::new(),
            scanning: scan,
            found_rx,
            category: Category::All,
            search: String::new(),
            selected: None,
            grid_cols: 1,
            scroll_to_selected: false,
            focus_search: false,
            search_id: None,
            pre_search_selected: None,
            top_bar_ids: HashSet::new(),
            chip_ids: HashSet::new(),
            steamos_banner_ids: HashSet::new(),
            steamos_banner_first: None,
            empty_state_first: None,
            details_rect: None,
            programs: ProgramsState::Empty,
            root_exes: RootExesState::Empty,
            compat: HashMap::new(),
            compat_queued: HashSet::new(),
            compat_tx,
            compat_rx,
            entries_gen: 0,
            compat_gen: 0,
            cache: Mutex::new(LibraryCache::default()),
        };
        lib.reload_recent();
        if !lib.recent.is_empty() {
            lib.category = Category::Recent;
        }
        lib
    }

    pub(crate) fn reload_recent(&mut self) {
        self.recent = store::recent()
            .into_iter()
            .map(|r| (store::key_of(&r.exe), r.when))
            .collect();
    }

    pub(crate) fn rebuild(&mut self, settings: &Settings) {
        let mut seen = HashSet::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        let mut out: Vec<Game> = Vec::new();
        for g in &self.scanned {
            let key = store::key_of(&g.exe);
            if seen.insert(key.clone()) {
                at.insert(key, out.len());
                out.push(g.clone());
            } else if g.source == Source::Folder {
                let e = &mut out[at[&key]];
                if matches!(e.source, Source::Gog | Source::Epic) {
                    e.source = Source::Folder;
                    if e.art.is_none() {
                        e.art = g.art.clone();
                    }
                }
            }
        }
        for exe in &settings.added {
            if exe.is_file() && seen.insert(store::key_of(exe)) {
                out.push(self.backend.loose_game(exe, Source::Added));
            }
        }
        // A launch of a program that's part of a library game (the one picked in place
        // of its found one, or one an earlier scan took for it) is that game's.
        let picked: HashMap<String, String> = settings
            .games
            .iter()
            .filter_map(|(k, o)| Some((store::key_of(o.exe.as_deref()?), k.clone())))
            .collect();
        let launches = store::recent();
        for r in &launches {
            let key = store::key_of(&r.exe);
            if r.exe.is_file()
                && !picked.contains_key(&key)
                && owner(&out, &key).is_none()
                && seen.insert(key)
            {
                out.push(self.backend.loose_game(&r.exe, Source::Added));
            }
        }
        out.sort_by_cached_key(|g| g.name.to_lowercase());
        let recent = resolve_recent_launches(&out, &picked, launches);
        self.recent = recent;
        self.entries = out;
        self.entries_gen = self.entries_gen.wrapping_add(1);
        if let Some(tx) = &self.compat_tx {
            for g in &self.entries {
                let key = store::key_of(&g.exe);
                if self.compat_queued.insert(key.clone()) {
                    let exe = settings.options(&key).exe.unwrap_or_else(|| g.exe.clone());
                    let _ = tx.send(CompatJob {
                        key,
                        exe,
                        dir: g.dir.clone(),
                    });
                }
            }
        }
    }

    pub(crate) fn rescan(
        &mut self,
        ctx: &egui::Context,
        settings: &Settings,
        backend: &Arc<dyn AppBackend>,
    ) {
        self.found_rx = start_scan(ctx, &settings.folders, backend);
        self.rescanned = Some(Vec::new());
        self.scanning = true;
        self.root_exes = RootExesState::Empty;
        self.programs = ProgramsState::Empty;
        self.compat_queued.clear();
        if self.compat_tx.is_none() {
            let (ctx_tx, ctx_rx) = compat_worker(ctx.clone(), Arc::clone(backend));
            self.compat_tx = Some(ctx_tx);
            self.compat_rx = ctx_rx;
        }
        self.reload_recent();
        self.rebuild(settings);
    }

    /// Drains any completed async per-game folder scans (`root_exes` / `programs`) so
    /// abandoning the details drawer or folding Advanced never leaves a `Loading` state
    /// stuck forever. Returns `true` if any state transitioned.
    pub(crate) fn poll_game_scans(&mut self) -> bool {
        let mut changed = false;
        let mut root_finished: Option<(String, Vec<PathBuf>)> = None;
        if let RootExesState::Loading(k, rx) = &self.root_exes {
            match rx.try_recv() {
                Ok(list) => root_finished = Some((k.clone(), list)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => root_finished = Some((k.clone(), Vec::new())),
            }
        }
        if let Some((k, list)) = root_finished {
            self.root_exes = RootExesState::Ready(k, list);
            changed = true;
        }
        let mut prog_finished: Option<(String, Vec<PathBuf>)> = None;
        if let ProgramsState::Loading(k, seed, rx) = &self.programs {
            match rx.try_recv() {
                Ok(list) => prog_finished = Some((k.clone(), list)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => prog_finished = Some((k.clone(), seed.clone())),
            }
        }
        if let Some((k, list)) = prog_finished {
            self.programs = ProgramsState::Ready(k, list);
            changed = true;
        }
        changed
    }

    /// True once a scan has finished.
    pub(crate) fn poll_scan(&mut self, settings: &Settings) -> bool {
        let mut changed = false;
        let mut done = false;
        while let Ok(c) = self.compat_rx.try_recv() {
            let matches_current = self.game(&c.key).is_some_and(|g| {
                settings.options(&c.key).exe.as_deref().unwrap_or(&g.exe) == c.exe.as_path()
            });
            if matches_current {
                self.compat.insert(c.key, c.info);
                self.compat_gen = self.compat_gen.wrapping_add(1);
            }
        }
        loop {
            match self.found_rx.try_recv() {
                Ok(Found::Game(g)) => match self.rescanned.as_mut() {
                    Some(r) => r.push(g),
                    None => {
                        self.scanned.push(g);
                        changed = true;
                    }
                },
                Ok(Found::Done) => {
                    if let Some(r) = self.rescanned.take() {
                        self.scanned = r;
                    }
                    self.scanning = false;
                    changed = true;
                    done = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if self.scanning {
                        // Worker exited before `Found::Done`: discard incomplete rescan
                        // results to preserve the previous library, and unblock UI state.
                        self.rescanned = None;
                        self.scanning = false;
                        changed = true;
                        done = true;
                    }
                    break;
                }
            }
        }
        if changed {
            self.rebuild(settings);
        }
        if done {
            let mut cache = self.cache.lock();
            cache.sync_entries(self.entries_gen, &self.entries);
            let before = self.compat.len();
            self.compat
                .retain(|k, _| cache.key_to_index.contains_key(k.as_str()));
            if self.compat.len() != before {
                self.compat_gen = self.compat_gen.wrapping_add(1);
            }
        }
        done
    }

    pub(crate) fn entry_key(&self, index: usize) -> Arc<str> {
        let mut cache = self.cache.lock();
        cache.sync_entries(self.entries_gen, &self.entries);
        Arc::clone(&cache.entry_keys[index])
    }

    pub(crate) fn game(&self, key: &str) -> Option<&Game> {
        let idx = {
            let mut cache = self.cache.lock();
            cache.sync_entries(self.entries_gen, &self.entries);
            cache.key_to_index.get(key).copied()
        };
        idx.and_then(|i| self.entries.get(i))
    }
}

/// The key of the library game in `games` whose folder holds the program `exe_key` (a
/// `key_of`), the innermost such folder. A game added by hand owns no folder: its folder
/// is only where its program happens to be.
pub(crate) fn owner(games: &[Game], exe_key: &str) -> Option<String> {
    let exe = Path::new(exe_key);
    games
        .iter()
        .filter(|g| {
            g.source != Source::Added
                && !g.dir.as_os_str().is_empty()
                && store::key_of(&g.exe) != exe_key
        })
        .filter(|g| exe.starts_with(store::key_of(&g.dir)))
        .max_by_key(|g| g.dir.components().count())
        .map(|g| store::key_of(&g.exe))
}

fn build_owner_index(games: &[Game]) -> (HashSet<String>, HashMap<PathBuf, Vec<String>>) {
    let mut keys = HashSet::with_capacity(games.len());
    let mut by_dir: HashMap<PathBuf, Vec<String>> = HashMap::new();
    for g in games {
        let exe_key = store::key_of(&g.exe);
        if g.source != Source::Added && !g.dir.as_os_str().is_empty() {
            by_dir
                .entry(PathBuf::from(store::key_of(&g.dir)))
                .or_default()
                .push(exe_key.clone());
        }
        keys.insert(exe_key);
    }
    (keys, by_dir)
}

fn owner_from_index(by_dir: &HashMap<PathBuf, Vec<String>>, exe_key: &str) -> Option<String> {
    Path::new(exe_key).ancestors().find_map(|dir| {
        by_dir
            .get(dir)?
            .iter()
            .rev()
            .find(|k| k.as_str() != exe_key)
            .cloned()
    })
}

fn resolve_recent_launches(
    out: &[Game],
    picked: &HashMap<String, String>,
    launches: Vec<store::Recent>,
) -> HashMap<String, u64> {
    let (out_keys, owner_dirs) = build_owner_index(out);
    let mut recent: HashMap<String, u64> = HashMap::new();
    for r in launches {
        let key = store::key_of(&r.exe);
        let game = if out_keys.contains(&key) {
            key.clone()
        } else {
            picked
                .get(&key)
                .cloned()
                .or_else(|| owner_from_index(&owner_dirs, &key))
                .unwrap_or(key)
        };
        let when = recent.entry(game).or_insert(r.when);
        *when = (*when).max(r.when);
    }
    recent
}

/// Options and Hide kept under a program an earlier scan took for a game (a tool in its
/// folder, before the rules knew better) moved to the program found now, so a better
/// pick keeps what the player set. True if any moved.
pub(crate) fn rekey_moved(settings: &mut Settings, games: &[Game]) -> bool {
    let keys: HashSet<String> = games.iter().map(|g| store::key_of(&g.exe)).collect();
    let mut moved = false;
    let mut stale: Vec<String> = settings
        .games
        .keys()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect();
    stale.sort();
    for old in stale {
        let Some(new) = owner(games, &old) else {
            continue;
        };
        if settings.games.contains_key(&new) {
            continue;
        }
        let Some(mut o) = settings.games.remove(&old) else {
            continue;
        };
        // Picked by hand in place of the one found then: now it's the one found.
        o.exe = o.exe.filter(|e| store::key_of(e) != new);
        eprintln!(
            "peerparty: library: {old}: its options now belong to {new}, the program found for its game"
        );
        settings.games.insert(new, o);
        moved = true;
    }
    let stale: Vec<String> = settings
        .hidden
        .iter()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect();
    for old in stale {
        let Some(new) = owner(games, &old) else {
            continue;
        };
        settings.hidden.retain(|h| *h != old);
        if !settings.hidden.contains(&new) {
            eprintln!(
                "peerparty: library: {old}: hidden, so {new} (the program found for its game) is too"
            );
            settings.hidden.push(new);
        }
        moved = true;
    }
    moved
}

impl LibraryState {
    /// The filter the grid is showing: a search looks through All, whichever filter was
    /// picked (in Hidden it looks through the hidden games, which All leaves out).
    pub(crate) fn shown(&self) -> Category {
        if self.search.trim().is_empty() || self.category == Category::Hidden {
            self.category
        } else {
            Category::All
        }
    }

    /// Picks a filter. A search goes on in All and Hidden; any other filter clears it,
    /// since while it's there the grid would show All instead.
    pub(crate) fn pick_category(&mut self, c: Category) {
        if !matches!(c, Category::All | Category::Hidden) {
            self.search.clear();
        }
        self.pre_search_selected = None;
        self.category = c;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_game(name: &str, dir: &str, exe: &str, source: Source) -> Game {
        Game {
            name: name.into(),
            exe: PathBuf::from(exe),
            dir: PathBuf::from(dir),
            source,
            cover: None,
            art: None,
        }
    }

    #[test]
    fn owner_picks_innermost_non_added_folder_and_ignores_self() {
        let games = vec![
            test_game("Outer", "/games", "/games/outer.exe", Source::Folder),
            test_game("Inner", "/games/sub", "/games/sub/inner.exe", Source::Steam),
            test_game(
                "Added",
                "/games/sub/extra",
                "/games/sub/extra/added.exe",
                Source::Added,
            ),
        ];
        // Self-key is not owned by itself.
        assert_eq!(
            owner(&games, &store::key_of(Path::new("/games/sub/inner.exe"))),
            Some(store::key_of(Path::new("/games/outer.exe")))
        );
        // Deep file inside /games/sub/extra belongs to Inner (Added owns no folder).
        assert_eq!(
            owner(
                &games,
                &store::key_of(Path::new("/games/sub/extra/tool.exe"))
            ),
            Some(store::key_of(Path::new("/games/sub/inner.exe")))
        );
        // Unrelated path has no owner.
        assert_eq!(
            owner(&games, &store::key_of(Path::new("/other/app.exe"))),
            None
        );
    }

    #[test]
    fn rekey_moved_migrates_options_and_hidden_to_new_owner() {
        let games = vec![test_game(
            "Alpha",
            "/games/alpha",
            "/games/alpha/game.exe",
            Source::Folder,
        )];
        let old_key = store::key_of(Path::new("/games/alpha/old_launcher.exe"));
        let new_key = store::key_of(Path::new("/games/alpha/game.exe"));

        let mut settings = Settings::default();
        let opts = store::GameOptions {
            players: 3,
            exe: Some(PathBuf::from("/games/alpha/game.exe")),
            ..Default::default()
        };
        settings.games.insert(old_key.clone(), opts);
        settings.hidden.push(old_key.clone());

        assert!(rekey_moved(&mut settings, &games));
        assert!(!settings.games.contains_key(&old_key));
        let migrated = settings.games.get(&new_key).expect("migrated options");
        assert_eq!(migrated.players, 3);
        // Redundant exe override matching the newly found exe is cleared.
        assert!(migrated.exe.is_none());
        assert_eq!(settings.hidden, vec![new_key]);
        // Second pass is a no-op.
        assert!(!rekey_moved(&mut settings, &games));
    }

    #[test]
    fn library_cache_filters_counts_sorts_recent_and_invalidates() {
        let ctx = egui::Context::default();
        let backend: std::sync::Arc<dyn crate::backend::AppBackend> =
            std::sync::Arc::new(crate::backend::NoopAppBackend);
        let mut lib = LibraryState::new(&ctx, Vec::new(), false, &backend);
        lib.entries = vec![
            test_game("Alpha Quest", "/g/a", "/g/a/alpha.exe", Source::Steam),
            test_game("Beta Drift", "/g/b", "/g/b/beta.exe", Source::Gog),
            test_game("Gamma Ops", "/g/c", "/g/c/gamma.exe", Source::Steam),
        ];
        lib.entries_gen = 1;
        let alpha_key = store::key_of(Path::new("/g/a/alpha.exe"));
        let beta_key = store::key_of(Path::new("/g/b/beta.exe"));
        let gamma_key = store::key_of(Path::new("/g/c/gamma.exe"));

        lib.recent.insert(alpha_key.clone(), 100);
        lib.recent.insert(gamma_key.clone(), 500);
        lib.category = Category::Recent;

        let mut settings = Settings::default();
        {
            let mut cache = lib.cache.lock();
            cache.sync_visible(&lib, &settings);
            // Recent sorts descending by timestamp: Gamma (500) before Alpha (100).
            assert_eq!(cache.visible, vec![2, 0]);
            assert!(cache.categories.contains(&(Category::All, 3)));
            assert!(cache.categories.contains(&(Category::Recent, 2)));
            assert!(
                cache
                    .categories
                    .contains(&(Category::Source(Source::Steam), 2))
            );
            assert!(
                cache
                    .categories
                    .contains(&(Category::Source(Source::Gog), 1))
            );
        }

        // Search overrides Recent to search across All.
        lib.search = "beta".into();
        assert_eq!(lib.shown(), Category::All);
        {
            let mut cache = lib.cache.lock();
            cache.sync_visible(&lib, &settings);
            assert_eq!(cache.visible, vec![1]);
        }

        // Hiding Beta removes it from All/search and puts it in Hidden.
        settings.hidden.push(beta_key.clone());
        {
            let mut cache = lib.cache.lock();
            cache.sync_visible(&lib, &settings);
            assert!(cache.visible.is_empty());
            assert!(cache.categories.contains(&(Category::Hidden, 1)));
            assert!(cache.categories.contains(&(Category::All, 2)));
        }

        // Picking Hidden preserves search; picking Steam clears search.
        lib.pick_category(Category::Hidden);
        assert_eq!(lib.search, "beta");
        assert_eq!(lib.shown(), Category::Hidden);
        {
            let mut cache = lib.cache.lock();
            cache.sync_visible(&lib, &settings);
            assert_eq!(cache.visible, vec![1]);
        }

        lib.pick_category(Category::Source(Source::Steam));
        assert!(lib.search.is_empty());
        assert_eq!(lib.shown(), Category::Source(Source::Steam));
    }

    #[test]
    fn poll_game_scans_transitions_loading_to_ready() {
        let ctx = egui::Context::default();
        let backend: std::sync::Arc<dyn crate::backend::AppBackend> =
            std::sync::Arc::new(crate::backend::NoopAppBackend);
        let mut lib = LibraryState::new(&ctx, Vec::new(), false, &backend);

        let (rtx, rrx) = channel();
        let (ptx, prx) = channel();
        lib.root_exes = RootExesState::Loading("k".into(), rrx);
        lib.programs = ProgramsState::Loading("k".into(), vec![PathBuf::from("seed.exe")], prx);
        assert!(!lib.poll_game_scans());

        rtx.send(vec![PathBuf::from("root.exe")]).unwrap();
        drop(ptx); // Disconnected sender falls back to seed.
        assert!(lib.poll_game_scans());
        assert!(matches!(
            &lib.root_exes,
            RootExesState::Ready(k, v) if k == "k" && v == &[PathBuf::from("root.exe")]
        ));
        assert!(matches!(
            &lib.programs,
            ProgramsState::Ready(k, v) if k == "k" && v == &[PathBuf::from("seed.exe")]
        ));
    }

    #[test]
    fn poll_scan_clears_scanning_and_preserves_library_on_worker_disconnect() {
        let ctx = egui::Context::default();
        let backend: std::sync::Arc<dyn crate::backend::AppBackend> =
            std::sync::Arc::new(crate::backend::NoopAppBackend);
        let existing = Game {
            name: "Existing".into(),
            dir: PathBuf::from("/games/existing"),
            exe: PathBuf::from("/games/existing/game.exe"),
            source: Source::Steam,
            cover: None,
            art: None,
        };
        let mut lib = LibraryState::new(&ctx, Vec::new(), false, &backend);
        lib.scanned = vec![existing.clone()];
        let settings = Settings::default();

        // Simulate a rescan whose worker disconnects before sending `Found::Done`.
        let (tx, rx) = channel();
        lib.found_rx = rx;
        lib.rescanned = Some(Vec::new());
        lib.scanning = true;
        drop(tx);

        assert!(lib.poll_scan(&settings));
        assert!(!lib.scanning);
        assert!(lib.rescanned.is_none());
        assert_eq!(lib.scanned.len(), 1);
        assert_eq!(lib.scanned[0].exe, existing.exe);

        // Subsequent polls after disconnect are idempotent.
        assert!(!lib.poll_scan(&settings));
    }

    #[test]
    fn entries_sig_detects_middle_entry_mutation() {
        let make = |n: &str| Game {
            name: n.into(),
            dir: PathBuf::from(format!("/games/{n}")),
            exe: PathBuf::from(format!("/games/{n}/game.exe")),
            source: Source::Steam,
            cover: None,
            art: None,
        };
        let mut entries = vec![make("a"), make("b"), make("c")];
        let sig_before = entries_sig(7, &entries);
        entries[1].name = "b-renamed".into();
        let sig_after = entries_sig(7, &entries);
        assert_ne!(sig_before, sig_after);
    }

    #[test]
    fn resolve_recent_launches_matches_exact_picked_owner_and_ties() {
        let games = vec![
            test_game("Outer", "/Games", "/Games/Outer.exe", Source::Folder),
            test_game("SubA", "/Games/Sub", "/Games/Sub/A.exe", Source::Steam),
            test_game("SubB", "/Games/Sub", "/Games/Sub/B.exe", Source::Gog),
            test_game("Added", "/Games/Sub/X", "/Games/Sub/X/U.exe", Source::Added),
        ];
        let (_, by_dir) = build_owner_index(&games);
        for probe in [
            "/games/sub/b.exe",
            "/games/sub/x/tool.exe",
            "/games/sub/other.exe",
            "/other/app.exe",
        ] {
            assert_eq!(owner_from_index(&by_dir, probe), owner(&games, probe));
        }

        let mut picked = HashMap::new();
        let picked_exe = store::key_of(Path::new("/Games/Sub/Picked.exe"));
        let outer_key = store::key_of(Path::new("/Games/Outer.exe"));
        let sub_b_key = store::key_of(Path::new("/Games/Sub/B.exe"));
        picked.insert(picked_exe, outer_key.clone());

        let launches = vec![
            store::Recent {
                when: 10,
                exe: PathBuf::from("/GAMES/OUTER.EXE"),
            },
            store::Recent {
                when: 25,
                exe: PathBuf::from("/games/sub/picked.exe"),
            },
            store::Recent {
                when: 40,
                exe: PathBuf::from("/games/sub/x/tool.exe"),
            },
            store::Recent {
                when: 15,
                exe: PathBuf::from("/standalone/app.exe"),
            },
        ];
        let got = resolve_recent_launches(&games, &picked, launches);
        assert_eq!(got.get(&outer_key), Some(&25));
        assert_eq!(got.get(&sub_b_key), Some(&40));
        assert_eq!(got.get("/standalone/app.exe"), Some(&15));
    }

    #[test]
    fn cached_sort_matches_sort_by_key_for_case_and_ties() {
        let mut by_key = vec![
            test_game("beta", "/g/1", "/g/1/a.exe", Source::Steam),
            test_game("Alpha", "/g/2", "/g/2/a.exe", Source::Steam),
            test_game("alpha", "/g/3", "/g/3/a.exe", Source::Gog),
            test_game("Gamma", "/g/4", "/g/4/a.exe", Source::Folder),
        ];
        let mut by_cached = by_key.clone();
        by_key.sort_by_key(|g| g.name.to_lowercase());
        by_cached.sort_by_cached_key(|g| g.name.to_lowercase());
        let by_key_names: Vec<&str> = by_key.iter().map(|g| g.name.as_str()).collect();
        let by_cached_names: Vec<&str> = by_cached.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(by_cached_names, by_key_names);
    }
}
