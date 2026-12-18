//! A local stand-in for PlayFab's web API, for games whose PlayFab servers are offline
//! or gone. On for games that use PlayFab Party or PlayFab Multiplayer, and
//! for any other game whenever PlayFab can't be reached (no internet, or the title's
//! servers are gone); a game that only uses PlayFab's web API keeps the real one while
//! it answers.
//!
//! The game's own PlayFab SDK keeps running. Lookups of `<title>.playfabapi.com` resolve
//! to a loopback address of this process (127.80.x.y, from the process id), where
//! PeerParty answers HTTPS (https/) with PlayFab's JSON (api.rs): sign-in, entity
//! tokens, title data, profiles, CloudScript and telemetry succeed locally, and
//! matchmaking tickets are matched between copies of the game on the LAN.
//!
//! References: PlayFab's REST API documentation and its open-source C# SDK
//! (github.com/PlayFab/CSharpSDK), whose request and result models a game ships.
//!
//! PlayFab's newer C SDK (`PlayFabCore.*.dll`, github.com/PlayFab/PlayFabCSdk) signs in
//! through this service too: it is flat C over libHttpClient,
//! whose Win32 build sends the same REST calls through WinHTTP, so its own code runs
//! unchanged and only the host and the certificate check are PeerParty's. Its login
//! result needs `PlayFabId`, `NewlyCreated` and an `EntityToken` object
//! (Source/PlayFabCore/Source/Authentication/CombinedLoginResult.cpp,
//! Generated/AuthenticationTypes.cpp `LoginResult::FromJson`), which api.rs sends. Loading
//! PlayFabCore turns the service on, as Party does.
//!
//! The same HTTPS server (https/) answers the other web stand-ins (ugs/, demonware/,
//! xboxlive/); requests are routed by their Host header, and PlayFab's API takes any
//! request no other service claims.
//!
//! - api.rs: the web API.
//! - party/: PlayFab Party (networks, chat, Xbox Live chat permissions).
//! - mp.rs: PlayFab Multiplayer's Lobby & Matchmaking.

pub(crate) mod api;
pub(crate) mod mp;
pub(crate) mod party;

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
            pub(super) unsafe extern "system" fn no_items(_0: usize, count: *mut u32, items: *mut usize) -> $ret {
                unsafe { put(count, 0); put(items, 0); }
                $ok
            }
        }
        crate::sys::ffi::ffi_fn! {
            pub(super) unsafe extern "system" fn get_custom_context(obj: usize, out: *mut usize) -> $ret {
                let v = crate::sys::lock(&$state).contexts.get(&obj).copied().unwrap_or(0);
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

use std::cell::Cell;
use std::ffi::c_void;
use std::net::ToSocketAddrs;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::log;
use crate::sys::pe::Export;

pub use api::{entity_id, entity_of};

pub const HOST_SUFFIX: &str = ".playfabapi.com";

/// Whether `host` (a lookup or a Host header, port and case aside) is PlayFab's.
pub fn is_host(host: &str) -> bool {
    let h = host
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    h.ends_with(HOST_SUFFIX) || h == "playfabapi.com"
}

/// Whether lookups of `host` come here. `PEERPARTY_PLAYFAB=0` turns it off, `=1` on
/// for any game; otherwise it's on when the game ships or has loaded PlayFab Party,
/// Lobby & Matchmaking or the C SDK, or when the real host doesn't resolve.
pub fn wanted(host: &str) -> bool {
    game_wants().unwrap_or_else(|| unreachable(host))
}

/// Whether the setting or the game's PlayFab SDKs decide that lookups come here; None
/// leaves it to whether the real host answers. `PEERPARTY_SKIP=playfab` turns it off.
pub fn game_wants() -> Option<bool> {
    if !crate::net::enabled()
        || crate::net::skip("playfab")
        || crate::host::modes::official("playfab")
    {
        return Some(false);
    }
    match crate::config::HookConfig::global().sdk.playfab {
        Some(on) => Some(on),
        None => (crate::playfab::party::loaded()
            || crate::playfab::mp::loaded()
            || CORE.load(Ordering::Relaxed)
            || ships_sdk())
        .then_some(true),
    }
}

/// Whether the game's folder holds PlayFab Party, Lobby & Matchmaking or the C SDK
/// (checked once). Games sign in before loading them: a sign-in at the real PlayFab
/// leaves the game searching the real lobbies for LAN ones.
fn ships_sdk() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else {
            return false;
        };
        let plugins = dir
            .join(format!("{}_Data", stem.to_string_lossy()))
            .join("Plugins");
        for d in [
            dir.to_path_buf(),
            plugins.join("x86_64"),
            plugins.join("x86"),
            plugins,
        ] {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                let sdk = name.ends_with(".dll")
                    && (name.starts_with("party")
                        || name.starts_with("playfabparty")
                        || name.starts_with("playfabmultiplayer")
                        || name.starts_with("playfabcore")
                        || name.starts_with("playfabservices")
                        || name.starts_with("playfabgamesave"));
                if sdk {
                    log!(
                        "playfab: the game ships {}: PlayFab's web API comes to peerparty",
                        e.file_name().to_string_lossy()
                    );
                    return true;
                }
            }
        }
        false
    })
}

