use super::exports::*;
use super::flat::*;
use super::*;

// ---- ISteamNetworkingUtils's inline helpers ----
//
// `SetGlobalConfigValueInt32`, `SetGlobalCallback_SteamNetConnectionStatusChanged` and the
// rest are inline in the header: each is one SetConfigValue call. steam_api's flat
// exports of them run that body on the object they're given, and a flat function
// PeerParty doesn't answer gets the real object, so the call would go to Steam's
// SetConfigValue and never reach the stand-in's (steamgns.rs keeps the game's status
// callbacks there). These run the same bodies on the stand-in.

pub(super) const CFG_GLOBAL: i32 = 1;
pub(super) const CFG_CONNECTION: i32 = 4;
pub(super) const CFG_INT32: i32 = 1;
pub(super) const CFG_FLOAT: i32 = 3;
pub(super) const CFG_STRING: i32 = 4;
pub(super) const CFG_PTR: i32 = 5;

/// `SetConfigValue` on the stand-in (PeerParty's), else steam_api's flat one with the
/// real object.
pub(super) fn utils_set_config(
    this: usize,
    value: i32,
    scope: i32,
    obj: isize,
    kind: i32,
    arg: *const u8,
) -> bool {
    // SAFETY: `this` is a Steam interface pointer supplied by the caller.
    if let Some(f) = unsafe { member(this, "SetConfigValue") } {
        return call_vmethod!(
            f,
            this,
            fn(i32, i32, isize, i32, *const u8) -> bool,
            value,
            scope,
            obj,
            kind,
            arg
        );
    }
    let Some(real) = STATE.flat.real.get().and_then(|r| {
        r.get("SteamAPI_ISteamNetworkingUtils_SetConfigValue")
            .copied()
    }) else {
        return false;
    };
    let f: unsafe extern "C" fn(usize, i32, i32, isize, i32, *const u8) -> bool =
        // SAFETY: `real` is the resolved `SteamAPI_ISteamNetworkingUtils_SetConfigValue` export.
        unsafe { std::mem::transmute(real) };
    // SAFETY: forwards to the real export with the unwrapped `this` object and original arguments.
    unsafe { f(unwrap(this), value, scope, obj, kind, arg) }
}

macro_rules! cfg_setters {
    (global; $( $fn:ident($v:ident: $ty:ty) => ($kind:expr, $arg:expr); )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $fn(this: usize, value: i32, $v: $ty) -> bool {
                    utils_set_config(this, value, CFG_GLOBAL, 0, $kind, $arg)
                }
            }
        )*
    };
    (conn; $( $fn:ident($v:ident: $ty:ty) => ($kind:expr, $arg:expr); )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $fn(this: usize, conn: u32, value: i32, $v: $ty) -> bool {
                    utils_set_config(this, value, CFG_CONNECTION, conn as isize, $kind, $arg)
                }
            }
        )*
    };
}

cfg_setters! {
    global;
    cfg_global_i32(v: i32) => (CFG_INT32, &v as *const i32 as *const u8);
    cfg_global_f32(v: f32) => (CFG_FLOAT, &v as *const f32 as *const u8);
    cfg_global_str(v: *const c_char) => (CFG_STRING, v as *const u8);
    // A pointer value is passed as a pointer to the pointer.
    cfg_global_ptr(v: usize) => (CFG_PTR, &v as *const usize as *const u8);
}

cfg_setters! {
    conn;
    cfg_conn_i32(v: i32) => (CFG_INT32, &v as *const i32 as *const u8);
    cfg_conn_f32(v: f32) => (CFG_FLOAT, &v as *const f32 as *const u8);
    cfg_conn_str(v: *const c_char) => (CFG_STRING, v as *const u8);
}

/// `SteamNetworkingConfigValue_t`: the option, its type, and the value (a string's is
/// its pointer).
#[repr(C)]
pub(super) struct ConfigValue {
    value: i32,
    kind: i32,
    val: u64,
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn cfg_struct(
        this: usize,
        opt: *const ConfigValue,
        scope: i32,
        obj: isize,
    ) -> bool {
        if opt.is_null() {
            return false;
        }
        // SAFETY: caller guarantees `opt` is a valid readable `ConfigValue` when non-null.
        let o = unsafe { std::ptr::read_unaligned(opt) };
        let arg = if o.kind == CFG_STRING {
            o.val as usize as *const u8
        } else {
            &o.val as *const u64 as *const u8
        };
        utils_set_config(this, o.value, scope, obj, o.kind, arg)
    }
}

