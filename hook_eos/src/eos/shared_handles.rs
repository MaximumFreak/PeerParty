//! Shared internal handle stores, attribute copy helpers, and FFI wrapper macros for
//! EOS Lobby and EOS Sessions (keeping their C ABI structs completely distinct).

use std::collections::HashMap;
use std::ffi::c_char;

use peerparty_core::{Attr, Lobby, Op, PeerId, Query, Value};

use super::abi::{self, result::*};
use super::ids::{self, text};
use super::{call, hand_out, later, owned_str};

pub(super) const MAX_INVITES: usize = 64;

pub(super) fn handle_key<T>(b: &T) -> usize {
    b as *const T as usize
}

/// Bounded queue of received invites and UI event IDs shared by Lobby and Sessions.
#[derive(Default)]
pub(super) struct InviteQueue {
    pub invites: Vec<(String, Lobby, PeerId)>,
    pub ui_events: HashMap<u64, Lobby>,
    next_invite: u64,
}

impl InviteQueue {
    pub(super) fn record(&mut self, prefix: &str, lobby: Lobby, from: PeerId) -> (String, u64) {
        self.next_invite += 1;
        let n = self.next_invite;
        let id = format!("{prefix}{n}");
        while self.invites.len() >= MAX_INVITES {
            self.invites.remove(0);
        }
        self.invites.push((id.clone(), lobby.clone(), from));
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

    pub(super) unsafe fn copy_id_by_index(
        &self,
        o: *const abi::IndexOptions,
        buf: *mut c_char,
        len: *mut i32,
    ) -> i32 {
        if o.is_null() || len.is_null() {
            return INVALID_PARAMETERS;
        }
        let i = unsafe { (*o).Index } as usize;
        let Some(id) = self.invites.get(i).map(|(id, _, _)| id.clone()) else {
            return NOT_FOUND;
        };
        let need = id.len() as i32 + 1;
        unsafe {
            if buf.is_null() || *len < need {
                *len = need;
                return LIMIT_EXCEEDED;
            }
            std::ptr::copy_nonoverlapping(id.as_ptr(), buf as *mut u8, id.len());
            *buf.add(id.len()) = 0;
            *len = need;
        }
        SUCCESS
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
    pub finds: HashMap<u64, (usize, usize, usize, M)>,
}

impl<M> Default for SearchStore<M> {
    fn default() -> Self {
        Self {
            searches: HashMap::new(),
            finds: HashMap::new(),
        }
    }
}

impl<M> SearchStore<M> {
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
        self.searches.insert(k, s);
        unsafe { *out = k };
        SUCCESS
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

    pub(super) unsafe fn set_target(&mut self, h: usize, o: *const abi::PtrOptions) -> i32 {
        let target = (!o.is_null())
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

    pub(super) unsafe fn get_result(
        &self,
        h: usize,
        o: *const abi::U32Options,
        missing: i32,
    ) -> Result<Lobby, i32> {
        if o.is_null() {
            return Err(INVALID_PARAMETERS);
        }
        let i = unsafe { (*o).Value } as usize;
        self.searches
            .get(&h)
            .filter(|s| !s.searching)
            .and_then(|s| s.results.get(i).cloned())
            .ok_or(missing)
    }

    pub(super) fn release(&mut self, h: usize) {
        self.searches.remove(&h);
        self.finds.retain(|_, (handle, _, _, _)| *handle != h);
    }
}

pub(super) unsafe fn hand_out_details(
    details: &mut HashMap<usize, Box<Lobby>>,
    lobby: Lobby,
    out: *mut usize,
) -> i32 {
    if out.is_null() {
        return INVALID_PARAMETERS;
    }
    let d = Box::new(lobby);
    let k = handle_key(&*d);
    details.insert(k, d);
    unsafe { *out = k };
    SUCCESS
}

/// Shared attribute conversion and handout helpers.
pub(super) struct AttrCopy;

impl AttrCopy {
    pub(super) unsafe fn read(data: *const abi::AttributeData, visibility: i32) -> Option<Attr> {
        if data.is_null() {
            return None;
        }
        let d = unsafe { &*data };
        let key = unsafe { text(d.Key) }.filter(|k| !k.is_empty())?;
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
            unsafe { call(cb, &info) };
        });
    }
}

macro_rules! eos_release {
    ($( $name:ident($h:ident) => $body:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "system" fn $name($h: usize) {
                    $body
                }
            }
        )*
    };
}
pub(super) use eos_release;

macro_rules! eos_count_fn {
    ($( $name:ident($h:ident, $o:ident) -> $ret:ty => $body:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "system" fn $name($h: usize, $o: usize) -> $ret {
                    $body
                }
            }
        )*
    };
}
pub(super) use eos_count_fn;

macro_rules! eos_notify_pair {
    (remove: $rm:ident; $( $name:ident => $kind:expr ),* $(,)?) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "system" fn $name(_h: usize, _o: usize, cd: usize, f: usize) -> u64 {
                    super::add_listener($kind, f, cd, None)
                }
            }
        )*
        crate::sys::ffi::ffi_fn! {
            unsafe extern "system" fn $rm(_h: usize, id: u64) {
                super::remove_listener(id);
            }
        }
    };
}
pub(super) use eos_notify_pair;

