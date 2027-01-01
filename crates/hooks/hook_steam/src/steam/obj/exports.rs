use super::rtti;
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
    pub(super) hook: DetourSlot<LegacyFn>,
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

macro_rules! finish_factory {
    ($symbol:literal, $real:expr, $version:expr, $wrap:expr) => {{
        let real = $real;
        let ver = crate::sys::read::cstr($version as usize).unwrap_or_default();
        if real == 0 {
            note_null_factory($symbol, &ver, crate::net::enabled());
            return 0;
        }
        $wrap(real, &ver)
    }};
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
        finish_factory!("SteamInternal_CreateInterface", real, version, wrap)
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
        finish_factory!(
            "SteamInternal_FindOrCreateUserInterface",
            real,
            version,
            wrap
        )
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
        finish_factory!(
            "SteamInternal_FindOrCreateGameServerInterface",
            real,
            version,
            |r, v| wrap_as(r, v, true)
        )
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
                    let real = match l.hook.get() {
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
        );
    });
    None
}

/// Static zeroed `CSteamID` slot returned by the Win64 decoy probe stub so MSVC `steam_api64`
/// wrappers that execute `mov rax, [rax]` on the returned `CSteamID*` never dereference null.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) static DECOY_ZERO: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The decoy object's vtable: every slot the same method, which notes it was called and
/// returns zero (on x86 thiscall, also writing an invalid SteamID through its hidden return
/// pointer and popping the hidden pointer and `arg_bytes` of arguments). One per size.
/// On Win64, returns a static zeroed `CSteamID` pointer without dereferencing `rdx` so both
/// MSVC `steam_api64` wrappers (which do `mov rax, [rax]`) and callers without an sret pointer
/// stay safe. On other non-x86 targets, returns zero without dereferencing `rdx`.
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
    #[cfg(all(windows, target_arch = "x86_64"))]
    let code = {
        let zero = &DECOY_ZERO as *const std::sync::atomic::AtomicU64 as u64;
        // mov rax,flag; mov byte [rax],1; mov rax,zero; ret
        let mut c = vec![0x48, 0xB8];
        c.extend((flag as u64).to_le_bytes());
        c.extend([0xC6, 0x00, 0x01, 0x48, 0xB8]);
        c.extend(zero.to_le_bytes());
        c.push(0xC3);
        let _ = arg_bytes;
        c
    };
    #[cfg(all(not(target_arch = "x86"), not(all(windows, target_arch = "x86_64"))))]
    let code = {
        // mov rax,flag; mov byte [rax],1; xor eax,eax; ret
        let mut c = vec![0x48, 0xB8];
        c.extend((flag as u64).to_le_bytes());
        c.extend([0xC6, 0x00, 0x01, 0x31, 0xC0, 0xC3]);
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

/// The version an old accessor's object `real` is: the one steam_api names, else the
/// one its vtable matches (once, logged).
pub(super) fn legacy_version(l: &Legacy, real: usize) -> Option<&str> {
    if real == 0 {
        return l.named.as_deref();
    }
    *l.seen.get_or_init(|| {
        // The object's own class says it best: a steam_api that holds several versions'
        // names, or none, still builds each version as a class of its own.
        let rtti = version_from_rtti(real, l.family);
        if let Ok(v) = rtti {
            log!(
                "steam-lan {}: its object's class is {v}'s, so it's taken as {v}",
                l.export
            );
            return Some(v);
        }
        if let Some(v) = l.named.as_deref().and_then(layout).map(|(v, _)| v) {
            return Some(v);
        }
        let flat = STATE.flat.flat_all.get();
        let v = flat.and_then(|flat| {
            // SAFETY: every pointer read is guarded by `crate::sys::read::readable`.
            version_from_vtable(l.family, flat, |i| unsafe {
                if !crate::sys::read::readable(real, size_of::<usize>()) {
                    return None;
                }
                let vt = (real as *const usize).read_unaligned();
                let p = vt.checked_add(i.checked_mul(size_of::<usize>())?)?;
                crate::sys::read::readable(p, size_of::<usize>())
                    .then(|| (p as *const usize).read_unaligned())
            })
        });
        if let Some(v) = v {
            log!(
                "steam-lan {}: its object's methods are steam_api's own in {v}'s order, so it's taken as {v}",
                l.export
            );
            return Some(v);
        }
        let why = rtti.err().map(|e| e.to_string()).unwrap_or_default();
        log!(
            "steam-lan {}: can't tell which {} version its object is ({why}), so it's left as is",
            l.export,
            l.family
        );
        None
    })
}

/// The family a class name's stem stands for: "SteamMatchmaking" (from
/// "SteamMatchmaking9", "ISteamMatchmaking009", "CSteamMatchmaking009").
pub(super) fn family_of_class(stem: &str) -> Option<&'static str> {
    let stem = stem
        .strip_prefix('I')
        .or_else(|| stem.strip_prefix('C'))
        .filter(|s| s.starts_with("Steam"))
        .unwrap_or(stem);
    Some(match stem.to_ascii_lowercase().as_str() {
        "steamclient" => "SteamClient",
        "steamuser" => "SteamUser",
        "steamfriends" => "SteamFriends",
        "steammatchmaking" => "SteamMatchMaking",
        "steammatchmakingservers" => "SteamMatchMakingServers",
        "steamnetworking" => "SteamNetworking",
        "steamgameserver" => "SteamGameServer",
        "steamutils" => "SteamUtils",
        "steamuserstats" => "STEAMUSERSTATS_INTERFACE_VERSION",
        "steamapps" => "STEAMAPPS_INTERFACE_VERSION",
        "steamugc" => "STEAMUGC_INTERFACE_VERSION",
        "steamremotestorage" => "STEAMREMOTESTORAGE_INTERFACE_VERSION",
        "steamcontroller" => "SteamController",
        _ => return None,
    })
}

