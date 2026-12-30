//! Shared leaf helpers, macros, entity-ID encoding, LAN wait helpers, and PlayFabCore
//! handle resolution used by `playfab`, `playfab::api`, `playfab::mp`, and `playfab::party`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::{Event, Lobby, PeerId, Query};

use crate::log;
use crate::net::{self, Front};
use crate::sys::pe::Export;

pub(crate) use crate::sys::lock_order::lock_sdk;

pub(crate) const ENTITY_TYPE: &str = "title_player_account";

/// Generates a random lowercase UUID string.
pub(crate) fn new_guid() -> String {
    crate::util::encoding::uuid()
}

/// Converts `s` to a `CString`, stripping any interior NUL bytes.
pub(crate) fn cstring(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s)
        .or_else(|_| std::ffi::CString::new(s.replace('\0', "")))
        .unwrap_or_default()
}

/// Generates `resolve(name: &str) -> Option<usize>` for PlayFab export tables.
macro_rules! pf_exports {
    (
        prefix: $prefix:literal;
        $( delegate: $delegate:path; )?
        $( $($name:literal)|+ => $func:path ),* $(,)? ;
        fallback |$arg:ident| => $fallback:expr
    ) => {
        pub(super) fn resolve($arg: &str) -> Option<usize> {
            if !$arg.starts_with($prefix) {
                return None;
            }
            $( if let Some(f) = $delegate($arg) { return Some(f); } )?
            let f: usize = match $arg {
                $( $($name)|+ => $func as *const () as usize, )*
                n if n.ends_with("GetCustomContext") => get_custom_context as *const () as usize,
                n if n.ends_with("SetCustomContext") => set_custom_context as *const () as usize,
                _ => $fallback,
            };
            Some(f)
        }
    };
    ($( $($name:literal)|+ => $func:path ),* $(,)?) => {
        pub(super) fn resolve(name: &str) -> Option<usize> {
            let f: usize = match name {
                $( $($name)|+ => $func as *const () as usize, )*
                _ => return None,
            };
            Some(f)
        }
    };
}
pub(crate) use pf_exports;

/// Shared `unsupported`, `ok2`, `no_items`, and `custom_context` FFI stubs for PlayFab modules.
macro_rules! pf_stubs {
    (ret: $ret:ty, ok: $ok:expr, unsupported: $unsup:expr, state: $state:ident) => {
        crate::sys::ffi::ffi_fn! {
            pub(super) extern "system" fn unsupported() -> $ret { $unsup }
        }
        crate::sys::ffi::ffi_fn! {
            pub(super) extern "system" fn ok2(_0: usize, _1: usize) -> $ret { $ok }
        }
        crate::sys::ffi::ffi_fn! {
            /// # Safety
            ///
            /// `count` and `items`, if non-null, must point to writable storage for `u32` and
            /// `usize` respectively.
            pub(super) unsafe extern "system" fn no_items(_0: usize, count: *mut u32, items: *mut usize) -> $ret {
                // SAFETY: `put` checks for null before writing; caller guarantees valid writable
                // pointers when non-null.
                unsafe { put(count, 0); put(items, 0); }
                $ok
            }
        }
        crate::sys::ffi::ffi_fn! {
            /// # Safety
            ///
            /// `out`, if non-null, must point to writable storage for a `usize`.
            pub(super) unsafe extern "system" fn get_custom_context(obj: usize, out: *mut usize) -> $ret {
                let v = crate::sys::lock(&$state).contexts.get(&obj).copied().unwrap_or(0);
                // SAFETY: `put` checks for null before writing; caller guarantees valid writable
                // storage when non-null.
                unsafe { put(out, v) };
                $ok
            }
        }
        crate::sys::ffi::ffi_fn! {
            pub(super) extern "system" fn set_custom_context(obj: usize, value: usize) -> $ret {
                crate::sys::lock(&$state).contexts.insert(obj, value);
                $ok
            }
        }
    };
}
pub(crate) use pf_stubs;