macro_rules! global_callback {
    ($fn:ident, $value:expr) => {
        crate::sys::ffi::ffi_fn! {
            unsafe extern "C" fn $fn(this: usize, f: usize) -> bool {
                // SAFETY: `cfg_global_ptr` only forwards scalar values and `this` to `utils_set_config`.
                unsafe { cfg_global_ptr(this, $value, f) }
            }
        }
    };
}

global_callback!(cb_status, 201);
global_callback!(cb_auth, 202);
global_callback!(cb_relay, 203);
global_callback!(cb_session_request, 204);
global_callback!(cb_session_failed, 205);
global_callback!(cb_fake_ip, 207);

crate::sys::ffi::ffi_fn! {
    /// `ISteamNetworkingUtils::InitRelayNetworkAccess()` is an inline helper that calls
    /// `GetRelayNetworkStatus(nullptr)`. Route its flat export through the stand-in so
    /// flat-API callers queue the relay-ready callback too.
    pub(super) unsafe extern "C" fn init_relay_network_access(this: usize) {
        // SAFETY: `this` is a Steam interface pointer supplied by the caller.
        if let Some(f) = unsafe { member(this, "GetRelayNetworkStatus") } {
            let _ = call_vmethod!(f, this, fn(*mut u8) -> i32, std::ptr::null_mut());
            return;
        }
        if let Some(real) = STATE.flat.real.get().and_then(|r| {
            r.get("SteamAPI_ISteamNetworkingUtils_InitRelayNetworkAccess")
                .copied()
        }) {
            // SAFETY: `real` is the resolved `SteamAPI_ISteamNetworkingUtils_InitRelayNetworkAccess` export.
            let f: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(real) };
            // SAFETY: forwards to the real export with the unwrapped `this` object.
            unsafe { f(unwrap(this)) };
        }
    }
}

pub(super) fn adapters() -> Vec<(&'static str, usize)> {
    if STATE.flat.real.get().is_none() {
        return Vec::new();
    }
    let id = |new: usize, old: usize| if flat_returns_class() { old } else { new };
    vec![
        (
            "SteamAPI_ISteamNetworkingUtils_InitRelayNetworkAccess",
            init_relay_network_access as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalConfigValueInt32",
            cfg_global_i32 as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalConfigValueFloat",
            cfg_global_f32 as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalConfigValueString",
            cfg_global_str as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalConfigValuePtr",
            cfg_global_ptr as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetConnectionConfigValueInt32",
            cfg_conn_i32 as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetConnectionConfigValueFloat",
            cfg_conn_f32 as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetConnectionConfigValueString",
            cfg_conn_str as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetConfigValueStruct",
            cfg_struct as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalCallback_SteamNetConnectionStatusChanged",
            cb_status as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalCallback_SteamNetAuthenticationStatusChanged",
            cb_auth as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalCallback_SteamRelayNetworkStatusChanged",
            cb_relay as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalCallback_MessagesSessionRequest",
            cb_session_request as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalCallback_MessagesSessionFailed",
            cb_session_failed as *const () as usize,
        ),
        (
            "SteamAPI_ISteamNetworkingUtils_SetGlobalCallback_FakeIPResult",
            cb_fake_ip as *const () as usize,
        ),
        (
            "SteamAPI_ISteamUser_GetSteamID",
            id(
                flat_user_steam_id as *const () as usize,
                flat_user_steam_id_old as *const () as usize,
            ),
        ),
        (
            "SteamAPI_ISteamGameServer_GetSteamID",
            id(
                flat_server_steam_id as *const () as usize,
                flat_server_steam_id_old as *const () as usize,
            ),
        ),
        (
            "SteamAPI_ISteamGameServer_CreateUnauthenticatedUserConnection",
            id(
                flat_unauthenticated as *const () as usize,
                flat_unauthenticated_old as *const () as usize,
            ),
        ),
        (
            "SteamAPI_ISteamMatchmaking_GetLobbyByIndex",
            id(
                flat_lobby_by_index as *const () as usize,
                flat_lobby_by_index_old as *const () as usize,
            ),
        ),
        (
            "SteamAPI_ISteamMatchmaking_GetLobbyMemberByIndex",
            id(
                flat_lobby_member as *const () as usize,
                flat_lobby_member_old as *const () as usize,
            ),
        ),
        (
            "SteamAPI_ISteamMatchmaking_GetLobbyOwner",
            id(
                flat_lobby_owner as *const () as usize,
                flat_lobby_owner_old as *const () as usize,
            ),
        ),
        (
            "SteamAPI_ISteamGameServer_GetPublicIP",
            if STATE.flat.public_ip_struct.load(Ordering::Relaxed) {
                flat_server_public_ip_struct as *const () as usize
            } else {
                flat_server_public_ip_u32 as *const () as usize
            },
        ),
    ]
}