macro_rules! eos_fn {
    ($( $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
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
            unsafe { q.copy_id_by_index(std::ptr::null(), buf.as_mut_ptr(), &mut len) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { q.copy_id_by_index(&opts, buf.as_mut_ptr(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { q.copy_id_by_index(&oob, buf.as_mut_ptr(), &mut len) },
            NOT_FOUND
        );

        len = 4;
        assert_eq!(
            unsafe { q.copy_id_by_index(&opts, buf.as_mut_ptr(), &mut len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(len, id.len() as i32 + 1);

        assert_eq!(
            unsafe { q.copy_id_by_index(&opts, std::ptr::null_mut(), &mut len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(
            unsafe { q.copy_id_by_index(&opts, buf.as_mut_ptr(), &mut len) },
            SUCCESS
        );
        let got = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
        assert_eq!(got, id);
    }

    #[test]
    fn search_store_lifecycle_bounds_and_null_guards() {
        let mut store: SearchStore<()> = SearchStore::default();
        assert_eq!(
            unsafe { store.create("eos.lobby", std::ptr::null(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );

        let mut h = 0usize;
        let max_opts = abi::U32Options {
            ApiVersion: 1,
            Value: 500,
        };
        assert_eq!(
            unsafe { store.create("eos.lobby", &max_opts, &mut h) },
            SUCCESS
        );
        assert_ne!(h, 0);
        assert_eq!(store.searches[&h].query.max_results, 200);

        assert_eq!(store.set_id(999_999, Some("x".into())), INVALID_PARAMETERS);
        assert_eq!(store.set_id(h, Some("lob-42".into())), SUCCESS);
        assert_eq!(store.searches[&h].query.lobby_id.as_deref(), Some("lob-42"));

        assert_eq!(
            unsafe { store.set_target(h, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        let bad_target = abi::PtrOptions {
            ApiVersion: 1,
            Value: 0xDEAD,
        };
        assert_eq!(
            unsafe { store.set_target(h, &bad_target) },
            INVALID_PARAMETERS
        );
        let peer = PeerId([0x23; 16]);
        let ok_target = abi::PtrOptions {
            ApiVersion: 1,
            Value: ids::puid(peer),
        };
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
            unsafe { store.get_result(h, std::ptr::null(), NOT_FOUND) },
            Err(INVALID_PARAMETERS)
        );
        assert_eq!(
            unsafe { store.get_result(h, &idx0, NOT_FOUND) },
            Err(NOT_FOUND)
        );

        if let Some(entry) = store.searches.get_mut(&h) {
            entry.searching = false;
        }
        assert_eq!(store.count(h), 1);
        assert_eq!(
            unsafe { store.get_result(h, &idx0, NOT_FOUND) }.map(|l| l.id),
            Ok("found-1".into())
        );
        let idx1 = abi::U32Options {
            ApiVersion: 1,
            Value: 1,
        };
        assert_eq!(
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
        assert!(unsafe { AttrCopy::read(std::ptr::null(), abi::VISIBILITY_PUBLIC) }.is_none());

        let empty_key = abi::AttributeData {
            ApiVersion: 1,
            Key: c"".as_ptr(),
            Value: abi::AttrValue { AsInt64: 1 },
            ValueType: abi::ATTR_INT64,
        };
        assert!(unsafe { AttrCopy::read(&empty_key, abi::VISIBILITY_PUBLIC) }.is_none());

        let bad_type = abi::AttributeData {
            ApiVersion: 1,
            Key: c"k".as_ptr(),
            Value: abi::AttrValue { AsInt64: 1 },
            ValueType: 99,
        };
        assert!(unsafe { AttrCopy::read(&bad_type, abi::VISIBILITY_PUBLIC) }.is_none());

        let null_str = abi::AttributeData {
            ApiVersion: 1,
            Key: c"empty_str".as_ptr(),
            Value: abi::AttrValue {
                AsUtf8: std::ptr::null(),
            },
            ValueType: abi::ATTR_STRING,
        };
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
            let attr = unsafe { &*(ptr as *const abi::Attribute) };
            assert_eq!(attr.Visibility, vis);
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
    fn hand_out_details_rejects_null_and_stores_valid_handle() {
        let mut details = HashMap::new();
        assert_eq!(
            unsafe {
                hand_out_details(&mut details, Lobby::new("eos.lobby"), std::ptr::null_mut())
            },
            INVALID_PARAMETERS
        );
        assert!(details.is_empty());

        let mut out = 0usize;
        let mut l = Lobby::new("eos.lobby");
        l.id = "det-1".into();
        assert_eq!(
            unsafe { hand_out_details(&mut details, l, &mut out) },
            SUCCESS
        );
        assert_ne!(out, 0);
        assert_eq!(details[&out].id, "det-1");
    }
}