/// Compact `ffi_fn!` generator for PlayFab handle getters and thin wrappers.
macro_rules! pf_getter {
    ($( $(#[$m:meta])* $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                $(#[$m])*
                $vis unsafe extern "system" fn $name($($arg: $ty),*) -> $ret {
                    $body
                }
            }
        )*
    };
    (safe; $( $(#[$m:meta])* $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                $(#[$m])*
                $vis extern "system" fn $name($($arg: $ty),*) -> $ret {
                    $body
                }
            }
        )*
    };
}
pub(crate) use pf_getter;

// ---- Entity IDs ----

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

pub(crate) fn encode_hex_8(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(16);
    for &b in bytes {
        if let Some(&hi) = HEX_UPPER.get((b >> 4) as usize) {
            out.push(hi as char);
        }
        if let Some(&lo) = HEX_UPPER.get((b & 0x0f) as usize) {
            out.push(lo as char);
        }
    }
    out
}

/// Decodes a 16-character ASCII hex PlayFab entity id onto the stack.
pub(crate) fn decode_entity_id(s: &str) -> Option<[u8; 8]> {
    if s.len() != 16 {
        return None;
    }
    crate::util::encoding::unhex(s)?.try_into().ok()
}

/// A peer's PlayFab entity id: 16 hex digits, like PlayFab's own.
pub fn entity_of(peer: PeerId) -> String {
    encode_hex_8(&peer.0[..8])
}

/// Our entity id, or empty before the LAN is up.
pub fn entity_id() -> String {
    net::lan().map(|l| entity_of(l.me())).unwrap_or_default()
}

// ---- LAN search/join wait helpers ----

const SEARCH_WAIT: Duration = Duration::from_secs(2);
const MAX_WAIT_SLICE: Duration = Duration::from_millis(20);
const SPURIOUS_BACKOFF: Duration = Duration::from_millis(5);

/// Waits up to `min(remaining, 20ms)` for an event on PlayFab so callers do not starve
/// `lan.tick()`/`lan.poll()` when no other thread pumps net. Returns `None` if `deadline`
/// has already been reached, or `Some(elapsed)` so the caller can back off only after
/// checking its queue and finding no matching event.
pub(crate) fn wait_next(deadline: Instant) -> Option<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return None;
    }
    let before = Instant::now();
    net::wait_events(Front::PlayFab, left.min(MAX_WAIT_SLICE));
    Some(before.elapsed())
}

/// Applies a short backoff only after a sub-1ms wakeup where the caller found no matching
/// event, then waits for the next event slice up to `deadline`.
pub(crate) fn wait_after_miss(deadline: Instant, prev_wait: Option<Duration>) -> Option<Duration> {
    if prev_wait.is_some_and(|d| d < Duration::from_millis(1)) {
        let backoff = SPURIOUS_BACKOFF.min(deadline.saturating_duration_since(Instant::now()));
        if !backoff.is_zero() {
            std::thread::sleep(backoff);
        }
    }
    wait_next(deadline)
}

/// The events requests wait for in the PlayFab queue (here and pfmp.rs's REST joins).
pub(crate) fn waited_for(e: &Event) -> bool {
    matches!(e, Event::SearchDone { .. } | Event::JoinDone { .. })
}

/// Every lobby on the LAN in namespace `ns`, ours included (waits for the answers).
pub(crate) fn lan_lobbies(lan: &peerparty_core::Lan, ns: &str) -> Vec<Lobby> {
    net::subscribe(Front::PlayFab);
    let mut q = Query::new(ns);
    q.max_results = 200;
    let id = lan.search(q);
    let deadline = Instant::now() + SEARCH_WAIT;
    let mut last_wait = None;
    loop {
        // Other requests' searches and joins wait in the same queue (net::take_one).
        let mine = |e: &Event| matches!(e, Event::SearchDone { search, .. } if *search == id);
        if let Some(Event::SearchDone { results, .. }) =
            net::take_one(Front::PlayFab, mine, waited_for)
        {
            return results;
        }
        let Some(elapsed) = wait_after_miss(deadline, last_wait) else {
            break;
        };
        last_wait = Some(elapsed);
    }
    log!("playfab search of {ns} timed out");
    Vec::new()
}

