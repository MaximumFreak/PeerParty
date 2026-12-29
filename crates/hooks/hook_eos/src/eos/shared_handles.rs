//! Shared internal handle stores, attribute copy helpers, and FFI wrapper macros for
//! EOS Lobby and EOS Sessions (keeping their C ABI structs completely distinct).

use std::collections::{HashMap, VecDeque};
use std::ffi::c_char;

use peerparty_core::{Attr, Filter, Lobby, Op, PeerId, Query, Value};

use super::abi::{self, result::*};
use super::ids::{self, text};
use super::{call, hand_out, later, owned_str};

pub(super) const MAX_INVITES: usize = 64;
pub(super) const MAX_EOS_HANDLES: usize = 256;
pub(super) const MAX_SEARCHES: usize = 64;
pub(super) const MAX_FINDS: usize = 64;

pub(super) fn filter_matches(f: &Filter, key: &str, op: Op, min_members_key: &str) -> bool {
    match f {
        Filter::Attr {
            key: k, op: fop, ..
        } => k.eq_ignore_ascii_case(key) && *fop == op,
        Filter::Bucket { op: fop, .. } => key.eq_ignore_ascii_case("bucket") && *fop == op,
        Filter::MinMembers(_) => key.eq_ignore_ascii_case(min_members_key),
        Filter::MinSlots(_) => key.eq_ignore_ascii_case("minslotsavailable"),
    }
}

pub(super) fn handle_key<T>(b: &T) -> usize {
    b as *const T as usize
}

/// Bounded queue of received invites and UI event IDs shared by Lobby and Sessions.
#[derive(Default)]
pub(super) struct InviteQueue {
    pub invites: VecDeque<(String, Lobby, PeerId)>,
    pub ui_events: HashMap<u64, Lobby>,
    next_invite: u64,
}

impl InviteQueue {
    pub(super) fn record(&mut self, prefix: &str, lobby: Lobby, from: PeerId) -> (String, u64) {
        self.next_invite += 1;
        let n = self.next_invite;
        let id = format!("{prefix}{n}");
        while self.invites.len() >= MAX_INVITES {
            self.invites.pop_front();
        }
        self.invites.push_back((id.clone(), lobby.clone(), from));
        while self.ui_events.len() >= MAX_INVITES {
            let Some(&oldest) = self.ui_events.keys().min() else {
                break;
            };
            self.ui_events.remove(&oldest);
        }
        self.ui_events.insert(n, lobby);
        (id, n)
    }

    pub(super) fn reject(&mut self, id: &str) -> i32 {
        let before = self.invites.len();
        self.invites.retain(|(i, _, _)| *i != id);
        if self.invites.len() < before {
            SUCCESS
        } else {
            NOT_FOUND
        }
    }

    pub(super) fn count(&self) -> u32 {
        self.invites.len() as u32
    }

    pub(super) fn by_invite_id(&self, id: &str) -> Option<Lobby> {
        self.invites
            .iter()
            .find(|(i, _, _)| *i == id)
            .map(|(_, l, _)| l.clone())
    }

    pub(super) fn by_ui_event(&self, ev: u64) -> Option<Lobby> {
        self.ui_events.get(&ev).cloned()
    }

    /// Copies the invite id at `o.Index` into `buf` (or reports the required size in `*len`).
    ///
    /// # Safety
    /// If non-null, `o` must be readable, `len` must be readable and writable, and when `buf` is
    /// non-null with `*len` sufficient for the id plus NUL terminator, `buf` must be writable.
    pub(super) unsafe fn copy_id_by_index(
        &self,
        o: *const abi::IndexOptions,
        buf: *mut c_char,
        len: *mut i32,
    ) -> i32 {
        if o.is_null() || len.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null and points to caller-provided `IndexOptions`.
        let i = unsafe { (*o).Index } as usize;
        let Some((id, _, _)) = self.invites.get(i) else {
            return NOT_FOUND;
        };
        // SAFETY: `len` was checked non-null and caller guarantees `buf` holds at least `need`
        // writable bytes when non-null and `*len >= need`.
        unsafe { super::ids::copy_cstr_i32(id, buf, len) }
    }
}

