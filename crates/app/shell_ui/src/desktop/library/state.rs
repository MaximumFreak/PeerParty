//! Library scan state, category/search filter cache, and moved-executable rekeying.

mod cache;
mod owner;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::sync::Mutex;

use crate::backend::{
    AppBackend, CompatInfo, GameEntry as Game, GameSource as Source, ScanEvent as Found,
};
use crate::desktop::actions::{compat_worker, start_scan};
use crate::desktop::state::{Category, CompatDone, CompatJob, ProgramsState, RootExesState};
use peerparty_rt::store::{self, Settings};

pub(crate) use cache::LibraryCache;
use owner::resolve_recent_launches;
pub(crate) use owner::{owner, rekey_moved};

/// Minimum interval between incremental `rebuild()` calls during initial streaming scan.
const SCAN_REBUILD_INTERVAL: Duration = Duration::from_millis(150);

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
    /// Last time `rebuild()` ran (throttles incremental rebuilds during initial streaming scan).
    pub(crate) last_scan_rebuild: Option<Instant>,
    /// True when new scan results arrived since the last `rebuild()`.
    pub(crate) scan_dirty: bool,
    /// Cached normalized keys/names, hidden/added sets, category counts, and filtered
    /// visible indices so steady-state frames do no per-entry `store::key_of` or
    /// `to_lowercase` allocations.
    pub(crate) cache: Mutex<LibraryCache>,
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
            last_scan_rebuild: None,
            scan_dirty: false,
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
        let mut at: HashMap<String, usize> = HashMap::with_capacity(self.scanned.len());
        let mut out: Vec<Game> = Vec::with_capacity(self.scanned.len());
        for g in &self.scanned {
            let idx = *at.entry(store::key_of(&g.exe)).or_insert(out.len());
            if idx == out.len() {
                out.push(g.clone());
            } else if g.source == Source::Folder
                && let Some(e) = out.get_mut(idx)
                && matches!(e.source, Source::Gog | Source::Epic)
            {
                e.source = Source::Folder;
                if e.art.is_none() {
                    e.art = g.art.clone();
                }
            }
        }
        for exe in &settings.added {
            if exe.is_file() && *at.entry(store::key_of(exe)).or_insert(out.len()) == out.len() {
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
                && *at.entry(key).or_insert(out.len()) == out.len()
            {
                out.push(self.backend.loose_game(&r.exe, Source::Added));
            }
        }
        out.sort_by_cached_key(|g| g.name.to_lowercase());
        let recent = resolve_recent_launches(&out, &picked, launches);
        self.recent = recent;
        self.entries = out;
        self.entries_gen = self.entries_gen.wrapping_add(1);
        self.last_scan_rebuild = Some(Instant::now());
        self.scan_dirty = false;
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
            self.scan_dirty = true;
        }
        if self.scan_dirty {
            let interval_elapsed = self
                .last_scan_rebuild
                .is_none_or(|last| last.elapsed() >= SCAN_REBUILD_INTERVAL);
            if done || self.entries.is_empty() || interval_elapsed {
                self.rebuild(settings);
            }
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
        cache
            .entry_keys
            .get(index)
            .cloned()
            .unwrap_or_else(|| Arc::from(""))
    }

    pub(crate) fn entry_key_and_media_uris(
        &self,
        index: usize,
    ) -> (Arc<str>, Option<Arc<str>>, Option<Arc<str>>) {
        let mut cache = self.cache.lock();
        cache.sync_entries(self.entries_gen, &self.entries);
        let key = cache
            .entry_keys
            .get(index)
            .cloned()
            .unwrap_or_else(|| Arc::from(""));
        let cover_uri = cache.entry_cover_uris.get(index).cloned().flatten();
        let art_uri = cache.entry_art_uris.get(index).cloned().flatten();
        (key, cover_uri, art_uri)
    }

    pub(crate) fn entry_media_uris(&self, key: &str) -> (Option<Arc<str>>, Option<Arc<str>>) {
        let mut cache = self.cache.lock();
        cache.sync_entries(self.entries_gen, &self.entries);
        let Some(&i) = cache.key_to_index.get(key) else {
            return (None, None);
        };
        (
            cache.entry_cover_uris.get(i).cloned().flatten(),
            cache.entry_art_uris.get(i).cloned().flatten(),
        )
    }

    pub(crate) fn entry_exe_display(&self, index: usize) -> Arc<str> {
        let mut cache = self.cache.lock();
        cache.sync_entries(self.entries_gen, &self.entries);
        cache
            .entry_exe_displays
            .get(index)
            .cloned()
            .unwrap_or_else(|| Arc::from(""))
    }

    pub(crate) fn game(&self, key: &str) -> Option<&Game> {
        let idx = {
            let mut cache = self.cache.lock();
            cache.sync_entries(self.entries_gen, &self.entries);
            cache.key_to_index.get(key).copied()
        };
        idx.and_then(|i| self.entries.get(i))
    }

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