// ---- PlayFab Core C SDK state & handle resolution ----

pub(crate) static CORE: AtomicBool = AtomicBool::new(false);
pub(crate) static MP_LOADED: AtomicBool = AtomicBool::new(false);
static ENTITY_KEY_SIZE_FN: AtomicUsize = AtomicUsize::new(0);
static ENTITY_KEY_FN: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy)]
struct CoreEntityKey {
    id: *const std::ffi::c_char,
    ty: *const std::ffi::c_char,
}

type EntityKeySizeFn = unsafe extern "system" fn(usize, *mut usize) -> i32;
type EntityKeyFn = unsafe extern "system" fn(
    usize,
    usize,
    *mut c_void,
    *mut *const CoreEntityKey,
    *mut usize,
) -> i32;

/// Whether PlayFab's C SDK (PlayFabCore / PlayFabServices / PlayFabGameSave) has loaded.
pub(crate) fn core_is_loaded() -> bool {
    CORE.load(Ordering::Relaxed)
}

/// The game loaded PlayFab's C SDK (PlayFabCore, PlayFabServices, or PlayFabGameSave):
/// its sign-in comes to the service, and PlayFabCore's entity-key getters are captured
/// so PlayFab Unified SDK v2 `PFEntityHandle` parameters can be resolved locally.
pub fn core_loaded(module: &str, exports: &[Export]) {
    for e in exports {
        match e.name.as_str() {
            "PFEntityGetEntityKeySize" => {
                ENTITY_KEY_SIZE_FN.store(e.addr as usize, Ordering::Release);
            }
            "PFEntityGetEntityKey" => {
                ENTITY_KEY_FN.store(e.addr as usize, Ordering::Release);
            }
            _ => {}
        }
    }
    if !CORE.swap(true, Ordering::Relaxed) {
        log!("playfab {module}: PlayFab's C SDK signs in through PeerParty's PlayFab service");
    }
}

/// Whether the PE module at `base` imports `PlayFabCore*.dll` (distinguishes PlayFab
/// Unified SDK v2 binaries from Standalone SDK v1 binaries).
pub(crate) fn imports_playfab_core(base: usize) -> bool {
    if base == 0 {
        return false;
    }
    // SAFETY: Caller supplies a loaded module base address from the process loader.
    unsafe { crate::sys::pe::imports(base as *const u8) }
        .into_iter()
        .any(|imp| {
            imp.dll
                .as_bytes()
                .get(..11)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"playfabcore"))
        })
}

/// Reads the title ID from `PartyInitialize` / `PFMultiplayerInitialize`'s first argument.
///
/// Standalone SDK v1 passes `const char* titleId`; Unified SDK v2 passes a pointer to
/// `PartyInitializationConfiguration` / `MultiplayerInitializationConfiguration` whose
/// first field is `const char* titleId`. Uses safe readability checks and unaligned reads
/// with fallback so a mismatched ABI flag cannot cause alignment UB or a page fault.
pub(crate) fn read_init_title(first: usize, unified: bool) -> String {
    if first == 0 {
        return String::new();
    }
    let is_title_id = |s: &String| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    let from_struct = || {
        if !crate::sys::read::readable(first, std::mem::size_of::<usize>()) {
            return None;
        }
        // SAFETY: `readable` confirmed at least `size_of::<usize>()` readable bytes at `first`,
        // and `read_unaligned` avoids alignment requirements.
        let ptr = unsafe { (first as *const usize).read_unaligned() };
        crate::sys::read::cstr(ptr).filter(|s| !s.is_empty())
    };
    let from_cstr = || crate::sys::read::cstr(first).filter(|s| !s.is_empty());
    if unified {
        from_struct().or_else(from_cstr).unwrap_or_default()
    } else {
        // On 32-bit targets a `.rdata` pointer in `0x0020_0000..0x007F_FFFF` can have three
        // printable ASCII low bytes followed by a NUL high byte, fooling `from_cstr` into
        // reading the pointer's own bytes as a 3-char string. Prefer struct indirection when
        // the first word already points to a valid title ID.
        from_struct()
            .filter(is_title_id)
            .or_else(from_cstr)
            .or_else(from_struct)
            .unwrap_or_default()
    }
}