/// One in-flight or completed EOS search handle.
pub(super) struct SearchEntry {
    pub query: Query,
    pub results: Vec<Lobby>,
    pub searching: bool,
}

/// Store for active search handles and pending LAN find callbacks.
pub(super) struct SearchStore<M> {
    pub searches: HashMap<usize, Box<SearchEntry>>,
    pub search_order: VecDeque<usize>,
    pub finds: HashMap<u64, (usize, usize, usize, M)>,
    pub find_order: VecDeque<u64>,
}

impl<M> Default for SearchStore<M> {
    fn default() -> Self {
        Self {
            searches: HashMap::new(),
            search_order: VecDeque::new(),
            finds: HashMap::new(),
            find_order: VecDeque::new(),
        }
    }
}

impl<M> SearchStore<M> {
    /// Creates a new search handle in `ns` and writes its handle to `*out`.
    ///
    /// # Safety
    /// If non-null, `o` must point to readable `U32Options` and `out` must be writable.
    pub(super) unsafe fn create(
        &mut self,
        ns: &str,
        o: *const abi::U32Options,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        let mut query = Query::new(ns);
        if !o.is_null() {
            // SAFETY: `o` was checked non-null and points to caller-provided `U32Options`.
            let max = unsafe { (*o).Value };
            if max > 0 {
                query.max_results = max.min(200);
            }
        }
        let s = Box::new(SearchEntry {
            query,
            results: Vec::new(),
            searching: false,
        });
        let k = handle_key(&*s);
        crate::util::baas::bounded_fifo_insert(
            &mut self.searches,
            &mut self.search_order,
            k,
            s,
            MAX_SEARCHES,
            false,
        );
        // SAFETY: `out` was checked non-null and caller guarantees it is writable.
        unsafe { *out = k };
        SUCCESS
    }

    pub(super) fn record_find(
        &mut self,
        search: u64,
        entry: (usize, usize, usize, M),
    ) -> Option<(usize, usize, usize, M)> {
        let mut evicted = None;
        if !self.finds.contains_key(&search) {
            while self.finds.len() >= MAX_FINDS {
                let Some(oldest) = self.find_order.pop_front() else {
                    break;
                };
                if let Some(old) = self.finds.remove(&oldest) {
                    if let Some(s) = self.searches.get_mut(&old.0) {
                        s.searching = false;
                    }
                    evicted = Some(old);
                    break;
                }
            }
            self.find_order.push_back(search);
        }
        self.finds.insert(search, entry);
        evicted
    }

    pub(super) fn with_mut(&mut self, h: usize, f: impl FnOnce(&mut SearchEntry) -> i32) -> i32 {
        match self.searches.get_mut(&h) {
            Some(s) => f(s),
            None => INVALID_PARAMETERS,
        }
    }

    pub(super) fn set_id(&mut self, h: usize, id: Option<String>) -> i32 {
        self.with_mut(h, |s| {
            s.query.lobby_id = id;
            SUCCESS
        })
    }

    /// Sets the target member filter on search handle `h`.
    ///
    /// # Safety
    /// If non-null, `o` must point to readable `PtrOptions`.
    pub(super) unsafe fn set_target(&mut self, h: usize, o: *const abi::PtrOptions) -> i32 {
        let target = (!o.is_null())
            // SAFETY: `o` was checked non-null and points to caller-provided `PtrOptions`.
            .then(|| ids::peer_of_puid(unsafe { (*o).Value }))
            .flatten();
        if target.is_none() {
            return INVALID_PARAMETERS;
        }
        self.with_mut(h, |s| {
            s.query.member = target;
            SUCCESS
        })
    }

    pub(super) fn count(&self, h: usize) -> u32 {
        self.searches
            .get(&h)
            .filter(|s| !s.searching)
            .map_or(0, |s| s.results.len() as u32)
    }