/// Every accessor PeerParty swaps by name: the versioned flat ones (x64), the old
/// `SteamUser()`-style ones and the `SteamInternal_*` ones. The last two are inline-hooked
/// too; the swap covers a build whose export was too short to patch.
pub(super) fn accessor_swap(name: &str) -> Option<usize> {
    let internal: Option<usize> = match name {
        "SteamInternal_CreateInterface" => Some(detour_create as *const () as usize),
        "SteamInternal_FindOrCreateUserInterface" => Some(detour_find_user as *const () as usize),
        "SteamInternal_FindOrCreateGameServerInterface" => {
            Some(detour_find_server as *const () as usize)
        }
        "SteamInternal_ContextInit" => Some(detour_context_init as *const () as usize),
        _ => None,
    };
    if let Some(f) = internal {
        return self::internal(name).map(|_| f);
    }
    if STATE
        .flat
        .legacy
        .get()
        .is_some_and(|l| l.iter().any(|l| l.export == name))
    {
        return LEGACY_FNS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, f)| *f as usize);
    }
    let (found, base) = STATE.flat.accessors.get()?;
    let i = found.iter().position(|(n, ..)| n == name)?;
    Some(base + i * ACCESSOR_STUB)
}

crate::sys::ffi::ffi_fn! {
    /// Where accessor stub `i` goes: the real accessor, its object wrapped.
    extern "C" fn flat_call(i: usize) -> usize {
        let Some((_, real, version, server)) = STATE.flat.accessors.get().and_then(|(f, _)| f.get(i))
        else {
            return 0;
        };
        // SAFETY: `*real` is a resolved flat Steam API accessor export taking no arguments.
        let f: LegacyFn = unsafe { std::mem::transmute(*real) };
        // SAFETY: calls the real accessor to obtain its interface pointer for wrapping.
        wrap_as(unsafe { f() }, version, *server)
    }
}

/// One stub per flat accessor: `mov rcx, i; mov rax, flat_call; jmp rax` (x64), or
/// `push i; call flat_call; add esp, 4; ret` (x86, cdecl). Accessors take no arguments,
/// so rcx is free on x64, and flat_call returns straight to the caller.
pub(super) unsafe fn make_accessor_stubs(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    // SAFETY: emits valid accessor forwarding stubs into executable memory.
    unsafe {
        exec_block(n, ACCESSOR_STUB, |i| {
            let call = flat_call as *const () as usize;
            if cfg!(target_arch = "x86") {
                let mut c = vec![0x68];
                c.extend((i as u32).to_le_bytes());
                c.push(0xB8);
                c.extend((call as u32).to_le_bytes());
                c.extend([0xFF, 0xD0, 0x83, 0xC4, 0x04, 0xC3]);
                return c;
            }
            let mut c = vec![0x48, 0xB9];
            c.extend((i as u64).to_le_bytes());
            c.extend([0x48, 0xB8]);
            c.extend((call as u64).to_le_bytes());
            c.extend([0xFF, 0xE0]);
            c
        })
    }
}

