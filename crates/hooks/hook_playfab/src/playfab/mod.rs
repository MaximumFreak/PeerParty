//! A local stand-in for PlayFab's web API, for games whose PlayFab servers are offline
//! or gone, or that authenticate through PeerParty's LAN layers. On for games that ship
//! or load PlayFab's native or managed SDKs (PlayFab Party, PlayFab Multiplayer, PlayFab
//! Core/Services/GameSave, or managed PlayFab C# assemblies), and for any other game
//! whenever PlayFab can't be reached (no internet, or the title's servers are gone).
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
//! - mp/: PlayFab Multiplayer's Lobby & Matchmaking.

pub(crate) mod api;
pub(crate) mod mp;
pub(crate) mod party;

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

use std::cell::Cell;
use std::ffi::c_void;
use std::net::ToSocketAddrs;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::log;
use crate::sys::pe::Export;

pub use api::{entity_id, entity_of};

/// Domain suffix matching PlayFab API hosts.
pub const HOST_SUFFIX: &str = ".playfabapi.com";

/// Whether `host` (a lookup or a Host header, port and case aside) is PlayFab's.
pub fn is_host(host: &str) -> bool {
    let h = crate::util::baas::normalize_host(host);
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
    if !crate::net::enabled() || crate::net::skip("playfab") || crate::modes::official("playfab") {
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

/// Whether the game's folder holds a PlayFab native or managed SDK (checked once).
/// Games sign in before loading native modules, and UnityTls reads the ROOT store early,
/// so detecting managed PlayFab assemblies (Mono `Managed/`, IL2CPP
/// `ScriptingAssemblies.json`, or `global-metadata.dat`) ensures sign-in and TLS trust
/// are routed to PeerParty before the first request.
fn ships_sdk() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else {
            return false;
        };
        let stem = stem.to_string_lossy();
        if let Some(found) = detect_sdk_in(dir, &stem) {
            log!("playfab: the game ships {found}: PlayFab's web API comes to peerparty");
            return true;
        }
        false
    })
}

/// IL2CPP metadata markers used only as a fallback when PlayFab's C# SDK source was
/// compiled directly into `Assembly-CSharp` without a separate `PlayFab*.dll` assembly.
const IL2CPP_MARKERS: &[&[u8]] = &[
    b"PlayFabClientAPI",
    b"PlayFabMultiplayerAPI",
    b"PlayFabAuthenticationAPI",
];

fn detect_sdk_in(dir: &std::path::Path, stem: &str) -> Option<String> {
    let data = dir.join(format!("{stem}_Data"));
    let plugins = data.join("Plugins");

    // 1. Native PlayFab DLLs (Party, Multiplayer, Core/Services/GameSave) or side-by-side
    //    managed `PlayFab*.dll` assemblies in the exe or Unity Plugins directories.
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
            let fname = e.file_name();
            let orig = fname.to_string_lossy();
            let b = orig.as_bytes();
            let is_dll = b
                .get(b.len().saturating_sub(4)..)
                .is_some_and(|s| s.eq_ignore_ascii_case(b".dll"));
            let sdk = is_dll
                && (b.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"party"))
                    || b.get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"playfab")));
            if sdk {
                return Some(orig.into_owned());
            }
        }
    }

    // 2. Unity Mono managed assemblies (`<stem>_Data/Managed/PlayFab*.dll`).
    //    Do not match `party*.dll` here to avoid false positives on unrelated managed DLLs.
    let managed = data.join("Managed");
    if let Ok(entries) = std::fs::read_dir(&managed) {
        for e in entries.flatten() {
            let fname = e.file_name();
            let orig = fname.to_string_lossy();
            let b = orig.as_bytes();
            let is_dll = b
                .get(b.len().saturating_sub(4)..)
                .is_some_and(|s| s.eq_ignore_ascii_case(b".dll"));
            if is_dll
                && b.get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"playfab"))
            {
                return Some(orig.into_owned());
            }
        }
    }

    // 3. Unity IL2CPP `ScriptingAssemblies.json` (tiny JSON manifest of compiled assemblies).
    if let Ok(text) = std::fs::read_to_string(data.join("ScriptingAssemblies.json"))
        && let Some(json) = crate::util::json::Json::parse(&text)
    {
        for entry in json.get("names").as_arr() {
            if let Some(orig) = entry.as_str() {
                let b = orig.as_bytes();
                let is_dll = b
                    .get(b.len().saturating_sub(4)..)
                    .is_some_and(|s| s.eq_ignore_ascii_case(b".dll"));
                if is_dll
                    && b.get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"playfab"))
                {
                    return Some(orig.to_string());
                }
            }
        }
    }

    // 4. Unity IL2CPP `global-metadata.dat` fallback when PlayFab C# SDK source files were
    //    compiled directly into `Assembly-CSharp` without an assembly definition.
    let meta = data
        .join("il2cpp_data")
        .join("Metadata")
        .join("global-metadata.dat");
    if let Some(marker) = scan_file_for_markers(&meta, IL2CPP_MARKERS) {
        return Some(format!(
            "IL2CPP metadata ({})",
            String::from_utf8_lossy(marker)
        ));
    }

    None
}