    /// Returns a cloned search result at `o.Value`, or `missing` if unavailable.
    ///
    /// # Safety
    /// If non-null, `o` must point to readable `U32Options`.
    pub(super) unsafe fn get_result(
        &self,
        h: usize,
        o: *const abi::U32Options,
        missing: i32,
    ) -> Result<Lobby, i32> {
        if o.is_null() {
            return Err(INVALID_PARAMETERS);
        }
        // SAFETY: `o` was checked non-null and points to caller-provided `U32Options`.
        let i = unsafe { (*o).Value } as usize;
        self.searches
            .get(&h)
            .filter(|s| !s.searching)
            .and_then(|s| s.results.get(i).cloned())
            .ok_or(missing)
    }

    pub(super) fn set_filter(
        &mut self,
        h: usize,
        filter_key: &str,
        op: Op,
        filter: Filter,
        min_members_key: &str,
    ) -> i32 {
        const MAX_SEARCH_FILTERS: usize = 64;
        self.with_mut(h, |s| {
            s.query
                .filters
                .retain(|f| !filter_matches(f, filter_key, op, min_members_key));
            if s.query.filters.len() >= MAX_SEARCH_FILTERS {
                return LIMIT_EXCEEDED;
            }
            s.query.filters.push(filter);
            SUCCESS
        })
    }

    pub(super) fn remove_parameter(
        &mut self,
        h: usize,
        key: &str,
        op: Op,
        min_members_key: &str,
    ) -> i32 {
        self.with_mut(h, |s| {
            let before = s.query.filters.len();
            s.query
                .filters
                .retain(|f| !filter_matches(f, key, op, min_members_key));
            if s.query.filters.len() == before {
                NOT_FOUND
            } else {
                SUCCESS
            }
        })
    }

    pub(super) fn release(&mut self, h: usize) {
        if self.searches.remove(&h).is_some() {
            self.search_order.retain(|&x| x != h);
        }
        self.finds.retain(|_, (handle, _, _, _)| *handle != h);
        self.find_order.retain(|id| self.finds.contains_key(id));
    }
}

/// Inserts a boxed `Lobby` details handle into `details`, refusing to evict live handles
/// when `details.len() >= MAX_EOS_HANDLES` (returning `LIMIT_EXCEEDED` and setting `*out = 0`).
///
/// # Safety
/// If non-null, `out` must be writable.
pub(super) unsafe fn hand_out_details_fifo(
    details: &mut HashMap<usize, Box<Lobby>>,
    order: &mut VecDeque<usize>,
    lobby: Lobby,
    out: *mut usize,
) -> i32 {
    if out.is_null() {
        return INVALID_PARAMETERS;
    }
    if details.len() >= MAX_EOS_HANDLES {
        // SAFETY: `out` was checked non-null and caller guarantees it is writable.
        unsafe { *out = 0 };
        crate::log::throttled("eos.details_full", 1, |n| {
            crate::log!(
                "eos-lan details handle table full ({MAX_EOS_HANDLES}), refusing eviction to avoid UAF n={n}"
            );
        });
        return LIMIT_EXCEEDED;
    }
    let d = Box::new(lobby);
    let k = handle_key(&*d);
    if details.insert(k, d).is_none() {
        order.push_back(k);
    }
    // SAFETY: `out` was checked non-null and caller guarantees it is writable.
    unsafe { *out = k };
    SUCCESS
}

/// Evicts the oldest live entry from `map` using `order` when inserting a new `key` would exceed `max`.
pub(super) fn fifo_evict_if_full<K: Eq + std::hash::Hash, V>(
    map: &mut HashMap<K, V>,
    order: &mut VecDeque<K>,
    key: &K,
    max: usize,
) -> Option<K> {
    if map.len() >= max && !map.contains_key(key) {
        while let Some(oldest) = order.pop_front() {
            if map.remove(&oldest).is_some() {
                return Some(oldest);
            }
        }
    }
    None
}