/// Notes steam_api's flat accessors and methods, before the swap first resolves one.
/// A flat function takes its arguments as the C++ method it stands for does, `self` as
/// `this`, so the flat layer can be served by the stand-ins' own vtables: on x64 the
/// conventions are the same; on x86 a trampoline turns the cdecl call into a thiscall.
pub fn note_flat(exports: &[Export]) {
    let _ = STATE.flat.internal.set(
        INTERNAL_NAMES
            .iter()
            .filter_map(|n| {
                exports
                    .iter()
                    .find(|e| e.name == *n)
                    .map(|e| (*n, e.addr as usize))
            })
            .collect(),
    );
    let found: Vec<_> = exports
        .iter()
        .filter_map(|e| {
            flat_accessor(&e.name).map(|(v, s)| (e.name.clone(), e.addr as usize, v, s))
        })
        .filter(|(_, _, v, _)| layout(v).is_some())
        .collect();
    // SAFETY: `make_accessor_stubs` allocates executable stubs for `found.len()` accessors.
    let base = unsafe { make_accessor_stubs(found.len()) };
    if base != 0 {
        log!(
            "steam-lan flat accessors handing out stand-ins: {}",
            found.len()
        );
        let _ = STATE.flat.accessors.set((found, base));
    }
    let real: HashMap<String, usize> = exports
        .iter()
        .filter(|e| flat_interface(&e.name).is_some())
        .map(|e| (e.name.clone(), e.addr as usize))
        .collect();
    let methods: Vec<_> = exports
        .iter()
        .filter_map(|e| {
            flat_method(&e.name).map(|m| (e.name.clone(), e.addr as usize, m.to_string()))
        })
        .collect();
    // SAFETY: `make_flat_thunks` allocates executable trampolines for `methods.len()` methods.
    let base = unsafe { make_flat_thunks(methods.len()) };
    if base != 0 {
        log!(
            "steam-lan flat methods served by the stand-ins: {}",
            methods.len()
        );
        let _ = STATE.flat.methods.set((methods, base));
    }
    let class = returns_class_flat(exports.iter().map(|e| e.name.as_str()));
    STATE.flat.returns_class.store(class, Ordering::Relaxed);
    STATE.flat.public_ip_struct.store(
        public_ip_returns_struct(exports.iter().map(|e| e.name.as_str())),
        Ordering::Relaxed,
    );
    if class && exports.iter().any(|e| flat_interface(&e.name).is_some()) {
        log!(
            "steam-lan flat API without versioned accessors: its CSteamID returns may come through a hidden pointer before self or in a register; PeerParty's first such call finds out which"
        );
    }
    let _ = STATE.flat.real.set(real);
}

/// PeerParty's function for a flat accessor or method `name`, for the by-name swap.
pub fn flat_swap(name: &str) -> Option<usize> {
    if let Some(f) = accessor_swap(name) {
        log::throttled_key(("steam-lan resolve", name), 1, |_| {
            log!("steam-lan {name}: hands out PeerParty's stand-in");
        });
        return Some(f);
    }
    if let Some((_, f)) = adapters().into_iter().find(|(n, _)| *n == name) {
        return Some(f);
    }
    let (methods, base) = STATE.flat.methods.get()?;
    let i = methods.iter().position(|(n, ..)| n == name)?;
    Some(base + i * FLAT_THUNK)
}