/// Resolves a PlayFab Unified SDK v2 `PFEntityHandle` into `(entity_id, entity_type)`.
///
/// When `PlayFabCore.dll` is loaded, queries `PFEntityGetEntityKeySize` /
/// `PFEntityGetEntityKey` directly from that module. When no `PlayFabCore` export is
/// registered (e.g. a unit test or a build where Core was statically linked), falls back
/// to the local player's PlayFab entity for any non-null handle.
pub(crate) fn resolve_entity_handle(entity_handle: usize) -> Option<(String, String)> {
    if entity_handle == 0 {
        return None;
    }
    let size_addr = ENTITY_KEY_SIZE_FN.load(Ordering::Acquire);
    let key_addr = ENTITY_KEY_FN.load(Ordering::Acquire);
    if size_addr != 0 && key_addr != 0 {
        // SAFETY: `size_addr` and `key_addr` are loaded from `PFEntityGetEntityKeySize` and
        // `PFEntityGetEntityKey` exports of `PlayFabCore.dll` with matching system ABI.
        let get_size = unsafe { std::mem::transmute::<usize, EntityKeySizeFn>(size_addr) };
        // SAFETY: `key_addr` was captured from the `PFEntityGetEntityKey` export matching
        // `EntityKeyFn`.
        let get_key = unsafe { std::mem::transmute::<usize, EntityKeyFn>(key_addr) };
        let mut size: usize = 0;
        // SAFETY: `entity_handle` is non-zero and `&mut size` is valid writable storage.
        let hr = unsafe { get_size(entity_handle, &mut size) };
        let min_size = std::mem::size_of::<CoreEntityKey>();
        if hr < 0 || size < min_size || size > 4096 {
            return None;
        }
        let words = size.div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let mut key_ptr: *const CoreEntityKey = std::ptr::null();
        // SAFETY: `buf` is sized to at least `size` bytes, `key_ptr` is valid writable storage,
        // and the optional written-size out-parameter accepts null.
        let hr = unsafe {
            get_key(
                entity_handle,
                buf.len() * std::mem::size_of::<usize>(),
                buf.as_mut_ptr().cast(),
                &mut key_ptr,
                std::ptr::null_mut(),
            )
        };
        if hr < 0
            || key_ptr.is_null()
            || !crate::sys::read::readable(key_ptr as usize, std::mem::size_of::<CoreEntityKey>())
        {
            return None;
        }
        // SAFETY: `key_ptr` is non-null and `readable` confirmed `size_of::<CoreEntityKey>()`
        // readable bytes; `read_unaligned` avoids alignment requirements.
        let k = unsafe { std::ptr::read_unaligned(key_ptr) };
        let id = if k.id.is_null() {
            String::new()
        } else {
            crate::sys::read::cstr(k.id as usize).unwrap_or_default()
        };
        if id.is_empty() {
            return None;
        }
        let ty = if k.ty.is_null() {
            String::new()
        } else {
            crate::sys::read::cstr(k.ty as usize).unwrap_or_default()
        };
        let ty = if ty.is_empty() {
            ENTITY_TYPE.to_string()
        } else {
            ty
        };
        return Some((id, ty));
    }
    Some((entity_id(), ENTITY_TYPE.to_string()))
}

#[cfg(test)]
pub(crate) static ENTITY_KEY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn set_entity_key_fns_for_test(size_addr: usize, key_addr: usize) {
    ENTITY_KEY_SIZE_FN.store(size_addr, Ordering::Release);
    ENTITY_KEY_FN.store(key_addr, Ordering::Release);
}
