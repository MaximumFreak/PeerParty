//! Cached normalized keys/names, hidden/added sets, category counts, and visible indices.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use super::LibraryState;
use crate::backend::{CompatInfo, GameEntry as Game, GameSource as Source};
use crate::desktop::file_uri;
use crate::desktop::state::Category;
use peerparty_rt::store::{self, Settings};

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

pub(crate) struct LibraryCache {
    pub(crate) entries_sig: Option<EntriesSig>,
    pub(crate) entry_keys: Vec<Arc<str>>,
    pub(crate) entry_names_lower: Vec<String>,
    pub(crate) entry_cover_uris: Vec<Option<Arc<str>>>,
    pub(crate) entry_art_uris: Vec<Option<Arc<str>>>,
    pub(crate) entry_exe_displays: Vec<Arc<str>>,
    pub(crate) key_to_index: HashMap<Arc<str>, usize>,
    pub(crate) hidden_sig: u64,
    pub(crate) hidden_src: Vec<String>,
    pub(crate) hidden_keys: HashSet<String>,
    pub(crate) added_sig: u64,
    pub(crate) added_src: Vec<PathBuf>,
    pub(crate) added_keys: HashSet<String>,
    pub(crate) recent_sig: u64,
    pub(crate) recent_src: Vec<(String, u64)>,
    pub(crate) counts_sig: Option<CountsSig>,
    pub(crate) categories: Vec<(Category, usize)>,
    pub(crate) visible_sig: Option<CountsSig>,
    pub(crate) visible_shown: Option<Category>,
    pub(crate) visible_search: String,
    pub(crate) visible: Arc<[usize]>,
}

impl Default for LibraryCache {
    fn default() -> Self {
        Self {
            entries_sig: None,
            entry_keys: Vec::new(),
            entry_names_lower: Vec::new(),
            entry_cover_uris: Vec::new(),
            entry_art_uris: Vec::new(),
            entry_exe_displays: Vec::new(),
            key_to_index: HashMap::new(),
            hidden_sig: 0,
            hidden_src: Vec::new(),
            hidden_keys: HashSet::new(),
            added_sig: 0,
            added_src: Vec::new(),
            added_keys: HashSet::new(),
            recent_sig: 0,
            recent_src: Vec::new(),
            counts_sig: None,
            categories: Vec::new(),
            visible_sig: None,
            visible_shown: None,
            visible_search: String::new(),
            visible: Arc::from([]),
        }
    }
}