/// Hooks the interface-handing exports of steam_api. Returns the addresses it patched,
/// for the logging pass to leave alone.
pub fn attach(base: usize, exports: &[Export]) -> Vec<usize> {
    let mut patched = Vec::new();
    let find = |n: &str| {
        exports
            .iter()
            .find(|e| e.name == n)
            .map(|e| e.addr as usize)
    };
    let unique = |n: &str, a: usize| -> bool {
        let others: Vec<&str> = exports
            .iter()
            .filter(|e| e.addr as usize == a && e.name != n)
            .map(|e| e.name.as_str())
            .collect();
        if others.is_empty() {
            return true;
        }
        let more = if others.len() > 4 {
            format!(", and {} more", others.len() - 4)
        } else {
            String::new()
        };
        log!(
            "steam-lan: {n}'s code is other exports' too ({}{more}): not hooked, since its hook would take their calls for its own",
            others
                .get(..others.len().min(4))
                .unwrap_or(&others)
                .join(", ")
        );
        false
    };
    if let Some(a) = find("SteamInternal_CreateInterface")
        .filter(|&a| unique("SteamInternal_CreateInterface", a))
        && arm(&DETOURS.create, a, detour_create as CreateFn)
    {
        patched.push(a);
    }
    if let Some(a) = find("SteamInternal_FindOrCreateUserInterface")
        .filter(|&a| unique("SteamInternal_FindOrCreateUserInterface", a))
        && arm(&DETOURS.find_user, a, detour_find_user as UserFn)
    {
        patched.push(a);
    }
    if let Some(a) = find("SteamInternal_FindOrCreateGameServerInterface")
        .filter(|&a| unique("SteamInternal_FindOrCreateGameServerInterface", a))
        && arm(&DETOURS.find_server, a, detour_find_server as UserFn)
    {
        patched.push(a);
    }
    if let Some(a) =
        find("SteamInternal_ContextInit").filter(|&a| unique("SteamInternal_ContextInit", a))
        && arm(
            &DETOURS.context_init,
            a,
            detour_context_init as ContextInitFn,
        )
    {
        patched.push(a);
    }
    let _ = STATE.flat.flat_all.set(
        exports
            .iter()
            .filter(|e| e.name.starts_with("SteamAPI_ISteam"))
            .map(|e| (e.name.clone(), e.addr as usize))
            .collect(),
    );
    // The old accessors take no version: it's the one this steam_api.dll was built
    // with, the only one of its family named in the image. A steam_api that names none
    // (one that keeps its version names some other way) still gets the hook: its
    // object's version is told from its vtable on the first call.
    // SAFETY: `base` is the loaded module base address passed to `attach`.
    let image = unsafe { data_sections(base) };
    let mut legacy = Vec::new();
    for (export, fam, f, server) in [
        (
            "SteamClient",
            "SteamClient",
            legacy_client as LegacyFn,
            false,
        ),
        ("SteamUser", "SteamUser", legacy_user as LegacyFn, false),
        (
            "SteamFriends",
            "SteamFriends",
            legacy_friends as LegacyFn,
            false,
        ),
        (
            "SteamMatchmaking",
            "SteamMatchMaking",
            legacy_matchmaking as LegacyFn,
            false,
        ),
        (
            "SteamNetworking",
            "SteamNetworking",
            legacy_networking as LegacyFn,
            false,
        ),
        (
            "SteamMatchmakingServers",
            "SteamMatchMakingServers",
            legacy_matchmaking_servers as LegacyFn,
            false,
        ),
        (
            "SteamGameServer",
            "SteamGameServer",
            legacy_game_server as LegacyFn,
            true,
        ),
        (
            "SteamGameServerNetworking",
            "SteamNetworking",
            legacy_game_server_networking as LegacyFn,
            true,
        ),
        ("SteamUtils", "SteamUtils", legacy_utils as LegacyFn, false),
        (
            "SteamGameServerUtils",
            "SteamUtils",
            legacy_game_server_utils as LegacyFn,
            true,
        ),
        (
            "SteamUserStats",
            "STEAMUSERSTATS_INTERFACE_VERSION",
            legacy_user_stats as LegacyFn,
            false,
        ),
        (
            "SteamApps",
            "STEAMAPPS_INTERFACE_VERSION",
            legacy_apps as LegacyFn,
            false,
        ),
        (
            "SteamUGC",
            "STEAMUGC_INTERFACE_VERSION",
            legacy_ugc as LegacyFn,
            false,
        ),
        (
            "SteamRemoteStorage",
            "STEAMREMOTESTORAGE_INTERFACE_VERSION",
            legacy_remote_storage as LegacyFn,
            false,
        ),
        (
            "SteamController",
            "SteamController",
            legacy_controller as LegacyFn,
            false,
        ),
    ] {
        let Some(a) = find(export) else { continue };
        let named = image.iter().filter_map(|s| newest_named(s, fam)).max();
        let hook = DetourSlot::new();
        let hooked = unique(export, a) && arm(&hook, a, f);
        if hooked {
            patched.push(a);
        }
        // Not hooked (too short or shared with other exports): the by-name swap still reaches it.
        legacy.push(Legacy {
            export,
            hook,
            addr: a,
            family: fam,
            named,
            seen: OnceLock::new(),
            server,
        });
    }
    // Which old accessors there are and how each is reached: a game that fetches its
    // interfaces through one PeerParty can't wrap plays on steam_api's own objects.
    if !legacy.is_empty() {
        let each: Vec<String> = legacy
            .iter()
            .map(|l| {
                let version = l
                    .named
                    .clone()
                    .unwrap_or_else(|| "version told from its object".into());
                let how = if l.hook.is_armed() {
                    ""
                } else {
                    ", not hooked: only by name"
                };
                format!("{} ({version}{how})", l.export)
            })
            .collect();
        log!("steam-lan old accessors: {}", each.join(", "));
    }
    let _ = STATE.flat.legacy.set(legacy);
    log!("steam-lan interface exports hooked: {}", patched.len());
    patched.extend(crate::steam::gs::attach(exports));
    patched
}

