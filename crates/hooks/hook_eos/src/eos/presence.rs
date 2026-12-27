//! EOS Presence on the LAN: each copy's status, rich text, data records and join info
//! travel in its LAN presence (keys "PeerParty:eos:..."; Steam's rich presence shares
//! the same presence and never sees these). Presence is about Epic accounts, so ids
//! here are EpicAccountIds.
//!
//! A LAN invite carrying our join info reaches a game that listens for
//! `JoinGameAccepted` as that callback, the way a friend's "Join game" from the Epic
//! overlay would (see net.rs and invite.rs for which SDK takes an invite).

use peerparty_core::sync::traced::Mutex;
use std::collections::BTreeMap;
use std::ffi::c_char;
use std::sync::LazyLock;

use peerparty_core::{Event, Lan, PeerId};

use super::abi::result::*;
use super::ids::{self, text};
use super::{
    Kind, call, for_each_listener, hand_out, has_listeners, lan, later, owned_str, release, trace,
};

const PREFIX: &str = "peerparty:eos:";
const KEY_STATUS: &str = "peerparty:eos:status";
const KEY_RICH: &str = "peerparty:eos:richtext";
const KEY_JOIN: &str = "peerparty:eos:joininfo";
const DATA: &str = "peerparty:eos:data:";

// EOS_Presence_EStatus
const ONLINE: i32 = 1;

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct UsersOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    TargetUserId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct QueryInfo {
    ResultCode: i32,
    ClientData: usize,
    LocalUserId: usize,
    TargetUserId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct SetPresenceOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    Modification: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct SetPresenceInfo {
    ResultCode: i32,
    ClientData: usize,
    LocalUserId: usize,
    RichPresenceResultCode: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct DataRecord {
    ApiVersion: i32,
    Key: *const c_char,
    Value: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct RecordsOptions {
    ApiVersion: i32,
    RecordsCount: i32,
    Records: *const DataRecord,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct Info {
    ApiVersion: i32,
    Status: i32,
    UserId: usize,
    ProductId: *const c_char,
    ProductVersion: *const c_char,
    Platform: *const c_char,
    RichText: *const c_char,
    RecordsCount: i32,
    Records: *const DataRecord,
    ProductName: *const c_char,
    IntegratedPlatform: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct ChangedInfo {
    ClientData: usize,
    LocalUserId: usize,
    PresenceUserId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct JoinGameAcceptedInfo {
    ClientData: usize,
    JoinInfo: *const c_char,
    LocalUserId: usize,
    TargetUserId: usize,
    UiEventId: u64,
}

/// Our presence: what the game last set.
#[derive(Clone, Default)]
struct Mine {
    status: Option<i32>,
    rich: Option<String>,
    data: BTreeMap<String, String>,
    join: Option<String>,
}

/// Process-global EOS presence snapshot and pending modification handles.
///
/// # Lock ordering
/// `mine` and `edits` are leaf locks, never held simultaneously (`create_modification`
/// clones `mine` and releases it before inserting into `edits`; `set_presence` clones from
/// `edits` and releases it before updating `mine`). `next_ui_event` is a lock-free atomic.
struct PresenceEdits {
    map: std::collections::HashMap<usize, Box<Mine>>,
    order: std::collections::VecDeque<usize>,
}

struct PresenceState {
    mine: LazyLock<Mutex<Mine>>,
    edits: LazyLock<Mutex<PresenceEdits>>,
    next_ui_event: std::sync::atomic::AtomicU64,
}

impl PresenceState {
    const fn new() -> Self {
        Self {
            mine: LazyLock::new(|| Mutex::new("eos.presence.mine", Mine::default())),
            edits: LazyLock::new(|| {
                Mutex::new(
                    "eos.presence.edits",
                    PresenceEdits {
                        map: std::collections::HashMap::new(),
                        order: std::collections::VecDeque::new(),
                    },
                )
            }),
            next_ui_event: std::sync::atomic::AtomicU64::new(1),
        }
    }
}

static STATE: PresenceState = PresenceState::new();

pub fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_Presence_QueryPresence" => query_presence as *const () as usize,
        "EOS_Presence_HasPresence" => has_presence as *const () as usize,
        "EOS_Presence_CopyPresence" => copy_presence as *const () as usize,
        "EOS_Presence_Info_Release" => free as *const () as usize,
        "EOS_Presence_CreatePresenceModification" => create_modification as *const () as usize,
        "EOS_Presence_SetPresence" => set_presence as *const () as usize,
        "EOS_Presence_GetJoinInfo" => get_join_info as *const () as usize,
        "EOS_Presence_AddNotifyOnPresenceChanged" => notify_changed as *const () as usize,
        "EOS_Presence_AddNotifyJoinGameAccepted" => notify_join_accepted as *const () as usize,
        n if n.starts_with("EOS_Presence_RemoveNotify") => remove_notify as *const () as usize,
        "EOS_PresenceModification_SetStatus" => mod_set_status as *const () as usize,
        "EOS_PresenceModification_SetRawRichText" => mod_set_rich_text as *const () as usize,
        "EOS_PresenceModification_SetData" => mod_set_data as *const () as usize,
        "EOS_PresenceModification_DeleteData" => mod_delete_data as *const () as usize,
        "EOS_PresenceModification_SetJoinInfo" => mod_set_join_info as *const () as usize,
        "EOS_PresenceModification_SetTemplateId" | "EOS_PresenceModification_SetTemplateData" => {
            mod_ignore as *const () as usize
        }
        "EOS_PresenceModification_Release" => mod_release as *const () as usize,
        _ => return None,
    })
}

/// Our EOS presence, as LAN presence keys.
fn to_keys(m: &Mine) -> Vec<(String, String)> {
    let mut kv = Vec::new();
    if let Some(s) = m.status {
        kv.push((KEY_STATUS.into(), s.to_string()));
    }
    if let Some(r) = &m.rich {
        kv.push((KEY_RICH.into(), r.clone()));
    }
    if let Some(j) = &m.join {
        kv.push((KEY_JOIN.into(), j.clone()));
    }
    for (k, v) in &m.data {
        kv.push((format!("{DATA}{k}"), v.clone()));
    }
    kv
}

/// A peer's EOS presence from its LAN presence keys.
/// EOS_PRESENCE_DATA_MAX_KEYS, _MAX_KEY_LENGTH and _MAX_VALUE_LENGTH;
/// EOS_PRESENCE_RICH_TEXT_MAX_VALUE_LENGTH and the join info's limit are the last.
const MAX_DATA_KEYS: usize = 32;
const MAX_KEY_LEN: usize = 64;
const MAX_VALUE_LEN: usize = 255;

/// A player's presence from their LAN keys, held to the SDK's limits (another copy
/// enforces them when it sets them, but what arrives is only what a peer sent).
fn from_keys(kv: &[(String, String)]) -> Mine {
    let mut m = Mine::default();
    for (k, v) in kv.iter().filter(|(k, _)| k.starts_with(PREFIX)) {
        let v = super::clamp(v, MAX_VALUE_LEN).to_string();
        if let Some(d) = k.strip_prefix(DATA) {
            if d.len() <= MAX_KEY_LEN && (m.data.len() < MAX_DATA_KEYS || m.data.contains_key(d)) {
                m.data.insert(d.into(), v);
            }
        } else if k == KEY_STATUS {
            m.status = v.parse().ok();
        } else if k == KEY_RICH {
            m.rich = Some(v);
        } else if k == KEY_JOIN {
            m.join = Some(v);
        }
    }
    m
}

/// Our join info, for invites from games that join through presence.
pub fn my_join_info() -> String {
    super::lock_sdk(&STATE.mine, "eos.presence.mine")
        .join
        .clone()
        .unwrap_or_default()
}

/// Whether the game takes a "join game" from presence.
pub fn takes_joins() -> bool {
    has_listeners(Kind::JoinGameAccepted, None)
}

fn presence_of(peer: PeerId) -> Option<Mine> {
    let lan = lan()?;
    if peer == lan.me() {
        return Some(super::lock_sdk(&STATE.mine, "eos.presence.mine").clone());
    }
    lan.peer_name(peer)?;
    Some(from_keys(&lan.presence(peer)))
}

fn target(o: *const UsersOptions) -> Option<PeerId> {
    if o.is_null() {
        return None;
    }
    // SAFETY: `o` was checked non-null and points to a caller-provided `UsersOptions`.
    ids::peer_of_epic(unsafe { (*o).TargetUserId })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_presence(_h: usize, o: *const UsersOptions, cd: usize, cb: usize) {
        let (local, remote) = if o.is_null() {
            (0, 0)
        } else {
            // SAFETY: `o` is non-null and points to a caller-provided `UsersOptions`.
            unsafe { ((*o).LocalUserId, (*o).TargetUserId) }
        };
        let r = match target(o) {
            Some(p) if presence_of(p).is_some() => SUCCESS,
            Some(_) => NOT_FOUND,
            None => INVALID_PARAMETERS,
        };
        later(move || {
            let info = QueryInfo {
                ResultCode: r,
                ClientData: cd,
                LocalUserId: local,
                TargetUserId: remote,
            };
            // SAFETY: `cb` is the game's EOS completion callback for `QueryInfo`.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn has_presence(_h: usize, o: *const UsersOptions) -> i32 {
        target(o).and_then(presence_of).is_some() as i32
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn copy_presence(_h: usize, o: *const UsersOptions, out: *mut usize) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` was checked non-null and caller guarantees it is writable.
        unsafe { *out = 0 };
        let Some(peer) = target(o) else {
            return INVALID_PARAMETERS;
        };
        let Some(m) = presence_of(peer) else {
            return NOT_FOUND;
        };
        let mut keep = Vec::new();
        let records: Vec<DataRecord> = m
            .data
            .iter()
            .map(|(k, v)| DataRecord {
                ApiVersion: 1,
                Key: owned_str(&mut keep, k),
                Value: owned_str(&mut keep, v),
            })
            .collect();
        let info = Info {
            ApiVersion: 3,
            Status: m.status.unwrap_or(ONLINE),
            UserId: ids::epic(peer),
            ProductId: owned_str(&mut keep, &super::product_id()),
            ProductVersion: owned_str(&mut keep, ""),
            Platform: owned_str(&mut keep, "WIN"),
            RichText: owned_str(&mut keep, m.rich.as_deref().unwrap_or("")),
            RecordsCount: records.len() as i32,
            Records: std::ptr::null(),
            ProductName: owned_str(&mut keep, ""),
            IntegratedPlatform: owned_str(&mut keep, ""),
        };
        struct Block {
            info: Info,
            records: Vec<DataRecord>,
        }
        let p = hand_out(Block { info, records }, keep) as *mut Block;
        // SAFETY: `p` is the freshly allocated `Block` registered in `STATE.owned` and `out` is non-null.
        unsafe {
            (*p).info.Records = if (*p).records.is_empty() {
                std::ptr::null()
            } else {
                (*p).records.as_ptr()
            };
            *out = &(*p).info as *const Info as usize;
        }
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn free(p: usize) {
        release(p);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_modification(_h: usize, _o: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        // Starts from what we have: a modification only changes what it sets.
        let m = Box::new(super::lock_sdk(&STATE.mine, "eos.presence.mine").clone());
        let k = &*m as *const Mine as usize;
        const MAX_PRESENCE_EDITS: usize = 64;
        let mut edits = super::lock_sdk(&STATE.edits, "eos.presence.edits");
        let edits = &mut *edits;
        crate::util::baas::bounded_fifo_insert(
            &mut edits.map,
            &mut edits.order,
            k,
            m,
            MAX_PRESENCE_EDITS,
            false,
        );
        // SAFETY: `out` was checked non-null and caller guarantees it is writable.
        unsafe { *out = k };
        SUCCESS
    }
}

fn with_edit(h: usize, f: impl FnOnce(&mut Mine) -> i32) -> i32 {
    match super::lock_sdk(&STATE.edits, "eos.presence.edits")
        .map
        .get_mut(&h)
    {
        Some(m) => f(m),
        None => INVALID_PARAMETERS,
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn mod_set_status(h: usize, o: *const super::abi::I32Options) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null and points to a caller-provided `I32Options`.
        let s = unsafe { (*o).Value };
        if !(0..=4).contains(&s) {
            return 3008; // EOS_Presence_StatusInvalid
        }
        with_edit(h, |m| {
            m.status = Some(s);
            SUCCESS
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn mod_set_rich_text(h: usize, o: *const super::abi::PtrOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null and `o.Value` is read via `ids::text`.
        let t = unsafe { text((*o).Value as *const c_char) }.unwrap_or_default();
        with_edit(h, |m| {
            m.rich = Some(t);
            SUCCESS
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn mod_set_join_info(h: usize, o: *const super::abi::PtrOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null and `o.Value` is read via `ids::text`.
        let j = unsafe { text((*o).Value as *const c_char) }.filter(|s| !s.is_empty());
        with_edit(h, |m| {
            m.join = j;
            SUCCESS
        })
    }
}

/// Reads up to 1024 `(Key, Value)` pairs from a caller-provided `RecordsOptions`.
///
/// # Safety
/// If non-null, `o` must point to a readable `RecordsOptions` whose `Records` array is valid
/// for `RecordsCount` entries when `bounded_slice` accepts the pointer and count.
unsafe fn records(o: *const RecordsOptions) -> Option<Vec<(String, Option<String>)>> {
    if o.is_null() {
        return None;
    }
    // SAFETY: `o` was checked non-null and caller guarantees it is readable.
    let o = unsafe { &*o };
    let count = usize::try_from(o.RecordsCount).ok()?;
    // SAFETY: `bounded_slice` validates pointer nullness and the upper bound of 1024 entries.
    let rs = unsafe { crate::sys::ffi::bounded_slice(o.Records, count, 1024) }?;
    Some(
        rs.iter()
            .filter_map(|r| {
                // SAFETY: Caller guarantees each `DataRecord.Key` is null or a readable C string.
                let k = unsafe { text(r.Key) }?;
                // SAFETY: Caller guarantees each `DataRecord.Value` is null or a readable C string.
                Some((k, unsafe { text(r.Value) }))
            })
            .collect(),
    )
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn mod_set_data(h: usize, o: *const RecordsOptions) -> i32 {
        // SAFETY: `o` is forwarded from the EOS caller to `records`, which checks null and bounds.
        let Some(rs) = (unsafe { records(o) }) else {
            return INVALID_PARAMETERS;
        };
        with_edit(h, |m| {
            for (k, v) in rs {
                if m.data.len() < MAX_DATA_KEYS || m.data.contains_key(&k) {
                    m.data.insert(k, v.unwrap_or_default());
                }
            }
            SUCCESS
        })
    }
}

crate::sys::ffi::ffi_fn! {
    /// DeleteData's records are `{ApiVersion, Key}`: the same start as a data record.
    unsafe extern "system" fn mod_delete_data(h: usize, o: *const RecordsOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null and points to a caller-provided `RecordsOptions`.
        let o = unsafe { &*o };
        #[expect(non_snake_case, reason = "EOS C ABI struct fields")]
        #[repr(C)]
        struct RecordId {
            ApiVersion: i32,
            Key: *const c_char,
        }
        let Ok(count) = usize::try_from(o.RecordsCount) else {
            return INVALID_PARAMETERS;
        };
        // SAFETY: `bounded_slice` validates nullness and bounds `count <= 1024`.
        let Some(ids) = (unsafe {
            crate::sys::ffi::bounded_slice(o.Records as *const RecordId, count, 1024)
        }) else {
            return INVALID_PARAMETERS;
        };
        // SAFETY: Caller guarantees each `RecordId.Key` is null or a readable C string.
        let keys: Vec<String> = ids.iter().filter_map(|r| unsafe { text(r.Key) }).collect();
        with_edit(h, |m| {
            for k in keys {
                m.data.remove(&k);
            }
            SUCCESS
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn mod_ignore(h: usize, _o: usize) -> i32 {
        with_edit(h, |_| SUCCESS)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn mod_release(h: usize) {
        let mut edits = super::lock_sdk(&STATE.edits, "eos.presence.edits");
        if edits.map.remove(&h).is_some() {
            edits.order.retain(|&x| x != h);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_presence(_h: usize, o: *const SetPresenceOptions, cd: usize, cb: usize) {
        let (local, edit) = if o.is_null() {
            (0, 0)
        } else {
            // SAFETY: `o` is non-null and points to a caller-provided `SetPresenceOptions`.
            unsafe { ((*o).LocalUserId, (*o).Modification) }
        };
        let new = super::lock_sdk(&STATE.edits, "eos.presence.edits")
            .map
            .get(&edit)
            .map(|m| (**m).clone());
        let r = match new {
            Some(m) => {
                trace("EOS_Presence_SetPresence", || {
                    format!("status={:?} rich={:?} join={:?} data={}", m.status, m.rich, m.join, m.data.len())
                });
                crate::net::set_presence("eos", to_keys(&m));
                *super::lock_sdk(&STATE.mine, "eos.presence.mine") = m;
                SUCCESS
            }
            None => INVALID_PARAMETERS,
        };
        later(move || {
            let info = SetPresenceInfo {
                ResultCode: r,
                ClientData: cd,
                LocalUserId: local,
                RichPresenceResultCode: r,
            };
            // SAFETY: `cb` is the game's EOS completion callback for `SetPresenceInfo`.
            unsafe { call(cb, &info) };
        });
        // Our own presence changed too.
        if r == SUCCESS
            && let Some(me) = lan().map(|l| l.me())
        {
            later(move || changed(me));
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_join_info(_h: usize, o: *const UsersOptions, buf: *mut c_char, len: *mut i32) -> i32 {
        if len.is_null() {
            return INVALID_PARAMETERS;
        }
        let Some(peer) = target(o) else {
            return INVALID_PARAMETERS;
        };
        let Some(join) = presence_of(peer).and_then(|m| m.join) else {
            return NOT_FOUND;
        };
        // SAFETY: `len` was checked non-null and caller guarantees `buf` holds at least `need`
        // writable bytes when non-null and `*len >= need`.
        unsafe { ids::copy_cstr_i32(&join, buf, len) }
    }
}

super::shared_handles::eos_notify_pair! {
    remove: remove_notify;
    notify_changed => Kind::PresenceChanged,
    notify_join_accepted => Kind::JoinGameAccepted,
}

fn changed(peer: PeerId) {
    let Some(me) = lan().map(|l| l.me()) else {
        return;
    };
    for_each_listener(Kind::PresenceChanged, None, |f, cd| {
        let info = ChangedInfo {
            ClientData: cd,
            LocalUserId: ids::epic(me),
            PresenceUserId: ids::epic(peer),
        };
        // SAFETY: `f` was registered via `EOS_Presence_AddNotifyOnPresenceChanged`.
        unsafe { call(f, &info) };
    });
}

fn join_info_cstr(connect: &str) -> std::ffi::CString {
    let clamped = super::clamp(connect, MAX_VALUE_LEN);
    if clamped.contains('\0') {
        std::ffi::CString::new(clamped.replace('\0', "")).unwrap_or_default()
    } else {
        std::ffi::CString::new(clamped).unwrap_or_default()
    }
}

pub fn on_event(lan: &Lan, ev: &Event) {
    match ev {
        Event::PeerJoined(p) | Event::PresenceChanged(p) => changed(*p),
        // A LAN invite with join info and no lobby: the overlay's "Join game". Custom
        // invites ride the same messages and are custominvites.rs's.
        Event::Invite {
            from,
            connect,
            lobby: None,
        } if !connect.is_empty() && !super::custominvites::is_ours(connect) => {
            // "Accepted" is what the game hears, and it joins on hearing it: so only
            // when the player has accepted, here in the overlay or by letting invites
            // through (never a stranger's). It used to fire for every invite, whoever
            // sent it, and again when the player did accept.
            if !crate::invite::decision(*from, connect, None).accept() {
                trace("JoinGameAccepted", || {
                    format!("from {from}: waits for the player")
                });
                return;
            }
            let ui = STATE
                .next_ui_event
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            trace("JoinGameAccepted", || format!("from {from}: {connect}"));
            let c_join = join_info_cstr(connect);
            for_each_listener(Kind::JoinGameAccepted, None, |f, cd| {
                let info = JoinGameAcceptedInfo {
                    ClientData: cd,
                    JoinInfo: c_join.as_ptr(),
                    LocalUserId: ids::epic(lan.me()),
                    TargetUserId: ids::epic(*from),
                    UiEventId: ui,
                };
                // SAFETY: `f` was registered via `EOS_Presence_AddNotifyJoinGameAccepted`.
                unsafe { call(f, &info) };
            });
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "presence_tests.rs"]
mod tests;
