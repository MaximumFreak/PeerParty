//! PlayFab Party's Xbox Live helper (`PartyXboxLive.dll`), shipped by Microsoft Store
//! (GDK) builds of Party games. It turns Xbox
//! users into Party chat users and PlayFab entities, asking Xbox Live for tokens and
//! privacy settings. On the LAN every `PartyXbl*` export is PeerParty's:
//!
//! - Chat users are local handles; a local one's PlayFab sign-in (`LoginToPlayFab`)
//!   completes with this copy's LAN entity (the one party.rs and the PlayFab service
//!   use), and its Xbox user id goes out in LAN presence (`peerparty:xuid`).
//! - `GetEntityIdsFromXboxLiveUserIds` maps an Xbox user id to the LAN player whose
//!   presence carries it.
//! - Chat permissions are what the real Xbox Live privacy service said about the game's
//!   own privacy requests (xboxlive/real.rs): a blocked player gets no chat, a muted one
//!   isn't heard, refused voice or text is off, each with its reason (privilege for the
//!   account's own limits, a child account's; privacy for the rest). Without such an
//!   answer everything is allowed. When what's known changes, each local and remote
//!   chat user pair gets a REQUIRED_CHAT_PERMISSION_INFO_CHANGED. No token is ever
//!   requested from the game.
//!
//! Layouts: PartyXboxLive_c.h (PlayFab's Unreal plugin, Platforms/GDK/Include). State
//! changes are boxed and handed out by `PartyXblStartProcessingStateChanges`, freed at
//! Finish, as in party.rs.

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashSet, VecDeque};
use std::ffi::{CString, c_char};

use crate::log;
use crate::sys::pe::Export;

type PartyError = u32;
const OK: PartyError = 0;
const BAD: PartyError = 1;

/// The one PARTY_XBL_HANDLE handed out.
static HANDLE_MARK: u8 = 0;

fn handle() -> usize {
    &HANDLE_MARK as *const u8 as usize
}

struct ChatUser {
    xuid: u64,
    local: bool,
    context: usize,
}

/// A state change and what it points at, kept until the game finishes with it.
struct Change {
    ptr: *const u32,
    free: Box<dyn FnOnce() + Send>,
}

// SAFETY: `ptr` points into heap storage owned exclusively by `free`, which drops it on the caller's thread.
unsafe impl Send for Change {}

#[derive(Default)]
struct State {
    #[expect(
        clippy::vec_box,
        reason = "Box keeps ChatUser addresses stable while handed out to the game"
    )]
    users: Vec<Box<ChatUser>>,
    handles: Vec<usize>,
    queue: VecDeque<Change>,
    /// Batches handed out and not yet returned in full: each one's array (the game reads
    /// it until it finishes) and the changes in it still unreturned. The game may start
    /// again before finishing, and return changes from several batches at once.
    out: VecDeque<(Vec<*const u32>, Vec<Change>)>,
    /// Chat user lists handed out by PartyXblGetChatUsers, kept until the next Start (as
    /// party.rs keeps its Get* arrays): creating a user mustn't move one the game reads.
    lists: VecDeque<Vec<usize>>,
}

/// Unfinished batches kept before the oldest is let go (a game that never finishes).
const MAX_BATCHES: usize = 16;
/// Queued state changes kept before the oldest is dropped (an unpolled game).
const MAX_QUEUE: usize = 1024;
/// Upper bound on Xbox Live user IDs per entity-id query.
const MAX_XUID_QUERY: u32 = 1024;

// SAFETY: All raw pointers in `State` are owned by `Change` / `Box<ChatUser>` and synchronized behind `S`.
unsafe impl Send for State {}

static S: Mutex<Option<State>> = Mutex::new("playfab.party.xbl.s", None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = crate::playfab::common::lock_sdk(&S, "playfab.party.xbl.s");
    f(g.get_or_insert_with(State::default))
}