pub(super) fn arm<T>(slot: &DetourSlot<T>, addr: usize, detour: T) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    // SAFETY: Callers pass a resolved Steam API export address matching `T`.
    unsafe { slot.arm_at(addr, detour, "steam-lan", "detour") }
}

/// A module's readable, initialized, non-code sections (where its strings are): not the
/// code, and not the gaps between sections.
pub(super) unsafe fn data_sections(base: usize) -> Vec<&'static [u8]> {
    const CODE: u32 = 0x20; // IMAGE_SCN_CNT_CODE
    const INITIALIZED: u32 = 0x40; // IMAGE_SCN_CNT_INITIALIZED_DATA
    const EXECUTE: u32 = 0x2000_0000; // IMAGE_SCN_MEM_EXECUTE
    const READ: u32 = 0x4000_0000; // IMAGE_SCN_MEM_READ
    // SAFETY: caller passes a loaded PE module base; bounds checks constrain all offsets within `image_size`.
    unsafe {
        if base == 0 || *(base as *const u16) != 0x5a4d {
            return Vec::new();
        }
        let lfanew = *((base + 0x3c) as *const u32) as usize;
        if lfanew > 0x1000 || *((base + lfanew) as *const u32) != 0x4550 {
            return Vec::new();
        }
        let coff = lfanew + 4;
        let count = *((base + coff + 2) as *const u16) as usize;
        let opt_size = *((base + coff + 16) as *const u16) as usize;
        let opt = coff + 20;
        if opt_size < 60 {
            return Vec::new();
        }
        let image_size = *((base + opt + 56) as *const u32) as usize;
        let inside =
            |rva: usize, len: usize| rva.checked_add(len).is_some_and(|end| end <= image_size);
        if count > 96 {
            return Vec::new();
        }
        let Some(table_len) = count.checked_mul(40) else {
            return Vec::new();
        };
        let Some(first_off) = opt.checked_add(opt_size) else {
            return Vec::new();
        };
        if !inside(first_off, table_len) {
            return Vec::new();
        }
        let first = base + first_off;
        (0..count)
            .filter_map(|i| {
                let h = first + i * 40;
                let size = *((h + 8) as *const u32) as usize; // VirtualSize
                let rva = *((h + 12) as *const u32) as usize;
                let raw = *((h + 16) as *const u32) as usize; // SizeOfRawData
                let flags = *((h + 36) as *const u32);
                let data =
                    flags & INITIALIZED != 0 && flags & READ != 0 && flags & (CODE | EXECUTE) == 0;
                // Past SizeOfRawData a section is zeros: nothing to find there.
                let len = size.min(raw);
                if !data || len == 0 || !inside(rva, len) {
                    return None;
                }
                let start = base.checked_add(rva)?;
                start.checked_add(len)?;
                Some(std::slice::from_raw_parts(start as *const u8, len))
            })
            .collect()
    }
}

/// The highest "<family>NNN" string in `image`, e.g. "SteamFriends015". A match that
/// isn't one (too near the end, more digits) is skipped, not the end of the search.
pub(super) fn newest_named(image: &[u8], family: &str) -> Option<String> {
    let pat = family.as_bytes();
    let mut best: Option<String> = None;
    for i in memchr_all(image, pat) {
        let Some(digits) = image.get(i + pat.len()..i + pat.len() + 3) else {
            continue;
        };
        let end = image.get(i + pat.len() + 3).copied();
        if digits.iter().all(u8::is_ascii_digit) && end == Some(0) {
            let v = format!("{family}{}", String::from_utf8_lossy(digits));
            if layout(&v).is_some() && best.as_ref().is_none_or(|b| v > *b) {
                best = Some(v);
            }
        }
    }
    best
}

pub(super) fn memchr_all<'a>(hay: &'a [u8], needle: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    hay.windows(needle.len())
        .enumerate()
        .filter(move |(_, w)| *w == needle)
        .map(|(i, _)| i)
}
