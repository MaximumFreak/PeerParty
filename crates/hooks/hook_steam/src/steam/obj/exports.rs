use super::flat::*;
use super::netutils::*;
use super::*;

// ---- steam_api exports that hand out interfaces ----

pub(super) type CreateFn = unsafe extern "C" fn(*const c_char) -> usize;
pub(super) type UserFn = unsafe extern "C" fn(i32, *const c_char) -> usize;
pub(super) type ContextInitFn = unsafe extern "C" fn(usize) -> usize;
pub(super) type LegacyFn = unsafe extern "C" fn() -> usize;

/// An old accessor (`SteamMatchmaking()` and the rest): they take no version, so it's
/// the one steam_api names for its family, or else the one its object turns out to be.
pub(super) struct Legacy {
    pub(super) export: &'static str,
    /// Its inline hook, when one could go in.
    pub(super) hook: Option<GenericDetour<LegacyFn>>,
    pub(super) addr: usize,
    /// "SteamMatchMaking", as versions are named.
    pub(super) family: &'static str,
    /// The version steam_api names, if it names one.
    pub(super) named: Option<String>,
    /// Otherwise the version its object's vtable matches, worked out on the first call.
    pub(super) seen: OnceLock<Option<&'static str>>,
    pub(super) server: bool,
}
pub(super) const INTERNAL_NAMES: [&str; 4] = [
    "SteamInternal_CreateInterface",
    "SteamInternal_FindOrCreateUserInterface",
    "SteamInternal_FindOrCreateGameServerInterface",
    "SteamInternal_ContextInit",
];

pub(super) fn internal(name: &str) -> Option<usize> {
    STATE.flat.internal.get()?.get(name).copied()
}

pub(super) fn note_null_factory(export: &'static str, version: &str, enabled: bool) {
    if !enabled {
        return;
    }
    log::throttled_key(("steam-lan null-factory", export, version), 1, |_| {
        log!("steam-lan {export}({version:?}) returned null");
    });
}

pub(super) fn read_context_init_header(data: usize) -> Option<(usize, usize)> {
    let step = std::mem::size_of::<usize>();
    if data == 0 || !crate::sys::read::readable(data, 2 * step) {
        return None;
    }
    // SAFETY: `readable` verified 2 * size_of::<usize>() bytes starting at `data`.
    unsafe {
        let pfn = std::ptr::read_unaligned(data as *const usize);
        let counter = std::ptr::read_unaligned(data.wrapping_add(step) as *const usize);
        Some((pfn, counter))
    }
}

