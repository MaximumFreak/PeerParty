//! Cached normalized keys/names, hidden/added sets, category counts, and visible indices.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use super::LibraryState;
use crate::backend::{CompatInfo, GameEntry as Game, GameSource as Source};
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

pub(super) fn entries_sig(rev: u64, entries: &[Game]) -> EntriesSig {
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
                let Some(key) = self.entry_keys.get(i).map(AsRef::as_ref) else {
                    continue;
                };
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
                self.visible.push(i);
            }
        }
        if shown == Category::Recent {
            let keys = &self.entry_keys;
            let mut keyed: Vec<_> = self
                .visible
                .iter()
                .map(|&i| {
                    let ts = keys
                        .get(i)
                        .and_then(|k| lib.recent.get(k.as_ref()).copied());
                    (std::cmp::Reverse(ts), i)
                })
                .collect();
            keyed.sort_by_key(|&(k, _)| k);
            self.visible.clear();
            self.visible.extend(keyed.into_iter().map(|(_, i)| i));
        }
        self.visible_sig = Some(sig);
        self.visible_shown = Some(shown);
        self.visible_search.clear();
        self.visible_search.push_str(&lib.search);
    }
}