/// The interface version a decorated MSVC class name (".?AVSteamMatchmaking9@@") stands
/// for, when it names one of PeerParty's layouts.
pub(super) fn version_of_class(decorated: &str) -> Option<&'static str> {
    let name = decorated
        .strip_prefix(".?AV")
        .or_else(|| decorated.strip_prefix(".?AU"))?;
    let name = name.split('@').next()?;
    let digits_at = name.find(|c: char| c.is_ascii_digit())?;
    let (stem, digits) = name.split_at(digits_at);
    if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let family = family_of_class(stem)?;
    layout(&format!("{family}{digits:0>3}")).map(|(v, _)| v)
}

#[derive(Debug, thiserror::Error)]
pub(super) enum RttiVersionError {
    #[error("no MSVC RTTI behind its vtable")]
    NoRtti,
    #[error("its class ({class}) names no {family} version")]
    NoMatchingFamily { class: String, family: String },
    #[error("its classes name {0}")]
    AmbiguousClasses(String),
    #[error("its class is {version}'s, but its vtable has {got} methods, not {want}")]
    VtableLenMismatch {
        version: &'static str,
        got: usize,
        want: usize,
    },
}

/// The version of `family` an MSVC-built object says it is: its class's name, or a base
/// class's, from the RTTI beside its vtable ("SteamMatchmaking9" is SteamMatchMaking009).
/// Taken only when exactly one version of `family` is named, and, where the vtable's end
/// can be seen (the next vtable's RTTI), when its length is that version's.
pub(super) fn version_from_rtti(
    real: usize,
    family: &str,
) -> Result<&'static str, RttiVersionError> {
    // SAFETY: `rtti::class_names` guards every pointer dereference with `readable` checks.
    let names = unsafe { rtti::class_names(real) }.ok_or(RttiVersionError::NoRtti)?;
    let mut found: Vec<&'static str> = names
        .iter()
        .filter_map(|n| version_of_class(n))
        .filter(|v| self::family(v) == family)
        .collect();
    found.sort_unstable();
    found.dedup();
    let v = match found.as_slice() {
        [v] => *v,
        [] => {
            return Err(RttiVersionError::NoMatchingFamily {
                class: names.first().map_or("?", |n| n.as_str()).to_string(),
                family: family.to_string(),
            });
        }
        many => return Err(RttiVersionError::AmbiguousClasses(many.join(", "))),
    };
    let want = layout(v).map_or(0, |(_, n)| n.len());
    // SAFETY: `rtti::vtable_len` guards every pointer dereference with `readable` checks.
    match unsafe { rtti::vtable_len(real) } {
        Some(n) if n != want => Err(RttiVersionError::VtableLenMismatch {
            version: v,
            got: n,
            want,
        }),
        _ => Ok(v),
    }
}

/// steam_api's flat-function prefix for a version family's methods.
pub(super) fn flat_iface(family: &str) -> Option<&'static str> {
    Some(match family {
        "SteamClient" => "ISteamClient",
        "SteamUser" => "ISteamUser",
        "SteamFriends" => "ISteamFriends",
        "SteamMatchMaking" => "ISteamMatchmaking",
        "SteamMatchMakingServers" => "ISteamMatchmakingServers",
        "SteamNetworking" => "ISteamNetworking",
        "SteamGameServer" => "ISteamGameServer",
        "SteamUtils" => "ISteamUtils",
        "STEAMUSERSTATS_INTERFACE_VERSION" => "ISteamUserStats",
        "STEAMAPPS_INTERFACE_VERSION" => "ISteamApps",
        "STEAMUGC_INTERFACE_VERSION" => "ISteamUGC",
        "STEAMREMOTESTORAGE_INTERFACE_VERSION" => "ISteamRemoteStorage",
        "SteamController" => "ISteamController",
        _ => return None,
    })
}

/// The version of `family` whose slot order an object's vtable follows, for a
/// steam_api whose objects' vtables hold the very functions it exports flat (slot i is
/// `SteamAPI_ISteamMatchmaking_CreateLobby` where the version has CreateLobby). `slot(i)`
/// reads the object's slot i (None past readable memory). A version counts when most of
/// the slots it has a flat function for hold that function; the best one wins, and of
/// equals the oldest (whose changed signatures are forwarded, not served). None when
/// none counts: a steam_api whose flat functions only call into its objects (Steam's)
/// leaves the object as is.
pub(super) fn version_from_vtable(
    family: &str,
    flat: &HashMap<String, usize>,
    slot: impl Fn(usize) -> Option<usize>,
) -> Option<&'static str> {
    let iface = flat_iface(family)?;
    let mut best: Option<(i64, &'static str)> = None;
    for (v, names) in tables().filter(|(v, _)| self::family(v) == family) {
        let (mut hit, mut miss) = (0i64, 0i64);
        for (i, n) in names.iter().enumerate() {
            let method = n.split('~').next().unwrap_or(n);
            let Some(&f) = flat.get(&format!("SteamAPI_{iface}_{method}")) else {
                continue;
            };
            if slot(i) == Some(f) {
                hit += 1;
            } else {
                miss += 1;
            }
        }
        if hit >= 3 && hit > miss && best.is_none_or(|(s, _)| hit - miss > s) {
            best = Some((hit - miss, v));
        }
    }
    best.map(|(_, v)| v)
}