/// Attaches PlayFab Party Xbox Live stand-in exports on x64 targets.
pub fn attach(base: usize, module_name: &str, exports: &[Export]) -> HashSet<usize> {
    // The generic answers (one body for any number of arguments) are only right where
    // the caller cleans the stack (x64); in a 32-bit game's stdcall they would unbalance
    // it. Until those have exact signatures, a 32-bit game keeps its own SDK.
    if cfg!(target_arch = "x86") {
        log!(
            "party-xbl: off in 32-bit games (its stand-ins are x64-only for now): {module_name} runs as it is"
        );
        return HashSet::new();
    }
    crate::swap::register(base, module_name, resolve);
    let n = exports
        .iter()
        .filter(|e| e.name.starts_with("PartyXbl"))
        .count();
    log!(
        "party-xbl on for {module_name}: {n} PartyXbl functions are PeerParty's (Xbox users sign in to the LAN)"
    );
    HashSet::new()
}

fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "PartyXblInitialize" => initialize as *const () as usize,
        "PartyXblCleanup" => cleanup as *const () as usize,
        "PartyXblStartProcessingStateChanges" => start as *const () as usize,
        "PartyXblFinishProcessingStateChanges" => finish as *const () as usize,
        "PartyXblCreateLocalChatUser" => create_local as *const () as usize,
        "PartyXblCreateRemoteChatUser" => create_remote as *const () as usize,
        "PartyXblDestroyChatUser" => destroy as *const () as usize,
        "PartyXblGetChatUsers" => get_users as *const () as usize,
        "PartyXblLoginToPlayFab" => login as *const () as usize,
        "PartyXblGetEntityIdsFromXboxLiveUserIds" => entity_ids as *const () as usize,
        "PartyXblChatUserIsLocal" => is_local as *const () as usize,
        "PartyXblChatUserGetXboxUserId" => xuid as *const () as usize,
        "PartyXblChatUserSetCustomContext" => set_context as *const () as usize,
        "PartyXblChatUserGetCustomContext" => get_context as *const () as usize,
        "PartyXblLocalChatUserGetAccessibilitySettings" => accessibility as *const () as usize,
        "PartyXblLocalChatUserGetRequiredChatPermissionInfo" => permission as *const () as usize,
        "PartyXblLocalChatUserGetCrossNetworkCommunicationPrivacySetting" => {
            privacy as *const () as usize
        }
        "PartyXblGetErrorMessage" => error_message as *const () as usize,
        "PartyXblCompleteGetTokenAndSignatureRequest" => ok5 as *const () as usize,
        "PartyXblSetMemoryCallbacks" | "PartyXblSetProfilingCallbacksForMethodEntryExit" => {
            ok2 as *const () as usize
        }
        "PartyXblGetMemoryCallbacks" | "PartyXblGetProfilingCallbacksForMethodEntryExit" => {
            get_two as *const () as usize
        }
        "PartyXblSetThreadAffinityMask" => ok_affinity as *const () as usize,
        "PartyXblGetThreadAffinityMask" => get_affinity as *const () as usize,
        _ => return None,
    })
}

fn push<T: Send + 'static>(change: T) {
    let b = Box::new(change);
    let ptr = Box::into_raw(b);
    let addr = ptr as usize;
    let dropped = with(|s| {
        let old = if s.queue.len() >= MAX_QUEUE {
            s.queue.pop_front()
        } else {
            None
        };
        s.queue.push_back(Change {
            ptr: ptr as *const u32,
            // SAFETY: `addr` came from `Box::into_raw(b)` for the same `T` and this closure runs once.
            free: Box::new(move || drop(unsafe { Box::from_raw(addr as *mut T) })),
        });
        old
    });
    if let Some(c) = dropped {
        (c.free)();
    }
}

fn user_ptr(u: &ChatUser) -> usize {
    u as *const ChatUser as usize
}