/// Scans `path` for any byte slice in `markers` in a single pass using a fixed 64 KiB
/// streaming buffer (with overlap so markers straddling chunk boundaries still match).
fn scan_file_for_markers<'a>(path: &std::path::Path, markers: &[&'a [u8]]) -> Option<&'a [u8]> {
    use std::io::Read;
    let max_len = markers.iter().map(|m| m.len()).max().unwrap_or(0);
    if max_len == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let overlap = max_len.saturating_sub(1);
    let mut buf = vec![0u8; 64 * 1024 + overlap];
    let mut carry = 0usize;
    while let Some(dst) = buf.get_mut(carry..) {
        let n = match file.read(dst) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        let total = carry + n;
        if let Some(found) = buf.get(..total).and_then(|s| find_any_marker(s, markers)) {
            return Some(found);
        }
        carry = total.min(overlap);
        buf.copy_within(total - carry..total, 0);
    }
    None
}

fn find_any_marker<'a>(hay: &[u8], markers: &[&'a [u8]]) -> Option<&'a [u8]> {
    for (i, &b) in hay.iter().enumerate() {
        for &marker in markers {
            if marker.first() == Some(&b) && hay.get(i..).is_some_and(|s| s.starts_with(marker)) {
                return Some(marker);
            }
        }
    }
    None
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
    if !is_host(host) || PROBING.with(|p| p.get()) {
        return None;
    }
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if !wanted(&h) {
        return None;
    }
    let ip = crate::https::server()?;
    crate::log::throttled_key(("playfab redirect", &h), 2, |n| {
        log!("playfab {h} -> {ip} (PeerParty's PlayFab service) n={n}");
    });
    Some(ip.to_string())
}

pub(crate) use crate::sys::lock_order::lock_sdk;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_sdk_in_covers_native_mono_and_il2cpp_layouts() {
        let base = std::env::temp_dir().join(format!("pp-playfab-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // Native PlayFab DLL in Plugins/x86_64.
        let native = base.join("native");
        std::fs::create_dir_all(native.join("game_Data/Plugins/x86_64")).unwrap();
        std::fs::write(native.join("game_Data/Plugins/x86_64/PartyWin.dll"), b"").unwrap();
        assert_eq!(
            detect_sdk_in(&native, "game").as_deref(),
            Some("PartyWin.dll")
        );

        // Managed-only Unity Mono assembly in Managed/.
        let mono = base.join("mono");
        std::fs::create_dir_all(mono.join("game_Data/Managed")).unwrap();
        std::fs::write(mono.join("game_Data/Managed/PlayFab.dll"), b"").unwrap();
        assert_eq!(detect_sdk_in(&mono, "game").as_deref(), Some("PlayFab.dll"));

        // Unrelated managed Party.dll in Managed/ must not trigger.
        let non_pf_party = base.join("non_pf_party");
        std::fs::create_dir_all(non_pf_party.join("game_Data/Managed")).unwrap();
        std::fs::write(non_pf_party.join("game_Data/Managed/Party.dll"), b"").unwrap();
        assert_eq!(detect_sdk_in(&non_pf_party, "game"), None);

        // Unity IL2CPP ScriptingAssemblies.json.
        let il2cpp_json = base.join("il2cpp_json");
        std::fs::create_dir_all(il2cpp_json.join("game_Data")).unwrap();
        std::fs::write(
            il2cpp_json.join("game_Data/ScriptingAssemblies.json"),
            r#"{"names":["Assembly-CSharp.dll","PlayFab.dll"]}"#,
        )
        .unwrap();
        assert_eq!(
            detect_sdk_in(&il2cpp_json, "game").as_deref(),
            Some("PlayFab.dll")
        );

        // Unity IL2CPP global-metadata.dat fallback (SDK compiled into Assembly-CSharp).
        let il2cpp_meta = base.join("il2cpp_meta");
        std::fs::create_dir_all(il2cpp_meta.join("game_Data/il2cpp_data/Metadata")).unwrap();
        std::fs::write(
            il2cpp_meta.join("game_Data/ScriptingAssemblies.json"),
            r#"{"names":["Assembly-CSharp.dll"]}"#,
        )
        .unwrap();
        std::fs::write(
            il2cpp_meta.join("game_Data/il2cpp_data/Metadata/global-metadata.dat"),
            b"\0PlayFabClientAPI\0",
        )
        .unwrap();
        assert_eq!(
            detect_sdk_in(&il2cpp_meta, "game").as_deref(),
            Some("IL2CPP metadata (PlayFabClientAPI)")
        );

        // Unrelated game directory returns None.
        let empty = base.join("empty");
        std::fs::create_dir_all(empty.join("game_Data/Managed")).unwrap();
        std::fs::write(empty.join("game_Data/Managed/Assembly-CSharp.dll"), b"").unwrap();
        assert_eq!(detect_sdk_in(&empty, "game"), None);

        // Marker straddling the 64 KiB streaming chunk boundary must still match.
        let boundary = base.join("boundary");
        std::fs::create_dir_all(boundary.join("game_Data/il2cpp_data/Metadata")).unwrap();
        let mut payload = vec![0u8; 64 * 1024 + 64];
        let marker = b"PlayFabAuthenticationAPI";
        let start = 64 * 1024 - 6;
        payload[start..start + marker.len()].copy_from_slice(marker);
        std::fs::write(
            boundary.join("game_Data/il2cpp_data/Metadata/global-metadata.dat"),
            payload,
        )
        .unwrap();
        assert_eq!(
            detect_sdk_in(&boundary, "game").as_deref(),
            Some("IL2CPP metadata (PlayFabAuthenticationAPI)")
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