/// Inserts `key` into `set` with FIFO eviction tracked by `order` when `set.len() >= max`.
pub(super) fn fifo_insert_set<K: Eq + std::hash::Hash + Clone>(
    set: &mut std::collections::HashSet<K>,
    order: &mut VecDeque<K>,
    key: K,
    max: usize,
) {
    if set.len() >= max && !set.contains(&key) {
        while let Some(oldest) = order.pop_front() {
            if set.remove(&oldest) {
                break;
            }
        }
    }
    if set.insert(key.clone()) {
        order.push_back(key);
    }
}

/// Shared attribute conversion and handout helpers.
pub(super) struct AttrCopy;

impl AttrCopy {
    /// Reads an EOS `AttributeData` pointer into an internal `Attr`.
    ///
    /// # Safety
    /// If non-null, `data` must point to a readable `abi::AttributeData` struct with a readable
    /// `Key` and (for string values) `AsUtf8` C string pointer.
    pub(super) unsafe fn read(data: *const abi::AttributeData, visibility: i32) -> Option<Attr> {
        if data.is_null() {
            return None;
        }
        // SAFETY: `data` was checked non-null and caller guarantees it is readable.
        let d = unsafe { &*data };
        // SAFETY: Caller guarantees `d.Key` is null or a readable C string.
        let key = unsafe { text(d.Key) }.filter(|k| !k.is_empty())?;
        // SAFETY: `ValueType` selects the active field of the `AttrValue` union; string pointers
        // are read via `text`.
        let value = unsafe {
            match d.ValueType {
                abi::ATTR_BOOL => Value::Bool(d.Value.AsBool != 0),
                abi::ATTR_INT64 => Value::Int(d.Value.AsInt64),
                abi::ATTR_DOUBLE => Value::Double(d.Value.AsDouble),
                abi::ATTR_STRING => Value::Str(text(d.Value.AsUtf8).unwrap_or_default()),
                _ => return None,
            }
        };
        Some(Attr {
            key,
            value,
            public: visibility == abi::VISIBILITY_PUBLIC,
        })
    }

    pub(super) fn hand_out(a: &Attr, visibility: i32) -> usize {
        let mut keep = Vec::new();
        let key = owned_str(&mut keep, &a.key);
        let (value, ty) = match &a.value {
            Value::Bool(b) => (abi::AttrValue { AsBool: *b as i32 }, abi::ATTR_BOOL),
            Value::Int(i) => (abi::AttrValue { AsInt64: *i }, abi::ATTR_INT64),
            Value::Double(d) => (abi::AttrValue { AsDouble: *d }, abi::ATTR_DOUBLE),
            Value::Str(s) => (
                abi::AttrValue {
                    AsUtf8: owned_str(&mut keep, s),
                },
                abi::ATTR_STRING,
            ),
        };
        struct Both {
            attr: abi::Attribute,
            data: abi::AttributeData,
        }
        let both = hand_out(
            Both {
                attr: abi::Attribute {
                    ApiVersion: abi::LOBBY_ATTRIBUTE_API,
                    Data: std::ptr::null_mut(),
                    Visibility: visibility,
                },
                data: abi::AttributeData {
                    ApiVersion: abi::LOBBY_ATTRIBUTEDATA_API,
                    Key: key,
                    Value: value,
                    ValueType: ty,
                },
            },
            keep,
        ) as *mut Both;
        if both.is_null() {
            return 0;
        }
        // SAFETY: `both` is the freshly heap-allocated `Both` registered in `STATE.owned`.
        unsafe {
            (*both).attr.Data = &mut (*both).data;
            &(*both).attr as *const abi::Attribute as usize
        }
    }

    pub(super) fn op(code: i32) -> Op {
        match code {
            1 => Op::Ne,
            2 => Op::Gt,
            3 => Op::Ge,
            4 => Op::Lt,
            5 => Op::Le,
            6 => Op::Distance,
            7 | 9 => Op::AnyOf,
            8 | 10 => Op::NotAnyOf,
            11 => Op::Contains,
            _ => Op::Eq,
        }
    }
}

