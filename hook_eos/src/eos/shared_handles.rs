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
            let Some(&oldest) = self.ui_events.keys().min() else { break };
            self.ui_events.remove(&oldest);
        }
        self.ui_events.insert(n, lobby);
        (id, n)
    }

    pub(super) fn reject(&mut self, id: &str) -> i32 {
        let before = self.invites.len();
        self.invites.retain(|(i, _, _)| *i != id);
        if self.invites.len() < before { SUCCESS } else { NOT_FOUND }
    }

    pub(super) fn count(&self) -> u32 {
        self.invites.len() as u32
    }

    pub(super) fn by_invite_id(&self, id: &str) -> Option<Lobby> {
        self.invites.iter().find(|(i, _, _)| *i == id).map(|(_, l, _)| l.clone())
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
    pub(super) unsafe fn create(&mut self, ns: &str, o: *const abi::U32Options, out: *mut usize) -> i32 {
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