fn find_local(h: usize) -> bool {
    with(|s| s.handles.contains(&h) && s.users.iter().any(|u| user_ptr(u) == h && u.local))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn initialize(_party: usize, _title: *const c_char, out: *mut usize) -> PartyError {
        if out.is_null() {
            return BAD;
        }
        // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
        unsafe { *out = handle() };
        log!("party-xbl initialized");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn cleanup(_h: usize) -> PartyError {
        let dropped = with(|s| {
            let mut changes: Vec<Change> = s.queue.drain(..).collect();
            for (_, b) in s.out.drain(..) {
                changes.extend(b);
            }
            s.lists.clear();
            s.handles.clear();
            s.users.clear();
            changes
        });
        for c in dropped {
            (c.free)();
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn ok2(_a: usize, _b: usize) -> PartyError {
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn ok5(_h: usize, _id: u32, _ok: u8, _token: usize, _sig: usize) -> PartyError {
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn ok_affinity(_thread: u32, _mask: u64) -> PartyError {
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_two(a: *mut usize, b: *mut usize) -> PartyError {
        for p in [a, b] {
            if !p.is_null() {
                // SAFETY: Checked non-null; caller guarantees `p` is valid for writes.
                unsafe { *p = 0 };
            }
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_affinity(_thread: u32, mask: *mut u64) -> PartyError {
        if !mask.is_null() {
            // SAFETY: Checked non-null; caller guarantees `mask` is valid for writes.
            unsafe { *mask = 0 };
        }
        OK
    }
}

/// PARTY_XBL_REQUIRED_CHAT_PERMISSION_INFO_CHANGED_STATE_CHANGE.
#[repr(C)]
struct PermissionChanged {
    kind: u32,
    local: usize,
    target: usize,
}

/// The real service's word as last told to the game (`xboxlive::real::generation`).
static TOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Each local and remote chat user pair hears that its permissions may have changed.
fn permissions_changed() {
    let g = crate::hub::accounts::xbox_privacy_generation();
    if TOLD.swap(g, std::sync::atomic::Ordering::Relaxed) == g {
        return;
    }
    let pairs: Vec<(usize, usize)> = with(|s| {
        let live = |u: &ChatUser| s.handles.contains(&user_ptr(u));
        let locals: Vec<usize> = s
            .users
            .iter()
            .filter(|u| u.local && live(u))
            .map(|u| user_ptr(u))
            .collect();
        let remotes: Vec<usize> = s
            .users
            .iter()
            .filter(|u| !u.local && live(u))
            .map(|u| user_ptr(u))
            .collect();
        locals
            .iter()
            .flat_map(|l| remotes.iter().map(move |r| (*l, *r)))
            .collect()
    });
    for (local, target) in pairs {
        push(PermissionChanged {
            kind: 2,
            local,
            target,
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn start(_h: usize, count: *mut u32, changes: *mut *const *const u32) -> PartyError {
        if count.is_null() || changes.is_null() {
            return BAD;
        }
        permissions_changed();
        let dropped = with(|s| {
            s.lists.clear();
            let batch: Vec<Change> = s.queue.drain(..).collect();
            let ptrs: Vec<*const u32> = batch.iter().map(|c| c.ptr).collect();
            // SAFETY: Checked non-null; caller guarantees `count` and `changes` are valid for writes.
            unsafe {
                *count = ptrs.len() as u32;
                *changes = if ptrs.is_empty() { std::ptr::null() } else { ptrs.as_ptr() };
            }
            if batch.is_empty() {
                return Vec::new();
            }
            // Moving the Vec into the deque keeps its heap array where the game was told.
            s.out.push_back((ptrs, batch));
            if s.out.len() > MAX_BATCHES { s.out.pop_front().map(|(_, c)| c).unwrap_or_default() } else { Vec::new() }
        });
        for c in dropped {
            (c.free)();
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// The game returns `count` changes it got, from one batch or several; each is freed
    /// once, and pointers it never got are ignored.
    unsafe extern "system" fn finish(_h: usize, count: u32, changes: *const *const u32) -> PartyError {
        if count == 0 {
            return OK;
        }
        let done = with(|s| {
            let held: usize = s.out.iter().map(|(_, c)| c.len()).sum();
            if changes.is_null() || count as usize > held {
                return None;
            }
            let mut done = Vec::with_capacity(count as usize);
            for i in 0..count as usize {
                // SAFETY: Checked non-null and bounded by `held`; caller guarantees `changes` holds `count` entries.
                let p = unsafe { changes.add(i).read_unaligned() };
                for (_, b) in s.out.iter_mut() {
                    if let Some(j) = b.iter().position(|c| c.ptr == p) {
                        done.push(b.swap_remove(j));
                        break;
                    }
                }
            }
            s.out.retain(|(_, b)| !b.is_empty());
            Some(done)
        });
        let Some(done) = done else { return BAD };
        for c in done {
            (c.free)();
        }
        OK
    }
}

#[repr(C)]
struct CreateLocalCompleted {
    kind: u32,
    result: u32,
    error: u32,
    async_id: usize,
    user: usize,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_local(_h: usize, xuid: u64, async_id: usize, out: *mut usize) -> PartyError {
        let h = with(|s| {
            if let Some(u) = s.users.iter_mut().find(|u| u.xuid == xuid && u.local) {
                let h = user_ptr(u);
                if !s.handles.contains(&h) {
                    u.context = 0;
                    s.handles.push(h);
                }
                return h;
            }
            if s.users.len() >= 256 {
                return 0;
            }
            let u = Box::new(ChatUser { xuid, local: true, context: 0 });
            let h = user_ptr(&u);
            s.users.push(u);
            s.handles.push(h);
            h
        });
        if h == 0 {
            return BAD;
        }
        if !out.is_null() {
            // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
            unsafe { *out = h };
        }
        publish_xuid(xuid);
        push(CreateLocalCompleted { kind: 0, result: 0, error: 0, async_id, user: h });
        log!("party-xbl local chat user for Xbox user {xuid}");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_remote(_h: usize, xuid: u64, out: *mut usize) -> PartyError {
        let h = with(|s| {
            if let Some(u) = s.users.iter_mut().find(|u| u.xuid == xuid && !u.local) {
                // One destroyed earlier is kept alive but forgotten: made again, it is listed
                // again (and hears permission changes) like a new one.
                let h = user_ptr(u);
                if !s.handles.contains(&h) {
                    u.context = 0;
                    s.handles.push(h);
                }
                return h;
            }
            if s.users.len() >= 256 {
                return 0;
            }
            let u = Box::new(ChatUser { xuid, local: false, context: 0 });
            let h = user_ptr(&u);
            s.users.push(u);
            s.handles.push(h);
            h
        });
        if h == 0 {
            return BAD;
        }
        if !out.is_null() {
            // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
            unsafe { *out = h };
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn destroy(_h: usize, user: usize) -> PartyError {
        with(|s| {
            s.handles.retain(|h| *h != user);
            if !s.handles.contains(&user) {
                s.users.retain(|u| user_ptr(u) != user);
            }
        });
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_users(_h: usize, count: *mut u32, users: *mut *const usize) -> PartyError {
        if count.is_null() || users.is_null() {
            return BAD;
        }
        with(|s| {
            if s.lists.len() >= 64 {
                s.lists.pop_front();
            }
            let list = s.handles.clone();
            // SAFETY: Checked non-null; caller guarantees `count` and `users` are valid for writes.
            unsafe {
                *count = list.len() as u32;
                *users = if list.is_empty() { std::ptr::null() } else { list.as_ptr() };
            }
            s.lists.push_back(list);
        });
        OK
    }
}

#[repr(C)]
struct LoginCompleted {
    kind: u32,
    result: u32,
    error: u32,
    user: usize,
    async_id: usize,
    entity: *const c_char,
    token: *const c_char,
    expires: i64,
    _keep: (CString, CString),
}

// SAFETY: `entity` and `token` point into `_keep`, which is owned by this struct and stays live until drop.
unsafe impl Send for LoginCompleted {}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn login(user: usize, async_id: usize) -> PartyError {
        if !find_local(user) {
            return BAD;
        }
        let eid = crate::playfab::common::entity_id();
        let entity = CString::new(eid.as_str()).unwrap_or_default();
        let token = CString::new(format!("peerparty-{eid}")).unwrap_or_default();
        let now = peerparty_hook_rt::util::time::unix_now();
        push(LoginCompleted {
            kind: 4,
            result: 0,
            error: 0,
            user,
            async_id,
            entity: entity.as_ptr(),
            token: token.as_ptr(),
            expires: now + 86_400,
            _keep: (entity, token),
        });
        log!("party-xbl LoginToPlayFab: signed in as the LAN entity");
        OK
    }
}

#[repr(C)]
struct Mapping {
    xuid: u64,
    entity: *const c_char,
}

#[repr(C)]
struct EntityIdsCompleted {
    kind: u32,
    result: u32,
    error: u32,
    sandbox: *const c_char,
    user: usize,
    async_id: usize,
    count: u32,
    mappings: *const Mapping,
    _keep: (Vec<Mapping>, Vec<CString>),
}

// SAFETY: `sandbox` is `'static`, and `mappings` / `entity` pointers point into `_keep`.
unsafe impl Send for EntityIdsCompleted {}

const XUID_KEY: &str = "peerparty:xuid";

fn publish_xuid(xuid: u64) {
    crate::xboxlive::learn(xuid);
    crate::net::set_presence("xbl", vec![(XUID_KEY.into(), xuid.to_string())]);
}

/// The LAN player whose presence or Xbox Live stand-in id carries this Xbox user id.
fn peer_of_xuid(xuid: u64) -> Option<peerparty_core::PeerId> {
    let lan = crate::net::lan()?;
    let want = xuid.to_string();
    lan.find_peer_by_presence(XUID_KEY, &want)
        .or_else(|| crate::xboxlive::peer_of(xuid).filter(|p| *p != lan.me()))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn entity_ids(_h: usize, count: u32, xuids: *const u64, user: usize, async_id: usize) -> PartyError {
        if (count > 0 && xuids.is_null()) || count > MAX_XUID_QUERY {
            return BAD;
        }
        // SAFETY: Checked non-null for `count > 0` and bounded by `MAX_XUID_QUERY`.
        let ids: Vec<u64> = (0..count as usize).map(|i| unsafe { xuids.add(i).read_unaligned() }).collect();
        let mut strings = Vec::new();
        let mut maps = Vec::new();
        let mine: Vec<u64> = with(|s| {
            s.users
                .iter()
                .filter(|u| u.local && s.handles.contains(&user_ptr(u)))
                .map(|u| u.xuid)
                .collect()
        });
        let fallback_mine = if mine.is_empty() { crate::xboxlive::my_xuid() } else { None };
        for x in &ids {
            let entity = if mine.contains(x) || Some(*x) == fallback_mine {
                Some(crate::playfab::common::entity_id())
            } else {
                peer_of_xuid(*x).map(crate::playfab::common::entity_of)
            };
            if let Some(e) = entity {
                let c = CString::new(e).unwrap_or_default();
                maps.push(Mapping { xuid: *x, entity: c.as_ptr() });
                strings.push(c);
            }
        }
        log!("party-xbl entity ids for {} Xbox users: {} on the LAN", ids.len(), maps.len());
        push(EntityIdsCompleted {
            kind: 5,
            result: 0,
            error: 0,
            sandbox: c"RETAIL".as_ptr(),
            user,
            async_id,
            count: maps.len() as u32,
            mappings: if maps.is_empty() { std::ptr::null() } else { maps.as_ptr() },
            _keep: (maps, strings),
        });
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn is_local(user: usize, out: *mut u8) -> PartyError {
        let local = with(|s| s.users.iter().find(|u| user_ptr(u) == user).map(|u| u.local));
        match (local, out.is_null()) {
            (Some(l), false) => {
                // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
                unsafe { *out = u8::from(l) };
                OK
            }
            _ => BAD,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xuid(user: usize, out: *mut u64) -> PartyError {
        let x = with(|s| s.users.iter().find(|u| user_ptr(u) == user).map(|u| u.xuid));
        match (x, out.is_null()) {
            (Some(x), false) => {
                // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
                unsafe { *out = x };
                OK
            }
            _ => BAD,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_context(user: usize, ctx: usize) -> PartyError {
        with(|s| match s.users.iter_mut().find(|u| user_ptr(u) == user) {
            Some(u) => {
                u.context = ctx;
                OK
            }
            None => BAD,
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_context(user: usize, out: *mut usize) -> PartyError {
        let c = with(|s| s.users.iter().find(|u| user_ptr(u) == user).map(|u| u.context));
        match (c, out.is_null()) {
            (Some(c), false) => {
                // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
                unsafe { *out = c };
                OK
            }
            _ => BAD,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// PARTY_XBL_ACCESSIBILITY_SETTINGS: two PartyBools, the language (84 + 1 chars), gender.
    unsafe extern "system" fn accessibility(user: usize, out: *mut u8) -> PartyError {
        if out.is_null() || !find_local(user) {
            return BAD;
        }
        // SAFETY: Checked non-null; caller guarantees `out` has space for the 92-byte settings struct.
        unsafe {
            std::ptr::write_bytes(out, 0, 2 + 85 + 1 + 4);
            let lang = b"en-US";
            std::ptr::copy_nonoverlapping(lang.as_ptr(), out.add(2), lang.len());
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// PARTY_XBL_CHAT_PERMISSION_INFO: what the real service allows with the target (see
    /// the module comment), everything when it hasn't said.
    unsafe extern "system" fn permission(user: usize, target: usize, out: *mut u32) -> PartyError {
        if out.is_null() || !find_local(user) {
            return BAD;
        }
        let xuid = with(|s| s.users.iter().find(|u| user_ptr(u) == target).map(|u| u.xuid));
        let (mask, reason) = xuid.map_or((crate::hub::accounts::XBOX_ALL_CHAT, 0), crate::hub::accounts::xbox_chat_permission);
        // SAFETY: Checked non-null; caller guarantees `out` has room for 2 `u32` fields.
        unsafe {
            *out = mask;
            *out.add(1) = reason;
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn privacy(user: usize, out: *mut u32) -> PartyError {
        if out.is_null() || !find_local(user) {
            return BAD;
        }
        // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
        unsafe { *out = 0 };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn error_message(error: u32, out: *mut *const c_char) -> PartyError {
        if out.is_null() {
            return BAD;
        }
        // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
        unsafe { *out = if error == OK { c"Success".as_ptr() } else { c"peerparty: the call failed".as_ptr() } };
        OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_pointer_width = "64")]
    use std::mem::offset_of;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn layouts_follow_the_header() {
        // x64: PARTY_XBL_LOGIN_TO_PLAYFAB_COMPLETED_STATE_CHANGE.
        assert_eq!(offset_of!(LoginCompleted, user), 16);
        assert_eq!(offset_of!(LoginCompleted, entity), 32);
        assert_eq!(offset_of!(LoginCompleted, expires), 48);
        assert_eq!(offset_of!(CreateLocalCompleted, async_id), 16);
        assert_eq!(offset_of!(EntityIdsCompleted, mappings), 48);
        assert_eq!(size_of::<Mapping>(), 16);
    }

    #[test]
    fn chat_users_and_state_changes() {
        // SAFETY: Test passes valid local pointers and reads back state changes emitted by `start`.
        unsafe {
            let mut h = 0usize;
            assert_eq!(initialize(0, std::ptr::null(), &mut h), OK);
            let mut u = 0usize;
            assert_eq!(create_local(h, 42, 7, &mut u), OK);
            let mut local = 0u8;
            assert_eq!(is_local(u, &mut local), OK);
            assert_eq!(local, 1);
            let mut x = 0u64;
            assert_eq!(xuid(u, &mut x), OK);
            assert_eq!(x, 42);
            let mut perm = [0u32; 2];
            assert_eq!(permission(u, 0, perm.as_mut_ptr()), OK);
            assert_eq!(perm[0], 0x1f);
            let (mut n, mut list) = (0u32, std::ptr::null::<*const u32>());
            assert_eq!(start(h, &mut n, &mut list), OK);
            assert_eq!(n, 1);
            let first = &*(*list as *const CreateLocalCompleted);
            assert_eq!(
                (first.kind, first.result, first.async_id, first.user),
                (0, 0, 7, u)
            );
            assert_eq!(finish(h, n, list), OK);
            assert_eq!(start(h, &mut n, &mut list), OK);
            assert_eq!(n, 0);

            // Destroyed local chat users are no longer accepted by login() or matched as
            // active in entity_ids(), while their XUID was taught to xboxlive::my_xuid().
            assert_eq!(crate::xboxlive::my_xuid(), Some(42));
            assert_eq!(destroy(h, u), OK);
            assert_eq!(login(u, 9), BAD);

            // Recreating a destroyed local or remote chat user yields a fresh handle with
            // cleared custom context, while recreating a live user preserves its context.
            let mut u2 = 0usize;
            assert_eq!(create_local(h, 42, 8, &mut u2), OK);
            assert_ne!(u2, 0);
            assert_eq!(set_context(u2, 0x1234), OK);
            let mut u3 = 0usize;
            assert_eq!(create_local(h, 42, 9, &mut u3), OK);
            assert_eq!(u3, u2);
            let mut ctx = 0usize;
            assert_eq!(get_context(u3, &mut ctx), OK);
            assert_eq!(ctx, 0x1234);
            assert_eq!(destroy(h, u3), OK);
            assert_eq!(create_local(h, 42, 10, &mut u3), OK);
            assert_eq!(get_context(u3, &mut ctx), OK);
            assert_eq!(ctx, 0);

            let mut r = 0usize;
            assert_eq!(create_remote(h, 99, &mut r), OK);
            assert_eq!(set_context(r, 0x5678), OK);
            assert_eq!(destroy(h, r), OK);
            let mut r2 = 0usize;
            assert_eq!(create_remote(h, 99, &mut r2), OK);
            assert_ne!(r2, 0);
            assert_eq!(get_context(r2, &mut ctx), OK);
            assert_eq!(ctx, 0);

            // Local-only APIs reject remote chat users.
            assert_eq!(login(r2, 11), BAD);

            // entity_ids rejects null-with-nonzero-count and implausible counts, and
            // emits a null mappings pointer when empty.
            assert_eq!(entity_ids(h, 1, std::ptr::null(), u3, 12), BAD);
            assert_eq!(
                entity_ids(
                    h,
                    MAX_XUID_QUERY + 1,
                    std::ptr::NonNull::<u64>::dangling().as_ptr(),
                    u3,
                    13
                ),
                BAD
            );
            assert_eq!(entity_ids(h, 0, std::ptr::null(), u3, 14), OK);
            assert_eq!(start(h, &mut n, &mut list), OK);
            assert!(n >= 1);
            let last = &*(*list.add(n as usize - 1) as *const EntityIdsCompleted);
            assert_eq!((last.kind, last.async_id, last.count), (5, 14, 0));
            assert!(last.mappings.is_null());
            assert_eq!(finish(h, n, list), OK);

            // PartyXblCleanup resets users, handles, and pending state changes.
            assert_eq!(cleanup(h), OK);
            let (mut uc, mut ul) = (
                1u32,
                std::ptr::NonNull::<usize>::dangling().as_ptr().cast_const(),
            );
            assert_eq!(get_users(h, &mut uc, &mut ul), OK);
            assert_eq!(uc, 0);
            assert!(ul.is_null());
            assert_eq!(start(h, &mut n, &mut list), OK);
            assert_eq!(n, 0);
            assert!(list.is_null());

            // Destroying users removes them from `s.users`, so cycling > 256 distinct XUIDs
            // never exhausts the cap before cleanup.
            for x in 1000..1300u64 {
                let mut tmp = 0usize;
                assert_eq!(create_remote(h, x, &mut tmp), OK);
                assert_eq!(destroy(h, tmp), OK);
            }
            assert_eq!(cleanup(h), OK);

            // Unpolled queue stays bounded at MAX_QUEUE and drops the oldest entries.
            for i in 0..(MAX_QUEUE + 5) {
                push(CreateLocalCompleted {
                    kind: 0,
                    result: 0,
                    error: 0,
                    async_id: i,
                    user: 0,
                });
            }
            let qlen = with(|s| s.queue.len());
            assert_eq!(qlen, MAX_QUEUE);
            assert_eq!(start(h, &mut n, &mut list), OK);
            assert_eq!(n as usize, MAX_QUEUE);
            let oldest = &*(*list as *const CreateLocalCompleted);
            assert_eq!(oldest.async_id, 5);
            assert_eq!(finish(h, n, list), OK);
            assert_eq!(cleanup(h), OK);
        }
    }
}