/// Shared completion helpers for notification/query callbacks.
pub(super) struct NotifyRegistry;

impl NotifyRegistry {
    pub(super) fn complete_local_user(cb: usize, cd: usize, local: usize) {
        later(move || {
            let info = abi::CompletionId {
                ResultCode: SUCCESS,
                ClientData: cd,
                Id: local,
            };
            // SAFETY: `cb` is the game's EOS completion callback for `CompletionId`.
            unsafe { call(cb, &info) };
        });
    }
}

macro_rules! eos_release {
    ($( $vis:vis $name:ident($h:ident) => $body:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                $vis unsafe extern "system" fn $name($h: usize) {
                    $body
                }
            }
        )*
    };
}
pub(super) use eos_release;

macro_rules! eos_count_fn {
    ($( $vis:vis $name:ident($h:ident, $o:ident) -> $ret:ty => $body:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                $vis unsafe extern "system" fn $name($h: usize, $o: usize) -> $ret {
                    $body
                }
            }
        )*
    };
}
pub(super) use eos_count_fn;

macro_rules! eos_notify_pair {
    (remove: $rm_vis:vis $rm:ident; $( $vis:vis $name:ident => $kind:expr ),* $(,)?) => {
        $(
            crate::sys::ffi::ffi_fn! {
                $vis unsafe extern "system" fn $name(_h: usize, _o: usize, cd: usize, f: usize) -> u64 {
                    crate::eos::add_listener($kind, f, cd, None)
                }
            }
        )*
        crate::sys::ffi::ffi_fn! {
            $rm_vis unsafe extern "system" fn $rm(_h: usize, id: u64) {
                crate::eos::remove_listener(id);
            }
        }
    };
}
pub(super) use eos_notify_pair;

