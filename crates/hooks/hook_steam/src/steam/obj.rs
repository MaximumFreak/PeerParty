//! Steam's C++ interfaces on the LAN. Native games (and steam_api's own flat functions)
//! call Steam through interface objects: a vtable of virtual methods behind
//! `SteamInternal_CreateInterface`, `SteamInternal_FindOrCreateUserInterface` and the old
//! `SteamFriends()`-style exports. In a game started through PeerParty those hand out a stand-in object of
//! PeerParty's instead: its vtable runs PeerParty's code for the multiplayer methods
//! (lobbies, P2P, networking sockets and messages, friends, the local SteamID) and,
//! for every other slot, a four
//! instruction stub that swaps in the real object and jumps to the real method. So the
//! Steam keeps answering everything else, whatever the method's signature.
//!
//! The flat API's accessors (`SteamAPI_SteamUser_v023` and the rest) are swapped by name
//! too: a steam_api whose accessors don't go through
//! `SteamInternal_FindOrCreateUserInterface` would otherwise hand the flat functions its
//! own objects, and the stand-ins would never be in the path.
//!
//! Slot layouts per interface version come from the Steamworks headers (steamvt.rs). A
//! version PeerParty has no layout for is handed out unwrapped.
//!
//! A game server's interfaces (`SteamInternal_FindOrCreateGameServerInterface`, or
//! ISteamClient's getters on the server's pipe) get stand-ins of their own: its
//! ISteamGameServer, and an ISteamNetworking whose packets go to and from the server's
//! SteamID (steamgs.rs, steamp2p.rs).
//!
//! On x86 C++ methods are `thiscall` (`this` in ecx, callee pops); on x64 they're the
//! ordinary convention. MSVC returns a class such as CSteamID from a method through a
//! hidden pointer after `this`, so those methods take `ret: *mut u64` and return it.

pub(super) use peerparty_core::sync::RwLock;
pub(super) use peerparty_core::sync::traced::Mutex;
pub(super) use std::collections::{HashMap, HashSet};
pub(super) use std::ffi::c_char;
pub(super) use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
pub(super) use std::sync::{LazyLock, OnceLock};

pub(super) use crate::sys::detour::DetourSlot;
pub(super) use retour::GenericDetour;

pub(super) use crate::log;
pub(super) use crate::sys::hook::with_lock;
pub(super) use crate::sys::pe::Export;
pub(super) use crate::sys::vtable::{self, Names, exec_block, vmethod};

/// Invokes a C++ virtual method pointer `f` on `this` (x86 `thiscall`, x64 `C`).
macro_rules! call_vmethod {
    ($f:expr, $this:expr, fn($($t:ty),* $(,)?) $(-> $r:ty)? $(, $arg:expr)* $(,)?) => {{
        #[cfg(target_arch = "x86")]
        let f: unsafe extern "thiscall" fn(usize $(, $t)*) $(-> $r)? =
            // SAFETY: caller supplies a valid C++ vtable method pointer matching this signature.
            unsafe { std::mem::transmute($f) };
        #[cfg(not(target_arch = "x86"))]
        let f: unsafe extern "C" fn(usize $(, $t)*) $(-> $r)? =
            // SAFETY: caller supplies a valid C++ vtable method pointer matching this signature.
            unsafe { std::mem::transmute($f) };
        // SAFETY: caller supplies a valid `this` object pointer and ABI-compatible arguments.
        unsafe { f($this $(, $arg)*) }
    }};
}
pub(crate) use call_vmethod;

/// Calls the real object's method `name` for a stand-in `this`, or gives `default`
/// when this version has no such method.
macro_rules! call_real {
    ($this:expr, $name:expr, fn($($t:ty),*) -> $r:ty, $default:expr $(, $arg:expr)* $(,)?) => {{
        // SAFETY: caller passes a valid stand-in `this` pointer from a Steam interface call.
        match unsafe { $crate::steam::obj::real_method($this, $name) } {
            Some((real, f)) => $crate::steam::obj::call_vmethod!(f, real, fn($($t),*) -> $r $(, $arg)*),
            None => $default,
        }
    }};
}
pub(crate) use call_real;