pub(super) fn should_log_context_init_bypass(state: &ObjState, enabled: bool) -> Option<u32> {
    if !enabled
        || state.wrapped_any.load(Ordering::Relaxed)
        || state.context_init_logged.load(Ordering::Relaxed)
    {
        return None;
    }
    let n = state.context_init_calls.fetch_add(1, Ordering::Relaxed) + 1;
    if n < 2 || state.context_init_logged.swap(true, Ordering::Relaxed) {
        return None;
    }
    Some(n)
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_create(version: *const c_char) -> usize {
        let real = match DETOURS.create.get() {
            // SAFETY: forwards to the original `SteamInternal_CreateInterface` detour target.
            Some(h) => unsafe { h.call(version) },
            None => match internal("SteamInternal_CreateInterface") {
                // SAFETY: calls the resolved `SteamInternal_CreateInterface` export with the same ABI.
                Some(f) => unsafe { std::mem::transmute::<usize, CreateFn>(f)(version) },
                None => return 0,
            },
        };
        let ver = crate::sys::read::cstr(version as usize).unwrap_or_default();
        if real == 0 {
            note_null_factory("SteamInternal_CreateInterface", &ver, crate::net::enabled());
            return 0;
        }
        wrap(real, &ver)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_find_user(user: i32, version: *const c_char) -> usize {
        let real = match DETOURS.find_user.get() {
            // SAFETY: forwards to the original `SteamInternal_FindOrCreateUserInterface` detour target.
            Some(h) => unsafe { h.call(user, version) },
            None => match internal("SteamInternal_FindOrCreateUserInterface") {
                // SAFETY: calls the resolved `SteamInternal_FindOrCreateUserInterface` export with the same ABI.
                Some(f) => unsafe { std::mem::transmute::<usize, UserFn>(f)(user, version) },
                None => return 0,
            },
        };
        let ver = crate::sys::read::cstr(version as usize).unwrap_or_default();
        if real == 0 {
            note_null_factory("SteamInternal_FindOrCreateUserInterface", &ver, crate::net::enabled());
            return 0;
        }
        wrap(real, &ver)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_find_server(user: i32, version: *const c_char) -> usize {
        let real = match DETOURS.find_server.get() {
            // SAFETY: forwards to the original `SteamInternal_FindOrCreateGameServerInterface` detour target.
            Some(h) => unsafe { h.call(user, version) },
            None => match internal("SteamInternal_FindOrCreateGameServerInterface") {
                // SAFETY: calls the resolved `SteamInternal_FindOrCreateGameServerInterface` export with the same ABI.
                Some(f) => unsafe { std::mem::transmute::<usize, UserFn>(f)(user, version) },
                None => return 0,
            },
        };
        let ver = crate::sys::read::cstr(version as usize).unwrap_or_default();
        if real == 0 {
            note_null_factory(
                "SteamInternal_FindOrCreateGameServerInterface",
                &ver,
                crate::net::enabled(),
            );
            return 0;
        }
        wrap_as(real, &ver, true)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_context_init(data: usize) -> usize {
        let call_real = |d: usize| -> usize {
            match DETOURS.context_init.get() {
                // SAFETY: forwards to the original `SteamInternal_ContextInit` detour target.
                Some(h) => unsafe { h.call(d) },
                None => match internal("SteamInternal_ContextInit") {
                    // SAFETY: calls the resolved `SteamInternal_ContextInit` export with the same ABI.
                    Some(f) => unsafe { std::mem::transmute::<usize, ContextInitFn>(f)(d) },
                    None => 0,
                },
            }
        };
        if STATE.wrapped_any.load(Ordering::Relaxed)
            || STATE.context_init_logged.load(Ordering::Relaxed)
        {
            return call_real(data);
        }
        let before = read_context_init_header(data);
        let ret = call_real(data);
        if let Some(n) = should_log_context_init_bypass(&STATE, crate::net::enabled()) {
            let after = read_context_init_header(data);
            let inline_ctx =
                data != 0 && ret == data.wrapping_add(2 * std::mem::size_of::<usize>());
            let (before_fn, before_counter) = before.unwrap_or((0, 0));
            let after_counter = after.map(|(_, c)| c).unwrap_or(0);
            log!(
                "steam-lan SteamInternal_ContextInit bypassed interface wrapping (call #{n}, data={data:#x}, ret={ret:#x}, inline_ctx={inline_ctx}, pfn={before_fn:#x}, counter={before_counter:#x}->{after_counter:#x})"
            );
        }
        ret
    }
}

macro_rules! legacy_accessors {
    ($( ($fn:ident, $export:literal) ),* $(,)?) => {
        $(
            crate::sys::ffi::ffi_fn! {
                pub(super) unsafe extern "C" fn $fn() -> usize {
                    let Some(l) = STATE
                        .flat
                        .legacy
                        .get()
                        .and_then(|l| l.iter().find(|l| l.export == $export))
                    else {
                        return 0;
                    };
                    let real = match &l.hook {
                        // SAFETY: forwards to the original legacy accessor detour target.
                        Some(h) => unsafe { h.call() },
                        // SAFETY: calls the resolved legacy accessor export with the same ABI.
                        None => unsafe { std::mem::transmute::<usize, LegacyFn>(l.addr)() },
                    };
                    match legacy_version(l, real) {
                        Some(version) => wrap_as(real, version, l.server),
                        None => real,
                    }
                }
            }
        )*

        /// The old accessors' stand-in functions, by export name, for the by-name swap.
        pub(super) const LEGACY_FNS: &[(&str, LegacyFn)] = &[
            $( ($export, $fn as LegacyFn), )*
        ];
    };
}

legacy_accessors! {
    (legacy_client, "SteamClient"),
    (legacy_user, "SteamUser"),
    (legacy_friends, "SteamFriends"),
    (legacy_matchmaking, "SteamMatchmaking"),
    (legacy_networking, "SteamNetworking"),
    (legacy_matchmaking_servers, "SteamMatchmakingServers"),
    (legacy_game_server, "SteamGameServer"),
    (legacy_game_server_networking, "SteamGameServerNetworking"),
    (legacy_utils, "SteamUtils"),
    (legacy_game_server_utils, "SteamGameServerUtils"),
    (legacy_user_stats, "SteamUserStats"),
    (legacy_apps, "SteamApps"),
    (legacy_ugc, "SteamUGC"),
    (legacy_remote_storage, "SteamRemoteStorage"),
    (legacy_controller, "SteamController"),
}

// ---- the flat API's accessors ----

pub(super) const ACCESSOR_STUB: usize = 32;

/// "SteamAPI_SteamUser_v023" -> ("SteamUser023", client),
/// "SteamAPI_SteamGameServerNetworkingSockets_SteamAPI_v012" -> ("SteamNetworkingSockets012", server).
pub(super) fn flat_accessor(name: &str) -> Option<(String, bool)> {
    let rest = name.strip_prefix("SteamAPI_Steam")?;
    let (base, digits) = rest.rsplit_once("_v")?;
    if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (family, server) = match base.strip_suffix("_SteamAPI").unwrap_or(base) {
        "User" => ("SteamUser", false),
        "Friends" => ("SteamFriends", false),
        "Matchmaking" => ("SteamMatchMaking", false),
        "MatchmakingServers" => ("SteamMatchMakingServers", false),
        "Networking" => ("SteamNetworking", false),
        "NetworkingSockets" => ("SteamNetworkingSockets", false),
        "NetworkingMessages" => ("SteamNetworkingMessages", false),
        "NetworkingUtils" => ("SteamNetworkingUtils", false),
        "Utils" => ("SteamUtils", false),
        "RemoteStorage" => ("STEAMREMOTESTORAGE_INTERFACE_VERSION", false),
        "Apps" => ("STEAMAPPS_INTERFACE_VERSION", false),
        "UserStats" => ("STEAMUSERSTATS_INTERFACE_VERSION", false),
        "UGC" => ("STEAMUGC_INTERFACE_VERSION", false),
        "Input" => ("SteamInput", false),
        "Controller" => ("SteamController", false),
        "GameServerUtils" => ("SteamUtils", true),
        "GameServer" => ("SteamGameServer", true),
        "GameServerNetworking" => ("SteamNetworking", true),
        "GameServerNetworkingSockets" => ("SteamNetworkingSockets", true),
        "GameServerNetworkingMessages" => ("SteamNetworkingMessages", true),
        _ => return None,
    };
    Some((format!("{family}{digits:0>3}"), server))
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

pub(super) const ID_UNKNOWN: u8 = 0;
pub(super) const ID_REGISTER: u8 = 1;
pub(super) const ID_CLASS: u8 = 2;

pub(crate) fn flat_returns_class() -> bool {
    match STATE.flat.id_abi.load(Ordering::Acquire) {
        ID_CLASS => true,
        ID_REGISTER => false,
        _ => STATE.flat.returns_class.load(Ordering::Relaxed),
    }
}

/// The SteamID from a flat function, through `class` (it takes the hidden pointer) or
/// `register`, as this build's flat API returns one. The first call tries `class` with
/// a decoy object for the hidden pointer (`probe_flat_id`): the hidden-pointer form
/// writes the SteamID into it, the register form takes it for `self` and calls the
/// decoy's method. Either way nothing is called on a wrong object, where the guess
/// from the export names crashed a build of the first flat API (it took the hidden
/// pointer for `self`). `arg_bytes`: the size of the arguments after `self`.
pub(crate) fn flat_id(
    arg_bytes: usize,
    class: &dyn Fn(*mut u64) -> u64,
    register: &dyn Fn() -> u64,
) -> u64 {
    let into = |class: &dyn Fn(*mut u64) -> u64| {
        let mut id = 0u64;
        let _ = class(&mut id);
        id
    };
    match STATE.flat.id_abi.load(Ordering::Acquire) {
        ID_CLASS => return into(class),
        ID_REGISTER => return register(),
        _ => {}
    }
    match probe_flat_id(arg_bytes, class) {
        Some(Probe::Class(id)) => id,
        Some(Probe::Register) => register(),
        None if flat_returns_class() => into(class),
        None => register(),
    }
}

pub(super) enum Probe {
    /// Through the hidden pointer: the SteamID it wrote.
    Class(u64),
    Register,
}

thread_local! {
    /// Prevents same-thread re-entrancy inside `probe_flat_id` without causing other
    /// threads to skip waiting for the in-flight probe.
    static PROBING_FLAT_ID: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) struct ProbingFlatIdGuard;
impl Drop for ProbingFlatIdGuard {
    fn drop(&mut self) {
        PROBING_FLAT_ID.with(|f| f.set(false));
    }
}

pub(super) struct ProbeSlotGuard;
impl Drop for ProbeSlotGuard {
    fn drop(&mut self) {
        STATE.flat.trying.store(false, Ordering::Release);
    }
}

/// Calls `class` with a decoy object for the hidden pointer and records which form the
/// flat function has. Concurrent callers on other threads wait on `STATE.flat.trying`
/// without holding a lock across external `steam_api` calls so they never fall back to an
/// unverified export-name guess while probing is in flight; same-thread re-entrancy or
/// missing executable memory returns `None`.
pub(super) fn probe_flat_id(arg_bytes: usize, class: &dyn Fn(*mut u64) -> u64) -> Option<Probe> {
    use Ordering::{Acquire, Relaxed, Release};
    if PROBING_FLAT_ID.with(|f| f.replace(true)) {
        return None;
    }
    let _reentry_guard = ProbingFlatIdGuard;
    while STATE
        .flat
        .trying
        .compare_exchange(false, true, Acquire, Relaxed)
        .is_err()
    {
        match STATE.flat.id_abi.load(Acquire) {
            ID_CLASS => {
                let mut id = 0u64;
                let _ = class(&mut id);
                return Some(Probe::Class(id));
            }
            ID_REGISTER => return Some(Probe::Register),
            _ => std::thread::yield_now(),
        }
    }
    let _slot_guard = ProbeSlotGuard;
    match STATE.flat.id_abi.load(Acquire) {
        ID_CLASS => {
            drop(_slot_guard);
            let mut id = 0u64;
            let _ = class(&mut id);
            return Some(Probe::Class(id));
        }
        ID_REGISTER => return Some(Probe::Register),
        _ => {}
    }
    let vt = decoy_vtable(arg_bytes)?;
    // Room for whatever a flat function reads of an object it takes for `self` beyond
    // its vtable before calling it.
    let mut decoy = [0usize; 16];
    decoy[0] = vt;
    // SAFETY: `decoy` is a 16-word local array, always at least 8 bytes for `read_unaligned::<u64>`.
    let before = unsafe { std::ptr::read_unaligned(decoy.as_ptr() as *const u64) };
    let decoy_ptr = decoy.as_mut_ptr() as *mut u64;
    STATE.flat.decoy_called.store(0, Relaxed);
    let ret = class(decoy_ptr);
    let called = STATE.flat.decoy_called.swap(0, Relaxed) != 0;
    // SAFETY: `decoy` is a 16-word local array, always at least 8 bytes for `read_unaligned::<u64>`.
    let after = unsafe { std::ptr::read_unaligned(decoy.as_ptr() as *const u64) };
    if called {
        STATE.flat.id_abi.store(ID_REGISTER, Release);
        log!(
            "steam-lan flat API: a CSteamID comes back in a register (the flat function took the decoy for self and called its method){}",
            if STATE.flat.returns_class.load(Relaxed) {
                "; not what the export names suggested"
            } else {
                ""
            }
        );
        return Some(Probe::Register);
    }
    if after != before {
        STATE.flat.id_abi.store(ID_CLASS, Release);
        log!(
            "steam-lan flat API: a CSteamID comes back through a hidden pointer before self (the flat function wrote it into the decoy){}",
            if STATE.flat.returns_class.load(Relaxed) {
                ""
            } else {
                "; not what the export names suggested"
            }
        );
        return Some(Probe::Class(after));
    }
    if ret != decoy_ptr as usize as u64 && ret != 0 {
        STATE.flat.id_abi.store(ID_REGISTER, Release);
        log!(
            "steam-lan flat API: a CSteamID comes back in a register (the flat function returned it directly without touching the decoy){}",
            if STATE.flat.returns_class.load(Relaxed) {
                "; not what the export names suggested"
            } else {
                ""
            }
        );
        return Some(Probe::Register);
    }
    // Neither: the function returned without calling or writing anything. Not
    // recorded, so the next call tries again; fall back to the export-name guess.
    crate::log_throttled!(3, |_| {
        log!(
            "steam-lan flat API: a CSteamID function neither wrote into the decoy nor called it; tried again on the next call"
        )
    });
    None
}

/// The decoy object's vtable: every slot the same method, which notes it was called,
/// writes an invalid SteamID through its hidden return pointer and returns it, popping
/// on x86 (thiscall) the hidden pointer and `arg_bytes` of arguments. One per size.
pub(super) fn decoy_vtable(arg_bytes: usize) -> Option<usize> {
    let mut tables = crate::sys::lock(&STATE.flat.decoy_tables);
    if let Some(&vt) = tables.get(&arg_bytes) {
        return Some(vt);
    }
    let flag = &STATE.flat.decoy_called as *const _ as usize;
    #[cfg(target_arch = "x86")]
    let code = {
        // mov byte [flag],1; mov eax,[esp+4]; mov dword [eax],0; mov dword [eax+4],0;
        // ret 4+arg_bytes
        let mut c = vec![0xC6, 0x05];
        c.extend((flag as u32).to_le_bytes());
        c.extend([
            0x01, 0x8B, 0x44, 0x24, 0x04, 0xC7, 0x00, 0, 0, 0, 0, 0xC7, 0x40, 0x04, 0, 0, 0, 0,
            0xC2,
        ]);
        c.extend(((4 + arg_bytes) as u16).to_le_bytes());
        c
    };
    #[cfg(not(target_arch = "x86"))]
    let code = {
        // mov rax,flag; mov byte [rax],1; mov qword [rdx],0; mov rax,rdx; ret
        let mut c = vec![0x48, 0xB8];
        c.extend((flag as u64).to_le_bytes());
        c.extend([
            0xC6, 0x00, 0x01, 0x48, 0xC7, 0x02, 0, 0, 0, 0, 0x48, 0x89, 0xD0, 0xC3,
        ]);
        let _ = arg_bytes;
        c
    };
    // SAFETY: emits the tiny decoy probe stub into executable memory.
    let method = unsafe { exec_block(1, 32, |_| code.clone()) };
    if method == 0 {
        return None;
    }
    let vt = Box::leak(Box::new([method; vtable::MAX_SLOTS])).as_ptr() as usize;
    tables.insert(arg_bytes, vt);
    Some(vt)
}

#[cfg(test)]
pub(super) fn forget_flat_id() {
    STATE.flat.id_abi.store(ID_UNKNOWN, Ordering::Relaxed);
}

/// Whether these export names are the older flat API's: none is a versioned accessor of
/// any interface.
pub(super) fn returns_class_flat<'a>(mut names: impl Iterator<Item = &'a str>) -> bool {
    !names.any(|n| {
        n.strip_prefix("SteamAPI_Steam")
            .and_then(|rest| rest.rsplit_once("_v"))
            .is_some_and(|(_, d)| {
                (1..=3).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit())
            })
    })
}

/// Whether the flat exports belong to SDK 1.47+ (SteamGameServer013+), where
/// ISteamGameServer::GetPublicIP returns SteamIPAddress_t instead of uint32.
pub(super) fn public_ip_returns_struct<'a>(mut names: impl Iterator<Item = &'a str>) -> bool {
    names.any(|n| {
        n == "SteamAPI_SteamIPAddress_t_IsSet"
            || n == "SteamAPI_ISteamGameServer_SetAdvertiseServerActive"
            || n.strip_prefix("SteamAPI_SteamGameServer_v")
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|v| v >= 13)
    })
}

/// PeerParty's function for a flat accessor or method `name`, for the by-name swap.
pub fn flat_swap(name: &str) -> Option<usize> {
    if let Some(f) = accessor_swap(name) {
        log::throttled_key(("steam-lan resolve", name), 1, |_| {
            log!("steam-lan {name}: hands out PeerParty's stand-in")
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