macro_rules! eos_fn {
    ($( $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                $vis unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
                    $body
                }
            }
        )*
    };
}
pub(super) use eos_fn;

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn invite_queue_records_looks_up_rejects_and_evicts() {
        let mut q = InviteQueue::default();
        let from = PeerId([0x21; 16]);
        let mut l1 = Lobby::new("eos.lobby");
        l1.id = "lob-1".into();
        let (id1, ev1) = q.record("inv-", l1.clone(), from);
        assert_eq!(id1, "inv-1");
        assert_eq!(ev1, 1);
        assert_eq!(q.count(), 1);
        assert_eq!(q.by_invite_id(&id1).map(|l| l.id), Some("lob-1".into()));
        assert_eq!(q.by_ui_event(ev1).map(|l| l.id), Some("lob-1".into()));
        assert!(q.by_invite_id("missing").is_none());
        assert!(q.by_ui_event(999).is_none());

        assert_eq!(q.reject(&id1), SUCCESS);
        assert_eq!(q.count(), 0);
        assert_eq!(q.reject(&id1), NOT_FOUND);

        for i in 0..(MAX_INVITES + 10) {
            let mut l = Lobby::new("eos.lobby");
            l.id = format!("lob-{i}");
            q.record("inv-", l, from);
        }
        assert_eq!(q.invites.len(), MAX_INVITES);
        assert_eq!(q.ui_events.len(), MAX_INVITES);
        assert_eq!(q.count(), MAX_INVITES as u32);
        let expected_last = format!("lob-{}", MAX_INVITES + 9);
        assert_eq!(
            q.invites.front().map(|(_, l, _)| l.id.as_str()),
            Some("lob-10")
        );
        assert_eq!(
            q.invites.back().map(|(_, l, _)| l.id.as_str()),
            Some(expected_last.as_str())
        );
    }

    #[test]
    fn invite_queue_copy_id_by_index_checks_nulls_and_buffer_sizes() {
        let mut q = InviteQueue::default();
        let from = PeerId([0x22; 16]);
        let (id, _) = q.record("peerparty-invite-", Lobby::new("eos.lobby"), from);
        let opts = abi::IndexOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            Index: 0,
        };
        let oob = abi::IndexOptions {
            ApiVersion: 1,
            LocalUserId: 0,
            Index: 5,
        };
        let mut buf = [0 as c_char; 64];
        let mut len = 64;

        assert_eq!(
            // SAFETY: Null options pointer is checked before dereferencing.
            unsafe { q.copy_id_by_index(std::ptr::null(), buf.as_mut_ptr(), &mut len) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            // SAFETY: Null length pointer is checked before dereferencing.
            unsafe { q.copy_id_by_index(&opts, buf.as_mut_ptr(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            // SAFETY: `opts` is valid and `len` is a mutable stack local.
            unsafe { q.copy_id_by_index(&oob, buf.as_mut_ptr(), &mut len) },
            NOT_FOUND
        );

        len = 4;
        assert_eq!(
            // SAFETY: `opts`, `buf`, and `len` are valid stack locals.
            unsafe { q.copy_id_by_index(&opts, buf.as_mut_ptr(), &mut len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(len, id.len() as i32 + 1);

        assert_eq!(
            // SAFETY: Null buffer is handled safely and `len` is a valid mutable stack local.
            unsafe { q.copy_id_by_index(&opts, std::ptr::null_mut(), &mut len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(
            // SAFETY: `buf` has 64 writable bytes and `len` holds the required length.
            unsafe { q.copy_id_by_index(&opts, buf.as_mut_ptr(), &mut len) },
            SUCCESS
        );
        // SAFETY: `copy_id_by_index` succeeded and wrote a NUL-terminated string into `buf`.
        let got = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
        assert_eq!(got, id);
    }

    #[test]
    fn search_store_lifecycle_bounds_and_null_guards() {
        let mut store: SearchStore<()> = SearchStore::default();
        assert_eq!(
            // SAFETY: Null `out` pointer returns `INVALID_PARAMETERS` without writing.
            unsafe { store.create("eos.lobby", std::ptr::null(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );

        let mut h = 0usize;
        let max_opts = abi::U32Options {
            ApiVersion: 1,
            Value: 500,
        };
        assert_eq!(
            // SAFETY: `max_opts` and `h` are valid stack locals.
            unsafe { store.create("eos.lobby", &max_opts, &mut h) },
            SUCCESS
        );
        assert_ne!(h, 0);
        assert_eq!(store.searches[&h].query.max_results, 200);

        assert_eq!(store.set_id(999_999, Some("x".into())), INVALID_PARAMETERS);
        assert_eq!(store.set_id(h, Some("lob-42".into())), SUCCESS);
        assert_eq!(store.searches[&h].query.lobby_id.as_deref(), Some("lob-42"));

        assert_eq!(
            // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
            unsafe { store.set_target(h, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        let bad_target = abi::PtrOptions {
            ApiVersion: 1,
            Value: 0xDEAD,
        };
        assert_eq!(
            // SAFETY: `bad_target` is a valid stack `PtrOptions`.
            unsafe { store.set_target(h, &bad_target) },
            INVALID_PARAMETERS
        );
        let peer = PeerId([0x23; 16]);
        let ok_target = abi::PtrOptions {
            ApiVersion: 1,
            Value: ids::puid(peer),
        };
        // SAFETY: `ok_target` is a valid stack `PtrOptions`.
        assert_eq!(unsafe { store.set_target(h, &ok_target) }, SUCCESS);
        assert_eq!(store.searches[&h].query.member, Some(peer));

        let mut found = Lobby::new("eos.lobby");
        found.id = "found-1".into();
        if let Some(entry) = store.searches.get_mut(&h) {
            entry.results.push(found);
            entry.searching = true;
        }
        assert_eq!(store.count(h), 0, "hidden while searching");
        let idx0 = abi::U32Options {
            ApiVersion: 1,
            Value: 0,
        };
        assert_eq!(
            // SAFETY: Null options pointer returns `Err(INVALID_PARAMETERS)`.
            unsafe { store.get_result(h, std::ptr::null(), NOT_FOUND) },
            Err(INVALID_PARAMETERS)
        );
        assert_eq!(
            // SAFETY: `idx0` is a valid stack `U32Options`.
            unsafe { store.get_result(h, &idx0, NOT_FOUND) },
            Err(NOT_FOUND)
        );

        if let Some(entry) = store.searches.get_mut(&h) {
            entry.searching = false;
        }
        assert_eq!(store.count(h), 1);
        assert_eq!(
            // SAFETY: `idx0` is a valid stack `U32Options`.
            unsafe { store.get_result(h, &idx0, NOT_FOUND) }.map(|l| l.id),
            Ok("found-1".into())
        );
        let idx1 = abi::U32Options {
            ApiVersion: 1,
            Value: 1,
        };
        assert_eq!(
            // SAFETY: `idx1` is a valid stack `U32Options`.
            unsafe { store.get_result(h, &idx1, NOT_FOUND) },
            Err(NOT_FOUND)
        );

        store.finds.insert(77, (h, 1, 2, ()));
        store.release(h);
        assert!(!store.searches.contains_key(&h));
        assert!(!store.finds.contains_key(&77));
    }

    #[test]
    fn attr_copy_reads_all_types_rejects_invalid_and_round_trips_hand_out() {
        // SAFETY: Null pointer returns `None` immediately.
        assert!(unsafe { AttrCopy::read(std::ptr::null(), abi::VISIBILITY_PUBLIC) }.is_none());

        let empty_key = abi::AttributeData {
            ApiVersion: 1,
            Key: c"".as_ptr(),
            Value: abi::AttrValue { AsInt64: 1 },
            ValueType: abi::ATTR_INT64,
        };
        // SAFETY: `empty_key` is a valid stack `AttributeData` with a literal C string key.
        assert!(unsafe { AttrCopy::read(&empty_key, abi::VISIBILITY_PUBLIC) }.is_none());

        let bad_type = abi::AttributeData {
            ApiVersion: 1,
            Key: c"k".as_ptr(),
            Value: abi::AttrValue { AsInt64: 1 },
            ValueType: 99,
        };
        // SAFETY: `bad_type` is a valid stack `AttributeData` with a literal C string key.
        assert!(unsafe { AttrCopy::read(&bad_type, abi::VISIBILITY_PUBLIC) }.is_none());

        let null_str = abi::AttributeData {
            ApiVersion: 1,
            Key: c"empty_str".as_ptr(),
            Value: abi::AttrValue {
                AsUtf8: std::ptr::null(),
            },
            ValueType: abi::ATTR_STRING,
        };
        // SAFETY: `null_str` is a valid stack `AttributeData`; null `AsUtf8` is handled safely.
        let parsed = unsafe { AttrCopy::read(&null_str, 1) }.unwrap();
        assert_eq!(parsed.key, "empty_str");
        assert_eq!(parsed.value, Value::Str(String::new()));
        assert!(!parsed.public);

        let samples = [
            Attr {
                key: "flag".into(),
                value: Value::Bool(true),
                public: true,
            },
            Attr {
                key: "count".into(),
                value: Value::Int(-42),
                public: false,
            },
            Attr {
                key: "ratio".into(),
                value: Value::Double(3.25),
                public: true,
            },
            Attr {
                key: "mode".into(),
                value: Value::Str("coop".into()),
                public: true,
            },
        ];
        for sample in &samples {
            let vis = if sample.public {
                abi::VISIBILITY_PUBLIC
            } else {
                1
            };
            let ptr = AttrCopy::hand_out(sample, vis);
            // SAFETY: `ptr` was returned by `AttrCopy::hand_out` and remains alive until `release`.
            let attr = unsafe { &*(ptr as *const abi::Attribute) };
            assert_eq!(attr.Visibility, vis);
            // SAFETY: `attr.Data` points to the owned `AttributeData` paired with `attr`.
            let back = unsafe { AttrCopy::read(attr.Data, attr.Visibility) }.unwrap();
            assert_eq!(back.key, sample.key);
            assert_eq!(back.value, sample.value);
            assert_eq!(back.public, sample.public);
            super::super::release(ptr);
        }
    }

    #[test]
    fn attr_copy_op_maps_all_comparison_codes() {
        assert_eq!(AttrCopy::op(0), Op::Eq);
        assert_eq!(AttrCopy::op(1), Op::Ne);
        assert_eq!(AttrCopy::op(2), Op::Gt);
        assert_eq!(AttrCopy::op(3), Op::Ge);
        assert_eq!(AttrCopy::op(4), Op::Lt);
        assert_eq!(AttrCopy::op(5), Op::Le);
        assert_eq!(AttrCopy::op(6), Op::Distance);
        assert_eq!(AttrCopy::op(7), Op::AnyOf);
        assert_eq!(AttrCopy::op(8), Op::NotAnyOf);
        assert_eq!(AttrCopy::op(9), Op::AnyOf);
        assert_eq!(AttrCopy::op(10), Op::NotAnyOf);
        assert_eq!(AttrCopy::op(11), Op::Contains);
        assert_eq!(AttrCopy::op(99), Op::Eq);
        assert_eq!(AttrCopy::op(-1), Op::Eq);
    }

    #[test]
    fn hand_out_details_fifo_rejects_null_and_stores_valid_handle() {
        let mut details = HashMap::new();
        let mut order = VecDeque::new();
        assert_eq!(
            // SAFETY: Null `out` pointer returns `INVALID_PARAMETERS` without writing.
            unsafe {
                hand_out_details_fifo(
                    &mut details,
                    &mut order,
                    Lobby::new("eos.lobby"),
                    std::ptr::null_mut(),
                )
            },
            INVALID_PARAMETERS
        );
        assert!(details.is_empty());
        assert!(order.is_empty());

        let mut out = 0usize;
        let mut l = Lobby::new("eos.lobby");
        l.id = "det-1".into();
        assert_eq!(
            // SAFETY: `out` is a valid mutable stack local.
            unsafe { hand_out_details_fifo(&mut details, &mut order, l, &mut out) },
            SUCCESS
        );
        assert_ne!(out, 0);
        assert_eq!(details[&out].id, "det-1");
        assert_eq!(order.len(), 1);
    }

    #[test]
    fn hand_out_details_fifo_refuses_eviction_when_full_until_released() {
        let mut details = HashMap::new();
        let mut order = VecDeque::new();
        let mut first = 0usize;
        for i in 0..MAX_EOS_HANDLES {
            let mut out = 0usize;
            let mut l = Lobby::new("eos.lobby");
            l.id = format!("det-{i}");
            assert_eq!(
                // SAFETY: `out` is a valid mutable stack local.
                unsafe { hand_out_details_fifo(&mut details, &mut order, l, &mut out) },
                SUCCESS
            );
            assert_ne!(out, 0);
            if i == 0 {
                first = out;
            }
        }
        let mut overflow = usize::MAX;
        let mut extra = Lobby::new("eos.lobby");
        extra.id = "det-overflow".into();
        assert_eq!(
            // SAFETY: `overflow` is a valid mutable stack local.
            unsafe { hand_out_details_fifo(&mut details, &mut order, extra, &mut overflow) },
            LIMIT_EXCEEDED
        );
        assert_eq!(overflow, 0);
        assert!(details.contains_key(&first), "oldest live handle must stay");

        details.remove(&first);
        order.retain(|&x| x != first);
        let mut replacement = 0usize;
        let mut l = Lobby::new("eos.lobby");
        l.id = "det-replacement".into();
        assert_eq!(
            // SAFETY: `replacement` is a valid mutable stack local.
            unsafe { hand_out_details_fifo(&mut details, &mut order, l, &mut replacement) },
            SUCCESS
        );
        assert_ne!(replacement, 0);
    }
}