static CORE: AtomicBool = AtomicBool::new(false);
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
    unsafe { crate::sys::pe::imports(base as *const u8) }
        .into_iter()
        .any(|imp| imp.dll.to_ascii_lowercase().starts_with("playfabcore"))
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
    let from_struct = || {
        if !crate::sys::read::readable(first, std::mem::size_of::<usize>()) {
            return None;
        }
        let ptr = unsafe { (first as *const usize).read_unaligned() };
        crate::sys::read::cstr(ptr).filter(|s| !s.is_empty())
    };
    let from_cstr = || crate::sys::read::cstr(first).filter(|s| !s.is_empty());
    if unified {
        from_struct().or_else(from_cstr).unwrap_or_default()
    } else {
        from_cstr().or_else(from_struct).unwrap_or_default()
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
        let get_size = unsafe { std::mem::transmute::<usize, EntityKeySizeFn>(size_addr) };
        let get_key = unsafe { std::mem::transmute::<usize, EntityKeyFn>(key_addr) };
        let mut size: usize = 0;
        let hr = unsafe { get_size(entity_handle, &mut size) };
        let min_size = std::mem::size_of::<CoreEntityKey>();
        if hr < 0 || size < min_size || size > 4096 {
            return None;
        }
        let words = size.div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let mut key_ptr: *const CoreEntityKey = std::ptr::null();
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
            "title_player_account".to_string()
        } else {
            ty
        };
        return Some((id, ty));
    }
    Some((entity_id(), "title_player_account".to_string()))
}

#[cfg(test)]
pub(crate) static ENTITY_KEY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn set_entity_key_fns_for_test(size_addr: usize, key_addr: usize) {
    ENTITY_KEY_SIZE_FN.store(size_addr, Ordering::Release);
    ENTITY_KEY_FN.store(key_addr, Ordering::Release);
}

thread_local! {
    /// Set while PeerParty looks up the real host itself, so that lookup isn't redirected.
    static PROBING: Cell<bool> = const { Cell::new(false) };
}

/// Whether PlayFab's real host can't be found (checked once a run).
fn unreachable(host: &str) -> bool {
    static GONE: OnceLock<bool> = OnceLock::new();
    *GONE.get_or_init(|| {
        PROBING.with(|p| p.set(true));
        let found = (host, 443)
            .to_socket_addrs()
            .is_ok_and(|mut a| a.next().is_some());
        PROBING.with(|p| p.set(false));
        if !found {
            log!("playfab {host} doesn't resolve: answering PlayFab locally");
        }
        !found
    })
}

/// The address a lookup of `host` should resolve to instead, as text, or None to
/// leave the lookup alone.
pub fn redirect(host: &str) -> Option<String> {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if !is_host(&h) || PROBING.with(|p| p.get()) || !wanted(&h) {
        return None;
    }
    let ip = crate::https::server()?;
    crate::log::throttled_key(("playfab redirect", &h), 2, |n| {
        log!("playfab {h} -> {ip} (PeerParty's PlayFab service) n={n}")
    });
    Some(ip.to_string())
}

pub(crate) fn lock_sdk<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<L::Guard<'a>> {
    crate::sys::lock_order::lock_ordered(m, crate::sys::lock_order::LockLevel::SdkState, name)
}