/// Defines a `$vis fn $group() -> Vec<(&'static str, usize)>` registration table alongside
/// its `vmethod!` definitions, preserving literal `-> bool` for `vmethod!`'s ABI arm.
macro_rules! vtable_group {
    ($vis:vis fn $group:ident() { $($body:tt)* }) => {
        $crate::steam::obj::vtable_group!(@parse [$vis] $group [] $($body)*);
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]) => {
        $vis fn $group() -> Vec<(&'static str, usize)> {
            vec![$($entry,)*]
        }
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]
        $slot:literal => $target:ident; $($rest:tt)*
    ) => {
        $crate::steam::obj::vtable_group!(@parse [$vis] $group [$($entry,)* ($slot, $target as *const () as usize),] $($rest)*);
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]
        $(#[$m:meta])*
        $slot:literal $(| $alias:literal)* $mvis:vis fn $name:ident($($a:ident: $t:ty),* $(,)?) -> bool $body:block
        $($rest:tt)*
    ) => {
        $crate::sys::vtable::vmethod! { $(#[$m])* $mvis fn $name($($a: $t),*) -> bool $body }
        $crate::steam::obj::vtable_group!(@parse [$vis] $group
            [$($entry,)* ($slot, $name as *const () as usize), $(($alias, $name as *const () as usize),)*]
            $($rest)*
        );
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]
        $(#[$m:meta])*
        $slot:literal $(| $alias:literal)* $mvis:vis fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block
        $($rest:tt)*
    ) => {
        $crate::sys::vtable::vmethod! { $(#[$m])* $mvis fn $name($($a: $t),*) $(-> $r)? $body }
        $crate::steam::obj::vtable_group!(@parse [$vis] $group
            [$($entry,)* ($slot, $name as *const () as usize), $(($alias, $name as *const () as usize),)*]
            $($rest)*
        );
    };
}
pub(crate) use vtable_group;

/// Calls steam_api's flat function `$f` that returns a CSteamID, the way this build's
/// flat API returns one (`flat_id`): through a hidden pointer before `self`, or as a
/// plain number in a register. Gives the SteamID.
macro_rules! call_flat_id {
    ($f:expr, $self:expr $(, $a:expr => $t:ty)* $(,)?) => {{
        let f: usize = $f;
        let this: usize = $self;
        let class = |out: *mut u64| -> u64 {
            // SAFETY: caller supplies a valid flat Steam API function pointer matching the class-return ABI.
            let f: unsafe extern "C" fn(*mut u64, usize $(, $t)*) -> u64 = unsafe { std::mem::transmute(f) };
            // SAFETY: caller passes a valid `this` pointer, writable `out`, and ABI-compatible arguments.
            unsafe { f(out, this $(, $a)*) }
        };
        let register = || {
            // SAFETY: caller supplies a valid flat Steam API function pointer matching the register-return ABI.
            let f: unsafe extern "C" fn(usize $(, $t)*) -> u64 = unsafe { std::mem::transmute(f) };
            // SAFETY: caller passes a valid `this` pointer and ABI-compatible arguments.
            unsafe { f(this $(, $a)*) }
        };
        $crate::steam::obj::flat_id(0 $(+ std::mem::size_of::<$t>())*, &class, &register)
    }};
}
pub(crate) use call_flat_id;

/// The stand-in object. `real` sits right after the vtable pointer, where the
/// forwarding stubs read it.
#[repr(C)]
pub(super) struct Proxy {
    vtable: *const usize,
    real: usize,
    version: &'static str,
    /// A game server's interface.
    server: bool,
}

pub(super) fn init_proxies() -> Mutex<HashMap<(usize, bool), usize>> {
    Mutex::new("steam.obj.proxies", HashMap::new())
}

pub(super) fn init_seen() -> Mutex<HashMap<&'static str, (usize, &'static str)>> {
    Mutex::new("steam.obj.seen", HashMap::new())
}

pub(super) fn init_seen_passes() -> Mutex<HashSet<(usize, String)>> {
    Mutex::new("steam.obj.seen_passes", HashSet::new())
}

pub(super) fn init_decoy_tables() -> Mutex<HashMap<usize, usize>> {
    Mutex::new("steam.obj.tables", HashMap::new())
}

/// Detours armed on `SteamInternal_*` interface-factory exports.
pub(super) struct ObjDetours {
    create: DetourSlot<CreateFn>,
    find_user: DetourSlot<UserFn>,
    find_server: DetourSlot<UserFn>,
    context_init: DetourSlot<ContextInitFn>,
}

impl ObjDetours {
    const fn new() -> Self {
        Self {
            create: DetourSlot::new(),
            find_user: DetourSlot::new(),
            find_server: DetourSlot::new(),
            context_init: DetourSlot::new(),
        }
    }
}

pub(super) static DETOURS: ObjDetours = ObjDetours::new();

type AccessorTable = (Vec<(String, usize, String, bool)>, usize);
type MethodTable = (Vec<(String, usize, String)>, usize);
type SlotCache = RwLock<HashMap<usize, HashMap<String, Option<usize>>>>;

/// Flat API export tables, ABI detection atomics, and decoy-probe state.
pub(super) struct FlatApiState {
    legacy: OnceLock<Vec<Legacy>>,
    /// `steam_api`'s flat methods of every interface, by name: a `steam_api` that names no
    /// interface versions can still be told apart by them (`version_from_vtable`).
    flat_all: OnceLock<HashMap<String, usize>>,
    /// The `SteamInternal_*` accessors' own addresses, for calls that reach the detours
    /// through the by-name swap when the inline hook couldn't go in (an export too short to
    /// patch).
    internal: OnceLock<HashMap<&'static str, usize>>,
    /// The flat accessors `steam_api` exports and their executable stub block.
    accessors: OnceLock<AccessorTable>,
    /// The flat methods of the interfaces PeerParty stands in for and their trampoline block.
    methods: OnceLock<MethodTable>,
    /// Every flat method of those interfaces, by name, for the adapters' fallbacks.
    real: OnceLock<HashMap<String, usize>>,
    /// Export-name guess for whether flat CSteamID functions declare the class (hidden
    /// return pointer before `self`) rather than a plain u64 in a register.
    returns_class: AtomicBool,
    /// Whether `SteamAPI_ISteamGameServer_GetPublicIP` returns a 20-byte `SteamIPAddress_t`
    /// through a hidden pointer before `self` (SDK 1.47+, SteamGameServer013+).
    public_ip_struct: AtomicBool,
    /// How this build's flat functions were seen to return a CSteamID (`ID_*`).
    id_abi: AtomicU8,
    /// Set by the decoy object's methods during `probe_flat_id`.
    decoy_called: AtomicU8,
    /// Serializes `probe_flat_id` without holding a lock across external `steam_api` calls,
    /// so concurrent callers wait for the probed ABI instead of falling back to the guess.
    trying: AtomicBool,
    /// Cached decoy vtables keyed by `arg_bytes`.
    decoy_tables: LazyLock<Mutex<HashMap<usize, usize>>>,
}

impl FlatApiState {
    const fn new() -> Self {
        Self {
            legacy: OnceLock::new(),
            flat_all: OnceLock::new(),
            internal: OnceLock::new(),
            accessors: OnceLock::new(),
            methods: OnceLock::new(),
            real: OnceLock::new(),
            returns_class: AtomicBool::new(false),
            public_ip_struct: AtomicBool::new(false),
            id_abi: AtomicU8::new(ID_UNKNOWN),
            decoy_called: AtomicU8::new(0),
            trying: AtomicBool::new(false),
            decoy_tables: LazyLock::new(init_decoy_tables),
        }
    }
}

/// Process-global Steam C++ interface stand-in, vtable-slot cache, and flat-API state.
///
/// # Lock ordering
/// Never invert these edges or hold any lock across calls into `steam_api` or game code:
/// 1. `proxies` (`"steam.obj.proxies"`) -> `reals` (write lock): `wrap_as_if` inserts into
///    both under `proxies` so each `(real, server)` pair maps to a single stand-in.
/// 2. `seen` (`"steam.obj.seen"`): acquired independently after releasing `proxies`/`reals`
///    in `wrap_as_if`, and released before acquiring `proxies` in `seen()`.
/// 3. `flat.decoy_tables` (`"steam.obj.tables"`): leaf lock acquired inside `decoy_vtable`
///    and released before calling into `steam_api`.
/// 4. `reals` (read lock), `slots` (RwLock), and `seen_passes` (`"steam.obj.seen_passes"`):
///    leaf locks on hot paths; never nested with other locks (`passed_on` drops `reals`
///    before locking `seen_passes`).
pub(super) struct ObjState {
    /// `(real object, for the game server)` -> stand-in, so a game asking twice gets the
    /// same object.
    proxies: LazyLock<Mutex<HashMap<(usize, bool), usize>>>,
    /// stand-in -> real. Read-locked on every call through a stand-in so game threads
    /// never wait on each other there.
    reals: LazyLock<RwLock<HashMap<usize, usize>>>,
    /// Real objects by family ("SteamUser"), first seen, for PeerParty's own calls.
    seen: LazyLock<Mutex<HashMap<&'static str, (usize, &'static str)>>>,
    /// Deduplicates one-time `passed_on` logs by `(version_ptr ^ server, method)`.
    seen_passes: LazyLock<Mutex<HashSet<(usize, String)>>>,
    /// Cached `slot(version, name)` lookups keyed by `version.as_ptr() as usize`.
    slots: LazyLock<SlotCache>,
    /// Whether at least one Steam interface has been wrapped by a stand-in proxy.
    wrapped_any: AtomicBool,
    /// Number of `SteamInternal_ContextInit` calls observed while no interface is wrapped.
    context_init_calls: AtomicU32,
    /// Whether the one-time `SteamInternal_ContextInit` bypass diagnostic has been logged.
    context_init_logged: AtomicBool,
    flat: FlatApiState,
}

impl ObjState {
    const fn new() -> Self {
        Self {
            proxies: LazyLock::new(init_proxies),
            reals: LazyLock::new(RwLock::default),
            seen: LazyLock::new(init_seen),
            seen_passes: LazyLock::new(init_seen_passes),
            slots: LazyLock::new(RwLock::default),
            wrapped_any: AtomicBool::new(false),
            context_init_calls: AtomicU32::new(0),
            context_init_logged: AtomicBool::new(false),
            flat: FlatApiState::new(),
        }
    }

    /// Resets mutable proxy/cache/ABI-probe state for clean test isolation.
    #[cfg(test)]
    fn reset(&self) {
        {
            let mut proxies = crate::steam::lock_sdk(&self.proxies, "steam.obj.proxies");
            proxies.clear();
            self.reals.write().clear();
        }
        crate::steam::lock_sdk(&self.seen, "steam.obj.seen").clear();
        crate::steam::lock_sdk(&self.seen_passes, "steam.obj.seen_passes").clear();
        self.slots.write().clear();
        self.wrapped_any.store(false, Ordering::Relaxed);
        self.context_init_calls.store(0, Ordering::Relaxed);
        self.context_init_logged.store(false, Ordering::Relaxed);
        self.flat.returns_class.store(false, Ordering::Relaxed);
        self.flat.public_ip_struct.store(false, Ordering::Relaxed);
        self.flat.id_abi.store(ID_UNKNOWN, Ordering::Relaxed);
        self.flat.decoy_called.store(0, Ordering::Relaxed);
        crate::sys::lock(&self.flat.decoy_tables).clear();
    }
}

pub(super) static STATE: ObjState = ObjState::new();

/// "SteamMatchMaking009" -> "SteamMatchMaking".
pub(super) fn family(version: &str) -> &str {
    version.trim_end_matches(|c: char| c.is_ascii_digit())
}

/// Every version PeerParty has a layout for.
pub(crate) fn tables() -> impl Iterator<Item = (&'static str, Names)> {
    crate::steam::vt::tables().map(|(v, ix)| (*v, Names::new(crate::steam::vt::NAMES, ix)))
}

pub(crate) fn layout(version: &str) -> Option<(&'static str, Names)> {
    tables().find(|(v, _)| *v == version)
}

/// Returns the number of vtable slots in `version`'s layout, if known.
#[cfg(feature = "test-util")]
pub fn layout_len(version: &str) -> Option<usize> {
    layout(version).map(|(_, names)| names.len())
}

/// The slot of `name` in `version`, when it has the newest signature. An overloaded
/// method's slots share a name: `name@N` is the Nth of them (from 0, in vtable order).
pub fn slot(version: &str, name: &str) -> Option<usize> {
    let names = layout(version)?.1;
    match name
        .rsplit_once('@')
        .and_then(|(n, k)| Some((n, k.parse::<usize>().ok()?)))
    {
        Some((n, k)) => names
            .iter()
            .enumerate()
            .filter(|(_, x)| **x == n)
            .nth(k)
            .map(|(i, _)| i),
        None => names.iter().position(|n| *n == name).or_else(|| {
            let alt = SAME_CALL.iter().find(|(n, _)| *n == name)?.1;
            names.iter().position(|n| *n == alt)
        }),
    }
}

/// Older shapes that differ from the newest only in how a header spelled a type (the
/// friend flags as `EFriendFlags`, now `int`): the same call, so the newest name finds
/// them too.
pub(super) const SAME_CALL: &[(&str, &str)] = &[
    ("GetFriendCount", "GetFriendCount~1"),
    ("HasFriend", "HasFriend~2"),
];

/// PeerParty's methods for an interface version, for a client or the game server.
pub(super) fn overrides(family: &str, version: &str, server: bool) -> Vec<(&'static str, usize)> {
    match family {
        "SteamNetworking" if server => crate::steam::p2p::server_networking(),
        "SteamGameServer" => crate::steam::gs::server(),
        "SteamMatchMakingServers" => crate::steam::gs::browser(),
        "SteamClient" => client(),
        "SteamUser" => crate::steam::p2p::user(),
        "SteamFriends" => crate::steam::lan::friends(),
        "SteamMatchMaking" => crate::steam::mm::matchmaking(),
        "SteamNetworking" => crate::steam::p2p::networking(),
        "SteamNetworkingSockets" => crate::steam::gns::sockets(version),
        "SteamNetworkingMessages" => crate::steam::gns::messages(),
        "SteamNetworkingUtils" => crate::steam::gns::utils(),
        "SteamUtils" => crate::steam::utils(),
        "SteamInput" | "SteamController" => crate::steam::lan::input(),
        "STEAMUSERSTATS_INTERFACE_VERSION" if !server => crate::steam::own::user_stats(),
        "STEAMAPPS_INTERFACE_VERSION" if !server => crate::steam::own::apps(),
        "STEAMUGC_INTERFACE_VERSION" if !server => crate::steam::own::ugc(),
        "STEAMREMOTESTORAGE_INTERFACE_VERSION" if !server => crate::steam::remote::remote_storage(),
        _ => Vec::new(),
    }
}

/// The stand-in for `real`, or `real` itself for an interface PeerParty leaves alone.
pub fn wrap(real: usize, version: &str) -> usize {
    wrap_as(real, version, false)
}

/// `wrap` for a client's interface or (`server`) the game server's.
pub fn wrap_as(real: usize, version: &str, server: bool) -> usize {
    wrap_as_if(real, version, server, crate::net::enabled())
}

/// Test helper that wraps `real` for `version` as a client interface regardless of [`crate::net::enabled`].
#[cfg(any(test, feature = "test-util"))]
pub fn wrap_for_test(real: usize, version: &str) -> usize {
    wrap_as_if(real, version, false, true)
}

pub(super) fn wrap_as_if(real: usize, version: &str, server: bool, active: bool) -> usize {
    if real == 0 || !active {
        return real;
    }
    if STATE.reals.read().contains_key(&real) {
        return real;
    }
    if let Some(p) =
        crate::steam::lock_sdk(&STATE.proxies, "steam.obj.proxies").get(&(real, server))
    {
        return *p;
    }
    let fam = family(version);
    let mine = overrides(fam, version, server);
    if mine.is_empty() {
        return real;
    }
    let Some((version, names)) = layout(version) else {
        log::throttled_key(("steam-lan unknown", &version), 1, |_| {
            log!("steam-lan {version}: no layout known, left as is");
        });
        return real;
    };
    // How many slots of each name came before: an overload's `name@N` (see `slot`).
    let mut before: HashMap<&str, usize> = HashMap::new();
    let note = noted(fam, server).then_some(note_forwarded as vtable::Note);
    let Some((vtable, ours)) = vtable::build_noted(
        names.len(),
        |i| {
            let n = *names.get(i)?;
            let k = before.entry(n).or_insert(0);
            let nth = format!("{n}@{k}");
            *k += 1;
            mine.iter()
                .find(|(m, _)| *m == nth)
                .or_else(|| mine.iter().find(|(m, _)| *m == n))
                .map(|(_, f)| *f)
        },
        note,
    ) else {
        return real;
    };
    let proxy = {
        // Another thread may have wrapped the same object meanwhile: check under the
        // lock before leaking so the losing thread never leaks a Proxy.
        let mut proxies = crate::steam::lock_sdk(&STATE.proxies, "steam.obj.proxies");
        if let Some(p) = proxies.get(&(real, server)) {
            return *p;
        }
        let proxy = Box::leak(Box::new(Proxy {
            vtable,
            real,
            version,
            server,
        })) as *const Proxy as usize;
        proxies.insert((real, server), proxy);
        STATE.reals.write().insert(proxy, real);
        STATE.wrapped_any.store(true, Ordering::Relaxed);
        proxy
    };
    if !server {
        crate::steam::lock_sdk(&STATE.seen, "steam.obj.seen")
            .entry(family(version))
            .or_insert((real, version));
    }
    log!(
        "steam-lan {version}{}: peerparty answers {ours} of its {} methods",
        if server { " (game server)" } else { "" },
        names.len()
    );
    proxy
}

/// Whether the game's first call to each method a stand-in leaves to steam_api goes in
/// the log: every game server interface, and a player's interfaces for networking,
/// sign-in and matchmaking. Those are where a game hosting or joining waits on Steam
/// (a listen server that gives up, a join that never starts), and a call PeerParty
/// doesn't answer is otherwise invisible: its stub jumps straight to steam_api.
pub(super) fn noted(family: &str, server: bool) -> bool {
    server
        || matches!(
            family,
            "SteamUser"
                | "SteamMatchMaking"
                | "SteamMatchMakingServers"
                | "SteamNetworking"
                | "SteamNetworkingSockets"
                | "SteamNetworkingMessages"
                | "SteamNetworkingUtils"
        )
}

crate::sys::ffi::ffi_fn! {
    /// A noting stub's first call into slot `slot` of stand-in `this`: logged once, then the
    /// slot forwards straight to steam_api like any other (`vtable::forwarded`).
    unsafe extern "C" fn note_forwarded(this: usize, slot: usize) {
        let _ = std::panic::catch_unwind(|| {
            if !STATE.reals.read().contains_key(&this) {
                return;
            }
            // SAFETY: `this` is a registered stand-in key in `STATE.reals`, which only stores leaked `Proxy` allocations.
            let proxy = unsafe { &*(this as *const Proxy) };
            let name = layout(proxy.version).and_then(|(_, n)| n.get(slot).copied()).unwrap_or("?");
            log!(
                "steam-lan {}{}: the game calls {name} (slot {slot}), which PeerParty leaves to steam_api (its first call; later ones aren't logged)",
                proxy.version,
                if proxy.server { " (game server)" } else { "" }
            );
            // SAFETY: `proxy.vtable` was built by `vtable::build_noted` and `slot` is the stub's own slot index.
            unsafe { vtable::forwarded(proxy.vtable, slot) };
        });
    }
}

/// A method PeerParty answers that passed this call on to steam_api (`why`): logged the
/// first time for each stand-in version and method, as `note_forwarded` does for the
/// methods it doesn't answer at all.
pub fn passed_on(this: usize, method: &str, why: impl FnOnce() -> String) {
    let (version, server) = if STATE.reals.read().contains_key(&this) {
        // SAFETY: `this` is a registered stand-in key in `STATE.reals`, which only stores leaked `Proxy` allocations.
        let p = unsafe { &*(this as *const Proxy) };
        (p.version, p.server)
    } else {
        ("?", false)
    };
    if !crate::steam::lock_sdk(&STATE.seen_passes, "steam.obj.seen_passes").insert((
        version.as_ptr() as usize ^ server as usize,
        method.to_string(),
    )) {
        return;
    }
    log!(
        "steam-lan {version}{}: {method} left to steam_api: {} (the first such call; later ones aren't logged)",
        if server { " (game server)" } else { "" },
        why()
    );
}

/// Whether `p` is one of PeerParty's stand-ins.
pub fn is_stand_in(p: usize) -> bool {
    STATE.reals.read().contains_key(&p)
}

/// The interface versions PeerParty has handed out stand-ins for, sorted, for the log
/// when there's nothing to invite to.
pub fn stand_ins() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = STATE
        .reals
        .read()
        .keys()
        // SAFETY: every key in `STATE.reals` is a leaked `Proxy` pointer.
        .map(|p| unsafe { (*(*p as *const Proxy)).version })
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// What the log says about Steam when there's nothing to invite to: the stand-ins the
/// game was handed, and whether matchmaking (where lobbies are made) is among them.
pub fn invite_diagnosis() -> String {
    let have = stand_ins();
    let lobbies = have.iter().any(|v| family(v) == "SteamMatchMaking");
    format!(
        "steam stand-ins handed out: {}{}",
        if have.is_empty() {
            "none".to_string()
        } else {
            have.join(", ")
        },
        if lobbies {
            ""
        } else {
            " (none for matchmaking: a lobby the game makes doesn't reach PeerParty)"
        }
    )
}

/// The real object behind a stand-in (anything else comes back as is).
pub fn unwrap(p: usize) -> usize {
    STATE.reals.read().get(&p).copied().unwrap_or(p)
}

/// (real object, real method) for a stand-in's method `name`.
///
/// # Safety
/// If `this` is registered in `STATE.reals`, it must point to a live `Proxy` whose `real`
/// object has a valid vtable pointer.
pub unsafe fn real_method(this: usize, name: &str) -> Option<(usize, usize)> {
    if !STATE.reals.read().contains_key(&this) {
        return None;
    }
    // SAFETY: `this` is a registered stand-in key in `STATE.reals`, which only stores leaked `Proxy` allocations.
    let proxy = unsafe { &*(this as *const Proxy) };
    // Exact signature match only: `call_real!` callers hard-code the expected ABI, so
    // they must never fall back to an older `~N`-suffixed slot with different arguments.
    let i = slot(proxy.version, name)?;
    // SAFETY: `proxy.real` is a valid C++ interface object whose first pointer is its vtable.
    let vtable = unsafe { *(proxy.real as *const *const usize) };
    // SAFETY: `slot` returned an in-bounds slot index for `proxy.version`.
    Some((proxy.real, unsafe { *vtable.add(i) }))
}

/// Whether `this` is one of our stand-ins for a game server's interface (one the game
/// fetched on the game server's pipe, or through the game server's accessors).
pub fn is_server(this: usize) -> bool {
    // SAFETY: every key in `STATE.reals` is a leaked `Proxy` pointer.
    STATE.reals.read().contains_key(&this) && unsafe { (*(this as *const Proxy)).server }
}

/// A real interface the game has fetched (family "SteamUser"), as its stand-in, for
/// PeerParty's own calls into it.
pub fn seen(family: &str) -> Option<usize> {
    let (real, _) = *crate::steam::lock_sdk(&STATE.seen, "steam.obj.seen").get(family)?;
    crate::steam::lock_sdk(&STATE.proxies, "steam.obj.proxies")
        .get(&(real, false))
        .copied()
}

mod exports;
mod flat;
mod netutils;
mod rtti;
#[cfg(test)]
mod tests;

use exports::{ContextInitFn, CreateFn, ID_UNKNOWN, Legacy, UserFn};

pub(crate) use exports::{flat_id, flat_returns_class};
pub use exports::{flat_swap, note_flat};
pub use netutils::attach;

// ---- ISteamClient: hands out stand-ins ----

macro_rules! client_getters {
    ($( ($fn:ident, $name:literal) ),* $(,)?) => {
        $(
            vmethod! {
                fn $fn(this: usize, user: i32, pipe: i32, version: *const c_char) -> usize {
                    let real = call_real!(this, $name, fn(i32, i32, *const c_char) -> usize, 0, user, pipe, version);
                    // On the game server's pipe, it's the server's interface.
                    let server = crate::steam::gs::for_server(pipe, $name) || $name == "GetISteamGameServer";
                    wrap_as(real, &crate::sys::read::cstr(version as usize).unwrap_or_default(), server)
                }
            }
        )*

        fn client() -> Vec<(&'static str, usize)> {
            vec![
                $( ($name, $fn as *const () as usize), )*
                ("GetISteamUtils", get_utils as *const () as usize),
            ]
        }
    };
}

client_getters! {
    (get_user, "GetISteamUser"),
    (get_friends, "GetISteamFriends"),
    (get_matchmaking, "GetISteamMatchmaking"),
    (get_matchmaking_servers, "GetISteamMatchmakingServers"),
    (get_networking, "GetISteamNetworking"),
    (get_game_server, "GetISteamGameServer"),
    (get_generic, "GetISteamGenericInterface"),
    (get_user_stats, "GetISteamUserStats"),
    (get_apps, "GetISteamApps"),
    (get_ugc, "GetISteamUGC"),
    (get_remote_storage, "GetISteamRemoteStorage"),
    (get_controller, "GetISteamController"),
    (get_input, "GetISteamInput"),
}

vmethod! {
    /// ISteamUtils takes only the pipe: the game server's pipe gets the server's.
    fn get_utils(this: usize, pipe: i32, version: *const c_char) -> usize {
        let real = call_real!(this, "GetISteamUtils", fn(i32, *const c_char) -> usize, 0, pipe, version);
        let server = crate::steam::gs::for_server(pipe, "GetISteamUtils");
        wrap_as(real, &crate::sys::read::cstr(version as usize).unwrap_or_default(), server)
    }
}