pub(super) fn entries_sig(rev: u64, entries: &[Game]) -> EntriesSig {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for g in entries {
        g.exe.hash(&mut h);
        g.name.hash(&mut h);
        g.source.hash(&mut h);
        g.cover.hash(&mut h);
        g.art.hash(&mut h);
    }
    EntriesSig {
        rev,
        ptr: entries.as_ptr() as usize,
        len: entries.len(),
        hash: h.finish(),
    }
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
        let ptr = entries.as_ptr() as usize;
        let len = entries.len();
        if let Some(prev) = self.entries_sig
            && prev.rev == rev
            && prev.ptr == ptr
            && prev.len == len
        {
            return prev;
        }
        let sig = entries_sig(rev, entries);
        if self.entries_sig != Some(sig) {
            self.entries_sig = Some(sig);
            self.entry_keys.clear();
            self.entry_keys.reserve(entries.len());
            self.entry_names_lower.clear();
            self.entry_names_lower.reserve(entries.len());
            self.entry_cover_uris.clear();
            self.entry_cover_uris.reserve(entries.len());
            self.entry_art_uris.clear();
            self.entry_art_uris.reserve(entries.len());
            self.entry_exe_displays.clear();
            self.entry_exe_displays.reserve(entries.len());
            self.key_to_index.clear();
            self.key_to_index.reserve(entries.len());
            for (i, g) in entries.iter().enumerate() {
                let key: Arc<str> = Arc::from(store::key_of(&g.exe));
                self.key_to_index.entry(Arc::clone(&key)).or_insert(i);
                self.entry_keys.push(key);
                self.entry_names_lower.push(g.name.to_lowercase());
                self.entry_cover_uris
                    .push(g.cover.as_deref().map(|p| Arc::from(file_uri(p))));
                self.entry_art_uris
                    .push(g.art.as_deref().map(|p| Arc::from(file_uri(p))));
                self.entry_exe_displays
                    .push(Arc::from(g.exe.display().to_string()));
            }
        }
        sig
    }

    pub(crate) fn sync_hidden(&mut self, hidden: &[String]) -> u64 {
        if self.hidden_src.as_slice() != hidden {
            self.hidden_sig = self.hidden_sig.wrapping_add(1);
            self.hidden_src.clear();
            self.hidden_src.extend(hidden.iter().cloned());
            self.hidden_keys.clear();
            self.hidden_keys.extend(hidden.iter().cloned());
        }
        self.hidden_sig
    }

    pub(crate) fn sync_added(&mut self, added: &[PathBuf]) -> u64 {
        if self.added_src.as_slice() != added {
            self.added_sig = self.added_sig.wrapping_add(1);
            self.added_src.clear();
            self.added_src.extend(added.iter().cloned());
            self.added_keys.clear();
            self.added_keys
                .extend(added.iter().map(|p| store::key_of(p)));
        }
        self.added_sig
    }

    fn sync_recent(&mut self, recent: &HashMap<String, u64>) -> u64 {
        let same = self.recent_src.len() == recent.len()
            && self
                .recent_src
                .iter()
                .all(|(k, v)| recent.get(k) == Some(v));
        if !same {
            self.recent_sig = self.recent_sig.wrapping_add(1);
            self.recent_src.clear();
            self.recent_src
                .extend(recent.iter().map(|(k, v)| (k.clone(), *v)));
        }
        self.recent_sig
    }

    pub(crate) fn sync_counts(&mut self, lib: &LibraryState, settings: &Settings) -> CountsSig {
        let entries = self.sync_entries(lib.entries_gen, &lib.entries);
        let hidden = self.sync_hidden(&settings.hidden);
        let added = self.sync_added(&settings.added);
        let recent = self.sync_recent(&lib.recent);
        let sig = CountsSig {
            entries,
            recent,
            compat_gen: lib.compat_gen,
            compat_len: lib.compat.len(),
            hidden,
            added,
        };
        if self.counts_sig != Some(sig) {
            let mut all = 0usize;
            let mut recent = 0usize;
            let mut multiplayer = 0usize;
            let mut steam = 0usize;
            let mut epic = 0usize;
            let mut gog = 0usize;
            let mut xbox = 0usize;
            let mut folder = 0usize;
            let mut added_count = 0usize;
            let mut hidden_count = 0usize;
            for (i, g) in lib.entries.iter().enumerate() {
                let Some(key) = self.entry_keys.get(i).map(AsRef::as_ref) else {
                    continue;
                };
                if self.hidden_keys.contains(key) {
                    hidden_count += 1;
                    continue;
                }
                all += 1;
                if lib.recent.contains_key(key) {
                    recent += 1;
                }
                if lib
                    .compat
                    .get(key)
                    .is_some_and(CompatInfo::is_multiplayer_ready)
                {
                    multiplayer += 1;
                }
                match g.source {
                    Source::Steam => steam += 1,
                    Source::Epic => epic += 1,
                    Source::Gog => gog += 1,
                    Source::Xbox => xbox += 1,
                    Source::Folder => folder += 1,
                    Source::Added => {
                        if self.added_keys.contains(key) {
                            added_count += 1;
                        }
                    }
                }
            }
            self.categories.clear();
            for (c, n) in [
                (Category::All, all),
                (Category::Recent, recent),
                (Category::Multiplayer, multiplayer),
                (Category::Source(Source::Steam), steam),
                (Category::Source(Source::Epic), epic),
                (Category::Source(Source::Gog), gog),
                (Category::Source(Source::Xbox), xbox),
                (Category::Source(Source::Folder), folder),
                (Category::Source(Source::Added), added_count),
                (Category::Hidden, hidden_count),
            ] {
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
        let mut visible = Vec::new();
        for (i, g) in lib.entries.iter().enumerate() {
            let Some(key) = self.entry_keys.get(i).map(AsRef::as_ref) else {
                continue;
            };
            if in_category_cached(
                g,
                key,
                shown,
                &self.hidden_keys,
                &self.added_keys,
                &lib.recent,
                &lib.compat,
            ) && (needle.is_empty()
                || self
                    .entry_names_lower
                    .get(i)
                    .is_some_and(|n| n.contains(&needle))
                || key.contains(&needle))
            {
                visible.push(i);
            }
        }
        if shown == Category::Recent {
            let keys = &self.entry_keys;
            let mut keyed: Vec<_> = visible
                .iter()
                .map(|&i| {
                    let ts = keys
                        .get(i)
                        .and_then(|k| lib.recent.get(k.as_ref()).copied());
                    (std::cmp::Reverse(ts), i)
                })
                .collect();
            keyed.sort_by_key(|&(k, _)| k);
            visible.clear();
            visible.extend(keyed.into_iter().map(|(_, i)| i));
        }
        self.visible = Arc::from(visible);
        self.visible_sig = Some(sig);
        self.visible_shown = Some(shown);
        self.visible_search.clear();
        self.visible_search.push_str(&lib.search);
    }
}
