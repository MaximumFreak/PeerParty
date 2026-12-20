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

use peerparty_core::sync::RwLock;
use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{LazyLock, OnceLock};

use crate::sys::detour::DetourSlot;
use retour::GenericDetour;

use crate::log;
use crate::sys::hook::with_lock;
use crate::sys::pe::Export;
use crate::sys::vtable::{self, Names, exec_block, vmethod};

/// Invokes a C++ virtual method pointer `f` on `this` (x86 `thiscall`, x64 `C`).
macro_rules! call_vmethod {
    ($f:expr, $this:expr, fn($($t:ty),* $(,)?) $(-> $r:ty)? $(, $arg:expr)* $(,)?) => {{
        #[cfg(target_arch = "x86")]
        let f: unsafe extern "thiscall" fn(usize $(, $t)*) $(-> $r)? =
            unsafe { std::mem::transmute($f) };
        #[cfg(not(target_arch = "x86"))]
        let f: unsafe extern "C" fn(usize $(, $t)*) $(-> $r)? =
            unsafe { std::mem::transmute($f) };
        unsafe { f($this $(, $arg)*) }
    }};
}
pub(crate) use call_vmethod;

/// Calls the real object's method `name` for a stand-in `this`, or gives `default`
/// when this version has no such method.
macro_rules! call_real {
    ($this:expr, $name:expr, fn($($t:ty),*) -> $r:ty, $default:expr $(, $arg:expr)* $(,)?) => {{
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
        $slot:literal $(| $alias:literal)* fn $name:ident($($a:ident: $t:ty),* $(,)?) -> bool $body:block
        $($rest:tt)*
    ) => {
        $crate::sys::vtable::vmethod! { $(#[$m])* fn $name($($a: $t),*) -> bool $body }
        $crate::steam::obj::vtable_group!(@parse [$vis] $group
            [$($entry,)* ($slot, $name as *const () as usize), $(($alias, $name as *const () as usize),)*]
            $($rest)*
        );
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]
        $(#[$m:meta])*
        $slot:literal $(| $alias:literal)* fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block
        $($rest:tt)*
    ) => {
        $crate::sys::vtable::vmethod! { $(#[$m])* fn $name($($a: $t),*) $(-> $r)? $body }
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
            let f: unsafe extern "C" fn(*mut u64, usize $(, $t)*) -> u64 = unsafe { std::mem::transmute(f) };
            unsafe { f(out, this $(, $a)*) }
        };
        let register = || {
            let f: unsafe extern "C" fn(usize $(, $t)*) -> u64 = unsafe { std::mem::transmute(f) };
            unsafe { f(this $(, $a)*) }
        };
        $crate::steam::obj::flat_id(0 $(+ std::mem::size_of::<$t>())*, &class, &register)
    }};
}
pub(crate) use call_flat_id;

/// The stand-in object. `real` sits right after the vtable pointer, where the
/// forwarding stubs read it.
#[repr(C)]
struct Proxy {
    vtable: *const usize,
    real: usize,
    version: &'static str,
    /// A game server's interface.
    server: bool,
}

fn init_proxies() -> Mutex<HashMap<(usize, bool), usize>> {
    Mutex::new("steam.obj.proxies", HashMap::new())
}

fn init_seen() -> Mutex<HashMap<&'static str, (usize, &'static str)>> {
    Mutex::new("steam.obj.seen", HashMap::new())
}

fn init_seen_passes() -> Mutex<HashSet<(usize, String)>> {
    Mutex::new("steam.obj.seen_passes", HashSet::new())
}

fn init_decoy_tables() -> Mutex<HashMap<usize, usize>> {
    Mutex::new("steam.obj.tables", HashMap::new())
}

/// Detours armed on `SteamInternal_*` interface-factory exports.
struct ObjDetours {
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

static DETOURS: ObjDetours = ObjDetours::new();

/// Flat API export tables, ABI detection atomics, and decoy-probe state.
struct FlatApiState {
    legacy: OnceLock<Vec<Legacy>>,
    /// `steam_api`'s flat methods of every interface, by name: a `steam_api` that names no
    /// interface versions can still be told apart by them (`version_from_vtable`).
    flat_all: OnceLock<HashMap<String, usize>>,
    /// The `SteamInternal_*` accessors' own addresses, for calls that reach the detours
    /// through the by-name swap when the inline hook couldn't go in (an export too short to
    /// patch).
    internal: OnceLock<HashMap<&'static str, usize>>,
    /// The flat accessors `steam_api` exports and their executable stub block.
    accessors: OnceLock<(Vec<(String, usize, String, bool)>, usize)>,
    /// The flat methods of the interfaces PeerParty stands in for and their trampoline block.
    methods: OnceLock<(Vec<(String, usize, String)>, usize)>,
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
struct ObjState {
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
    slots: LazyLock<RwLock<HashMap<usize, HashMap<String, Option<usize>>>>>,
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

static STATE: ObjState = ObjState::new();

/// "SteamMatchMaking009" -> "SteamMatchMaking".
fn family(version: &str) -> &str {
    version.trim_end_matches(|c: char| c.is_ascii_digit())
}

/// Every version PeerParty has a layout for.
pub(crate) fn tables() -> impl Iterator<Item = (&'static str, Names)> {
    crate::steam::vt::TABLES
        .iter()
        .map(|(v, ix)| (*v, Names::new(crate::steam::vt::NAMES, ix)))
}

pub(crate) fn layout(version: &str) -> Option<(&'static str, Names)> {
    tables().find(|(v, _)| *v == version)
}

/// The slot of `name` in `version`, when it has the newest signature. An overloaded
/// method's slots share a name: `name@N` is the Nth of them (from 0, in vtable order).
#[cfg(feature = "test-util")]
pub fn layout_len(version: &str) -> Option<usize> {
    layout(version).map(|(_, names)| names.len())
}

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
const SAME_CALL: &[(&str, &str)] = &[
    ("GetFriendCount", "GetFriendCount~1"),
    ("HasFriend", "HasFriend~2"),
];

/// PeerParty's methods for an interface version, for a client or the game server.
fn overrides(family: &str, version: &str, server: bool) -> Vec<(&'static str, usize)> {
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

#[cfg(any(test, feature = "test-util"))]
pub fn wrap_for_test(real: usize, version: &str) -> usize {
    wrap_as_if(real, version, false, true)
}

fn wrap_as_if(real: usize, version: &str, server: bool, active: bool) -> usize {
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
            log!("steam-lan {version}: no layout known, left as is")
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
    let proxy = Box::leak(Box::new(Proxy {
        vtable,
        real,
        version,
        server,
    })) as *const Proxy as usize;
    {
        // Another thread may have wrapped the same object meanwhile: the game must get
        // one stand-in per object, so the first one in stays (this one goes unused).
        let mut proxies = crate::steam::lock_sdk(&STATE.proxies, "steam.obj.proxies");
        if let Some(p) = proxies.get(&(real, server)) {
            return *p;
        }
        proxies.insert((real, server), proxy);
        STATE.reals.write().insert(proxy, real);
        STATE.wrapped_any.store(true, Ordering::Relaxed);
    }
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
fn noted(family: &str, server: bool) -> bool {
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
            let proxy = unsafe { &*(this as *const Proxy) };
            let name = layout(proxy.version).and_then(|(_, n)| n.get(slot).copied()).unwrap_or("?");
            log!(
                "steam-lan {}{}: the game calls {name} (slot {slot}), which PeerParty leaves to steam_api (its first call; later ones aren't logged)",
                proxy.version,
                if proxy.server { " (game server)" } else { "" }
            );
            unsafe { vtable::forwarded(proxy.vtable, slot) };
        });
    }
}

/// A method PeerParty answers that passed this call on to steam_api (`why`): logged the
/// first time for each stand-in version and method, as `note_forwarded` does for the
/// methods it doesn't answer at all.
pub fn passed_on(this: usize, method: &str, why: impl FnOnce() -> String) {
    let (version, server) = if STATE.reals.read().contains_key(&this) {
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
pub unsafe fn real_method(this: usize, name: &str) -> Option<(usize, usize)> {
    if !STATE.reals.read().contains_key(&this) {
        return None;
    }
    let proxy = unsafe { &*(this as *const Proxy) };
    // Exact signature match only: `call_real!` callers hard-code the expected ABI, so
    // they must never fall back to an older `~N`-suffixed slot with different arguments.
    let i = slot(proxy.version, name)?;
    let vtable = unsafe { *(proxy.real as *const *const usize) };
    Some((proxy.real, unsafe { *vtable.add(i) }))
}

/// Whether `this` is one of our stand-ins for a game server's interface (one the game
/// fetched on the game server's pipe, or through the game server's accessors).
pub fn is_server(this: usize) -> bool {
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

// ---- steam_api exports that hand out interfaces ----

type CreateFn = unsafe extern "C" fn(*const c_char) -> usize;
type UserFn = unsafe extern "C" fn(i32, *const c_char) -> usize;
type ContextInitFn = unsafe extern "C" fn(usize) -> usize;
type LegacyFn = unsafe extern "C" fn() -> usize;

/// An old accessor (`SteamMatchmaking()` and the rest): they take no version, so it's
/// the one steam_api names for its family, or else the one its object turns out to be.
struct Legacy {
    export: &'static str,
    /// Its inline hook, when one could go in.
    hook: Option<GenericDetour<LegacyFn>>,
    addr: usize,
    /// "SteamMatchMaking", as versions are named.
    family: &'static str,
    /// The version steam_api names, if it names one.
    named: Option<String>,
    /// Otherwise the version its object's vtable matches, worked out on the first call.
    seen: OnceLock<Option<&'static str>>,
    server: bool,
}
const INTERNAL_NAMES: [&str; 4] = [
    "SteamInternal_CreateInterface",
    "SteamInternal_FindOrCreateUserInterface",
    "SteamInternal_FindOrCreateGameServerInterface",
    "SteamInternal_ContextInit",
];

fn internal(name: &str) -> Option<usize> {
    STATE.flat.internal.get()?.get(name).copied()
}

fn note_null_factory(export: &'static str, version: &str, enabled: bool) {
    if !enabled {
        return;
    }
    log::throttled_key(("steam-lan null-factory", export, version), 1, |_| {
        log!("steam-lan {export}({version:?}) returned null");
    });
}

fn read_context_init_header(data: usize) -> Option<(usize, usize)> {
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

fn should_log_context_init_bypass(state: &ObjState, enabled: bool) -> Option<u32> {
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
    unsafe extern "C" fn detour_create(version: *const c_char) -> usize {
        let real = match DETOURS.create.get() {
            Some(h) => unsafe { h.call(version) },
            None => match internal("SteamInternal_CreateInterface") {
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
    unsafe extern "C" fn detour_find_user(user: i32, version: *const c_char) -> usize {
        let real = match DETOURS.find_user.get() {
            Some(h) => unsafe { h.call(user, version) },
            None => match internal("SteamInternal_FindOrCreateUserInterface") {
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
    unsafe extern "C" fn detour_find_server(user: i32, version: *const c_char) -> usize {
        let real = match DETOURS.find_server.get() {
            Some(h) => unsafe { h.call(user, version) },
            None => match internal("SteamInternal_FindOrCreateGameServerInterface") {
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
    unsafe extern "C" fn detour_context_init(data: usize) -> usize {
        let call_real = |d: usize| -> usize {
            match DETOURS.context_init.get() {
                Some(h) => unsafe { h.call(d) },
                None => match internal("SteamInternal_ContextInit") {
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
                unsafe extern "C" fn $fn() -> usize {
                    let Some(l) = STATE
                        .flat
                        .legacy
                        .get()
                        .and_then(|l| l.iter().find(|l| l.export == $export))
                    else {
                        return 0;
                    };
                    let real = match &l.hook {
                        Some(h) => unsafe { h.call() },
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
        const LEGACY_FNS: &[(&str, LegacyFn)] = &[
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

const ACCESSOR_STUB: usize = 32;

/// "SteamAPI_SteamUser_v023" -> ("SteamUser023", client),
/// "SteamAPI_SteamGameServerNetworkingSockets_SteamAPI_v012" -> ("SteamNetworkingSockets012", server).
fn flat_accessor(name: &str) -> Option<(String, bool)> {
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

const ID_UNKNOWN: u8 = 0;
const ID_REGISTER: u8 = 1;
const ID_CLASS: u8 = 2;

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

enum Probe {
    /// Through the hidden pointer: the SteamID it wrote.
    Class(u64),
    Register,
}

thread_local! {
    /// Prevents same-thread re-entrancy inside `probe_flat_id` without causing other
    /// threads to skip waiting for the in-flight probe.
    static PROBING_FLAT_ID: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct ProbingFlatIdGuard;
impl Drop for ProbingFlatIdGuard {
    fn drop(&mut self) {
        PROBING_FLAT_ID.with(|f| f.set(false));
    }
}

struct ProbeSlotGuard;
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
fn probe_flat_id(arg_bytes: usize, class: &dyn Fn(*mut u64) -> u64) -> Option<Probe> {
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
    let before = unsafe { std::ptr::read_unaligned(decoy.as_ptr() as *const u64) };
    let decoy_ptr = decoy.as_mut_ptr() as *mut u64;
    STATE.flat.decoy_called.store(0, Relaxed);
    let ret = class(decoy_ptr);
    let called = STATE.flat.decoy_called.swap(0, Relaxed) != 0;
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
fn decoy_vtable(arg_bytes: usize) -> Option<usize> {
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
    let method = unsafe { exec_block(1, 32, |_| code.clone()) };
    if method == 0 {
        return None;
    }
    let vt = Box::leak(Box::new([method; vtable::MAX_SLOTS])).as_ptr() as usize;
    tables.insert(arg_bytes, vt);
    Some(vt)
}

#[cfg(test)]
fn forget_flat_id() {
    STATE.flat.id_abi.store(ID_UNKNOWN, Ordering::Relaxed);
}

/// Whether these export names are the older flat API's: none is a versioned accessor of
/// any interface.
fn returns_class_flat<'a>(mut names: impl Iterator<Item = &'a str>) -> bool {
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
fn public_ip_returns_struct<'a>(mut names: impl Iterator<Item = &'a str>) -> bool {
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

// ---- the flat API's methods ----

const FLAT_THUNK: usize = 112;

/// Methods that return a class or struct by value (a CSteamID, a SteamIPAddress_t, an
/// Input*ActionData_t / InputMotionData_t). The C++ method returns it through a hidden
/// pointer after `this`; the flat function in a register, or through a hidden pointer
/// before `self`. A trampoline can't bridge that: PeerParty's own get adapters
/// (`adapters`), the rest stay with steam_api's flat function.
const RETURNS_CLASS: &[&str] = &[
    "GetSteamID",
    "GetFriendByIndex",
    "GetClanByIndex",
    "GetClanOwner",
    "GetClanOfficerByIndex",
    "GetChatMemberByIndex",
    "GetCoplayFriend",
    "GetFriendFromSourceByIndex",
    "GetLobbyByIndex",
    "GetLobbyMemberByIndex",
    "GetLobbyOwner",
    "CreateUnauthenticatedUserConnection",
    "GetPublicIP",
    "GetAppOwner",
    "GetDigitalActionData",
    "GetAnalogActionData",
    "GetMotionData",
];

/// "SteamAPI_ISteamUser_GetSteamID" -> ("SteamUser", "GetSteamID"), for the interfaces
/// PeerParty stands in for.
fn flat_interface(name: &str) -> Option<(&str, &str)> {
    let (iface, method) = name.strip_prefix("SteamAPI_I")?.split_once('_')?;
    let ours = matches!(
        iface,
        "SteamUser"
            | "SteamFriends"
            | "SteamMatchmaking"
            | "SteamMatchmakingServers"
            | "SteamNetworking"
            | "SteamNetworkingSockets"
            | "SteamNetworkingMessages"
            | "SteamNetworkingUtils"
            | "SteamGameServer"
            | "SteamClient"
            | "SteamUtils"
            | "SteamRemoteStorage"
            | "SteamApps"
            | "SteamUserStats"
            | "SteamUGC"
            | "SteamInput"
            | "SteamController"
    );
    (ours && !method.is_empty()).then_some((iface, method))
}

/// The C++ method a flat function can be trampolined to.
fn flat_method(name: &str) -> Option<&str> {
    flat_interface(name)
        .map(|(_, m)| m)
        .filter(|m| !RETURNS_CLASS.contains(m))
}

/// The stand-in's own method `name` (PeerParty's, or the stub to the real one), when
/// `this` is a stand-in whose version has that method.
unsafe fn member(this: usize, name: &str) -> Option<usize> {
    if !STATE.reals.read().contains_key(&this) {
        return None;
    }
    let proxy = unsafe { &*(this as *const Proxy) };
    let i = stand_in_slot(proxy.version, name)?;
    Some(unsafe { *proxy.vtable.add(i) })
}

/// Fallback for flat API calls into an older interface version whose vtable entry carries
/// an arity suffix (`Method~N`) because a newer SDK later changed the signature. Matches
/// only when there is a single `{name}~<digits>` slot so overloaded methods are never
/// mis-dispatched.
fn unique_suffixed_slot(version: &str, name: &str) -> Option<usize> {
    let names = layout(version)?.1;
    let mut matches = names.iter().enumerate().filter(|(_, entry)| {
        entry
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('~'))
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    });
    let (idx, _) = matches.next()?;
    matches.next().is_none().then_some(idx)
}

fn resolve_stand_in_slot(version: &str, name: &str) -> Option<usize> {
    let find = |n: &str| slot(version, n).or_else(|| unique_suffixed_slot(version, n));
    find(name).or_else(|| name.strip_suffix("_DEPRECATED").and_then(find))
}

/// `slot` for a stand-in's version (one of vt.rs's own strings), remembered: every flat
/// API call through a stand-in asks, and `slot` searches the tables by name.
fn stand_in_slot(version: &'static str, name: &str) -> Option<usize> {
    let key = version.as_ptr() as usize;
    if let Some(&i) = STATE.slots.read().get(&key).and_then(|m| m.get(name)) {
        return i;
    }
    let i = resolve_stand_in_slot(version, name);
    STATE
        .slots
        .write()
        .entry(key)
        .or_default()
        .insert(name.to_string(), i);
    i
}

crate::sys::ffi::ffi_fn! {
    /// Where flat method `i` goes for `self`: the stand-in's own method, as Valve's flat
    /// functions call it; else steam_api's own flat function, with the real object written
    /// back over the `self` the trampoline saved.
    #[cfg(not(target_arch = "x86"))]
    extern "C" fn flat_target(this: usize, i: usize, saved_this: *mut usize) -> usize {
        let Some((methods, _)) = STATE.flat.methods.get() else {
            return 0;
        };
        let Some((_, real, method)) = methods.get(i) else {
            return 0;
        };
        if let Some(f) = unsafe { member(this, method) } {
            return f;
        }
        if !saved_this.is_null() {
            unsafe { *saved_this = unwrap(this) };
        }
        *real
    }
}

crate::sys::ffi::ffi_fn! {
    /// x86: as `flat_target`, with whether the target is the stand-in's (thiscall) method
    /// in the high half, else steam_api's own (cdecl) flat function.
    #[cfg(target_arch = "x86")]
    extern "C" fn flat_target32(this: usize, i: usize, saved_this: *mut usize) -> u64 {
        let Some((methods, _)) = STATE.flat.methods.get() else {
            return 0;
        };
        let Some((_, real, method)) = methods.get(i) else {
            return 0;
        };
        if let Some(f) = unsafe { member(this, method) } {
            return 1 << 32 | f as u64;
        }
        if !saved_this.is_null() {
            unsafe { *saved_this = unwrap(this) };
        }
        *real as u64
    }
}

/// x86: a flat function is cdecl (`self` and the arguments on the stack, the caller pops)
/// and the C++ method thiscall (`this` in ecx, the method pops its arguments). The
/// trampoline asks `flat_target32(self, i, &self)`; for steam_api's own function it
/// jumps there with the real object in `self`; for the stand-in's method it copies the
/// stack arguments (as many as any Steam method has), calls it with `this` in ecx and
/// puts the stack back itself, however much the method popped.
#[cfg(target_arch = "x86")]
unsafe fn make_flat_thunks(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    const ARGS: u8 = 24; // dwords copied
    unsafe {
        exec_block(n, FLAT_THUNK, |i| {
            // push ebp; mov ebp,esp; lea eax,[ebp+8]; push eax; push i; push dword [ebp+8]
            let mut c: Vec<u8> = vec![0x55, 0x89, 0xE5, 0x8D, 0x45, 0x08, 0x50, 0x68];
            c.extend((i as u32).to_le_bytes());
            c.extend([0xFF, 0x75, 0x08]);
            // mov eax, flat_target32; call eax; add esp,12; test edx,edx; jnz member
            c.push(0xB8);
            c.extend((flat_target32 as *const () as usize as u32).to_le_bytes());
            c.extend([0xFF, 0xD0, 0x83, 0xC4, 0x0C, 0x85, 0xD2, 0x75, 0x05]);
            // steam_api's own: mov esp,ebp; pop ebp; jmp eax
            c.extend([0x89, 0xEC, 0x5D, 0xFF, 0xE0]);
            // member: push esi; push edi; sub esp,ARGS*4; lea esi,[ebp+12]; mov edi,esp;
            // mov ecx,ARGS; rep movsd; mov ecx,[ebp+8]; call eax
            c.extend([
                0x56,
                0x57,
                0x83,
                0xEC,
                ARGS * 4,
                0x8D,
                0x75,
                0x0C,
                0x89,
                0xE7,
                0xB9,
            ]);
            c.extend((ARGS as u32).to_le_bytes());
            c.extend([0xF3, 0xA5, 0x8B, 0x4D, 0x08, 0xFF, 0xD0]);
            // lea esp,[ebp-8]; pop edi; pop esi; pop ebp; ret (eax, edx and st0 kept)
            c.extend([0x8D, 0x65, 0xF8, 0x5F, 0x5E, 0x5D, 0xC3]);
            c
        })
    }
}

/// One trampoline per flat method: keep the argument registers (rcx, rdx, r8, r9,
/// xmm0-3), ask `flat_target(self, i, &saved self)` where to go, restore, jump there.
/// Stack arguments and the caller's shadow space are untouched.
#[cfg(not(target_arch = "x86"))]
unsafe fn make_flat_thunks(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let xmm = [(0x44u8, 0x20u8), (0x4C, 0x30), (0x54, 0x40), (0x5C, 0x50)];
    unsafe {
        exec_block(n, FLAT_THUNK, |i| {
            // push rcx; push rdx; push r8; push r9; sub rsp,0x68 (aligned for the call)
            let mut c: Vec<u8> = vec![0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x48, 0x83, 0xEC, 0x68];
            // movdqu [rsp+0x20..0x50], xmm0-3
            for (r, off) in xmm {
                c.extend([0xF3, 0x0F, 0x7F, r, 0x24, off]);
            }
            // mov rdx, i; lea r8, [rsp+0x80] (the saved rcx); mov rax, flat_target; call rax
            c.extend([0x48, 0xBA]);
            c.extend((i as u64).to_le_bytes());
            c.extend([0x4C, 0x8D, 0x84, 0x24, 0x80, 0x00, 0x00, 0x00]);
            c.extend([0x48, 0xB8]);
            c.extend((flat_target as *const () as usize as u64).to_le_bytes());
            c.extend([0xFF, 0xD0]);
            for (r, off) in xmm {
                c.extend([0xF3, 0x0F, 0x6F, r, 0x24, off]);
            }
            // add rsp,0x68; pop r9; pop r8; pop rdx; pop rcx; jmp rax
            c.extend([
                0x48, 0x83, 0xC4, 0x68, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0xFF, 0xE0,
            ]);
            c
        })
    }
}

/// A flat method PeerParty answers that returns a CSteamID: the stand-in's method with
/// its hidden return pointer, the value handed back in a register; else steam_api's own
/// flat function with the real object. `$old` is the same for the older flat API, whose
/// callers pass a hidden return pointer before `self`.
macro_rules! flat_returns_id {
    ($fn:ident, $old:ident, $flat:literal, $method:literal $(, $a:ident: $t:ty)*) => {
        crate::sys::ffi::ffi_fn! {
            unsafe extern "C" fn $old(out: *mut u64, this: usize $(, $a: $t)*) -> *mut u64 {
                let id = unsafe { $fn(this $(, $a)*) };
                if !out.is_null() {
                    unsafe { out.write_unaligned(id) };
                }
                out
            }
        }

        crate::sys::ffi::ffi_fn! {
            unsafe extern "C" fn $fn(this: usize $(, $a: $t)*) -> u64 {
                if let Some(f) = unsafe { member(this, $method) } {
                    let mut id = 0u64;
                    call_vmethod!(f, this, fn(*mut u64 $(, $t)*) -> *mut u64, &mut id $(, $a)*);
                    return id;
                }
                let Some(real) = STATE.flat.real.get().and_then(|r| r.get($flat).copied()) else { return 0 };
                call_flat_id!(real, unwrap(this) $(, $a => $t)*)
            }
        }
    };
}

flat_returns_id!(
    flat_user_steam_id,
    flat_user_steam_id_old,
    "SteamAPI_ISteamUser_GetSteamID",
    "GetSteamID"
);
flat_returns_id!(
    flat_server_steam_id,
    flat_server_steam_id_old,
    "SteamAPI_ISteamGameServer_GetSteamID",
    "GetSteamID"
);
flat_returns_id!(
    flat_unauthenticated,
    flat_unauthenticated_old,
    "SteamAPI_ISteamGameServer_CreateUnauthenticatedUserConnection",
    "CreateUnauthenticatedUserConnection"
);
flat_returns_id!(
    flat_lobby_by_index,
    flat_lobby_by_index_old,
    "SteamAPI_ISteamMatchmaking_GetLobbyByIndex",
    "GetLobbyByIndex",
    i: i32
);
flat_returns_id!(
    flat_lobby_member,
    flat_lobby_member_old,
    "SteamAPI_ISteamMatchmaking_GetLobbyMemberByIndex",
    "GetLobbyMemberByIndex",
    lobby: u64,
    i: i32
);
flat_returns_id!(
    flat_lobby_owner,
    flat_lobby_owner_old,
    "SteamAPI_ISteamMatchmaking_GetLobbyOwner",
    "GetLobbyOwner",
    lobby: u64
);

crate::sys::ffi::ffi_fn! {
    /// SDK 1.47+ flat API: hidden sret pointer precedes `self` on both x64 and x86 (cdecl).
    unsafe extern "C" fn flat_server_public_ip_struct(
        out: *mut crate::steam::gs::SteamIpAddress,
        this: usize,
    ) -> *mut crate::steam::gs::SteamIpAddress {
        if is_stand_in(this) {
            let ip = crate::steam::gs::SteamIpAddress::ipv4(crate::steam::gs::public_ip_v4());
            if !out.is_null() {
                unsafe { out.write_unaligned(ip) };
            }
            return out;
        }
        if let Some(real) = STATE
            .flat
            .real
            .get()
            .and_then(|r| r.get("SteamAPI_ISteamGameServer_GetPublicIP").copied())
        {
            let f: unsafe extern "C" fn(
                *mut crate::steam::gs::SteamIpAddress,
                usize,
            ) -> *mut crate::steam::gs::SteamIpAddress = unsafe { std::mem::transmute(real) };
            return unsafe { f(out, unwrap(this)) };
        }
        if !out.is_null() {
            unsafe { out.write_unaligned(crate::steam::gs::SteamIpAddress::ipv4(0)) };
        }
        out
    }
}

crate::sys::ffi::ffi_fn! {
    /// Pre-1.47 flat API: returns host-order IPv4 u32 in a register.
    unsafe extern "C" fn flat_server_public_ip_u32(this: usize) -> u32 {
        if is_stand_in(this) {
            return crate::steam::gs::public_ip_v4();
        }
        if let Some(real) = STATE
            .flat
            .real
            .get()
            .and_then(|r| r.get("SteamAPI_ISteamGameServer_GetPublicIP").copied())
        {
            let f: unsafe extern "C" fn(usize) -> u32 = unsafe { std::mem::transmute(real) };
            return unsafe { f(unwrap(this)) };
        }
        0
    }
}

// ---- ISteamNetworkingUtils's inline helpers ----
//
// `SetGlobalConfigValueInt32`, `SetGlobalCallback_SteamNetConnectionStatusChanged` and the
// rest are inline in the header: each is one SetConfigValue call. steam_api's flat
// exports of them run that body on the object they're given, and a flat function
// PeerParty doesn't answer gets the real object, so the call would go to Steam's
// SetConfigValue and never reach the stand-in's (steamgns.rs keeps the game's status
// callbacks there). These run the same bodies on the stand-in.

const CFG_GLOBAL: i32 = 1;
const CFG_CONNECTION: i32 = 4;
const CFG_INT32: i32 = 1;
const CFG_FLOAT: i32 = 3;
const CFG_STRING: i32 = 4;
const CFG_PTR: i32 = 5;

/// `SetConfigValue` on the stand-in (PeerParty's), else steam_api's flat one with the
/// real object.
fn utils_set_config(
    this: usize,
    value: i32,
    scope: i32,
    obj: isize,
    kind: i32,
    arg: *const u8,
) -> bool {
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
        unsafe { std::mem::transmute(real) };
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
struct ConfigValue {
    value: i32,
    kind: i32,
    val: u64,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn cfg_struct(
        this: usize,
        opt: *const ConfigValue,
        scope: i32,
        obj: isize,
    ) -> bool {
        if opt.is_null() {
            return false;
        }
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
    unsafe extern "C" fn init_relay_network_access(this: usize) {
        if let Some(f) = unsafe { member(this, "GetRelayNetworkStatus") } {
            let _ = call_vmethod!(f, this, fn(*mut u8) -> i32, std::ptr::null_mut());
            return;
        }
        if let Some(real) = STATE.flat.real.get().and_then(|r| {
            r.get("SteamAPI_ISteamNetworkingUtils_InitRelayNetworkAccess")
                .copied()
        }) {
            let f: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(real) };
            unsafe { f(unwrap(this)) };
        }
    }
}

fn adapters() -> Vec<(&'static str, usize)> {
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
fn accessor_swap(name: &str) -> Option<usize> {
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
        let f: LegacyFn = unsafe { std::mem::transmute(*real) };
        wrap_as(unsafe { f() }, version, *server)
    }
}

/// One stub per flat accessor: `mov rcx, i; mov rax, flat_call; jmp rax` (x64), or
/// `push i; call flat_call; add esp, 4; ret` (x86, cdecl). Accessors take no arguments,
/// so rcx is free on x64, and flat_call returns straight to the caller.
unsafe fn make_accessor_stubs(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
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
            others[..others.len().min(4)].join(", ")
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
        let target: LegacyFn = unsafe { std::mem::transmute(a) };
        let hooked = if unique(export, a) {
            with_lock(|| unsafe {
                let h = GenericDetour::new(target, f).ok()?;
                h.enable().ok()?;
                Some(h)
            })
        } else {
            None
        };
        if hooked.is_some() {
            patched.push(a);
        }
        // Not hooked (too short or shared with other exports): the by-name swap still reaches it.
        legacy.push(Legacy {
            export,
            hook: hooked,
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
                let how = if l.hook.is_some() {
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

fn arm<T>(slot: &DetourSlot<T>, addr: usize, detour: T) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.arm_at(addr, detour, "steam-lan", "detour")
}

/// A module's readable, initialized, non-code sections (where its strings are): not the
/// code, and not the gaps between sections.
unsafe fn data_sections(base: usize) -> Vec<&'static [u8]> {
    const CODE: u32 = 0x20; // IMAGE_SCN_CNT_CODE
    const INITIALIZED: u32 = 0x40; // IMAGE_SCN_CNT_INITIALIZED_DATA
    const EXECUTE: u32 = 0x2000_0000; // IMAGE_SCN_MEM_EXECUTE
    const READ: u32 = 0x4000_0000; // IMAGE_SCN_MEM_READ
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

/// The version an old accessor's object `real` is: the one steam_api names, else the
/// one its vtable matches (once, logged).
fn legacy_version(l: &Legacy, real: usize) -> Option<&str> {
    if real == 0 {
        return l.named.as_deref();
    }
    *l.seen.get_or_init(|| {
        // The object's own class says it best: a steam_api that holds several versions'
        // names, or none, still builds each version as a class of its own.
        let rtti = version_from_rtti(real, l.family);
        if let Ok(v) = rtti {
            log!("steam-lan {}: its object's class is {v}'s, so it's taken as {v}", l.export);
            return Some(v);
        }
        if let Some(v) = l.named.as_deref().and_then(layout).map(|(v, _)| v) {
            return Some(v);
        }
        let flat = STATE.flat.flat_all.get();
        let v = flat.and_then(|flat| {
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
            log!("steam-lan {}: its object's methods are steam_api's own in {v}'s order, so it's taken as {v}", l.export);
            return Some(v);
        }
        let why = rtti.err().unwrap_or_default();
        log!("steam-lan {}: can't tell which {} version its object is ({why}), so it's left as is", l.export, l.family);
        None
    })
}

/// The family a class name's stem stands for: "SteamMatchmaking" (from
/// "SteamMatchmaking9", "ISteamMatchmaking009", "CSteamMatchmaking009").
fn family_of_class(stem: &str) -> Option<&'static str> {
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
fn version_of_class(decorated: &str) -> Option<&'static str> {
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

/// The version of `family` an MSVC-built object says it is: its class's name, or a base
/// class's, from the RTTI beside its vtable ("SteamMatchmaking9" is SteamMatchMaking009).
/// Taken only when exactly one version of `family` is named, and, where the vtable's end
/// can be seen (the next vtable's RTTI), when its length is that version's.
fn version_from_rtti(real: usize, family: &str) -> Result<&'static str, String> {
    let names = unsafe { rtti::class_names(real) }.ok_or("no MSVC RTTI behind its vtable")?;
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
            return Err(format!(
                "its class ({}) names no {family} version",
                names.first().map_or("?", |n| n.as_str())
            ));
        }
        many => return Err(format!("its classes name {}", many.join(", "))),
    };
    let want = layout(v).map_or(0, |(_, n)| n.len());
    match unsafe { rtti::vtable_len(real) } {
        Some(n) if n != want => Err(format!(
            "its class is {v}'s, but its vtable has {n} methods, not {want}"
        )),
        _ => Ok(v),
    }
}

/// MSVC's run-time type information, read with every pointer checked: the Complete
/// Object Locator in the slot before a vtable leads to the class's name and its bases'.
mod rtti {
    use crate::sys::read::{cstr, readable};

    const P: usize = size_of::<usize>();

    unsafe fn word(p: usize) -> Option<usize> {
        readable(p, P).then(|| unsafe { (p as *const usize).read_unaligned() })
    }

    unsafe fn u32_at(p: usize) -> Option<u32> {
        readable(p, 4).then(|| unsafe { (p as *const u32).read_unaligned() })
    }

    /// x64 locators hold image-relative offsets (signature 1, with the locator's own
    /// offset to find the image); x86 ones hold pointers (signature 0).
    unsafe fn at(p: usize, field: usize, image: usize) -> Option<usize> {
        let v = unsafe { u32_at(p.checked_add(field)?) }? as usize;
        if cfg!(target_pointer_width = "64") {
            image.checked_add(v)
        } else {
            Some(v)
        }
    }

    /// The image a locator at `col` belongs to, when `col` is one.
    unsafe fn locator(col: usize) -> Option<usize> {
        let sig = unsafe { u32_at(col) }?;
        if cfg!(target_pointer_width = "64") {
            let own = unsafe { u32_at(col.checked_add(20)?) }? as usize;
            let image = col.checked_sub(own)?;
            (sig == 1
                && readable(image, 2)
                && unsafe { (image as *const u16).read_unaligned() } == 0x5A4D)
                .then_some(image)
        } else {
            (sig == 0 && readable(col, 20)).then_some(0)
        }
    }

    unsafe fn type_name(td: usize) -> Option<String> {
        let name = cstr(td.checked_add(2 * P)?)?;
        name.starts_with(".?A").then_some(name)
    }

    /// The decorated names of the object's class and its bases (".?AVSteamUser16@@").
    pub unsafe fn class_names(obj: usize) -> Option<Vec<String>> {
        unsafe {
            let vt = word(obj)?;
            let col = word(vt.checked_sub(P)?)?;
            let image = locator(col)?;
            let mut out = vec![type_name(at(col, 12, image)?)?];
            let hierarchy = at(col, 16, image)?;
            let n = u32_at(hierarchy.checked_add(8)?)?.min(64) as usize;
            let bases = at(hierarchy, 12, image)?;
            for i in 0..n {
                let entry = at(bases, 4usize.checked_mul(i)?, image)?;
                if let Some(name) = at(entry, 0, image).and_then(|td| type_name(td))
                    && !out.contains(&name)
                {
                    out.push(name);
                }
            }
            Some(out)
        }
    }

    /// How many methods the object's vtable has: up to the next vtable's locator. None
    /// when that can't be seen (no locator within reach), and on x86, whose locators
    /// (signature 0, no offset to themselves) can't be told from other data.
    pub unsafe fn vtable_len(obj: usize) -> Option<usize> {
        if cfg!(target_pointer_width = "32") {
            return None;
        }
        unsafe {
            let vt = word(obj)?;
            for i in 0..256usize {
                let e = word(vt.checked_add(i.checked_mul(P)?)?)?;
                if readable(e, 24) && locator(e).is_some() {
                    return Some(i);
                }
            }
            None
        }
    }
}

/// steam_api's flat-function prefix for a version family's methods.
fn flat_iface(family: &str) -> Option<&'static str> {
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
fn version_from_vtable(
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

/// The highest "<family>NNN" string in `image`, e.g. "SteamFriends015". A match that
/// isn't one (too near the end, more digits) is skipped, not the end of the search.
fn newest_named(image: &[u8], family: &str) -> Option<String> {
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

fn memchr_all<'a>(hay: &'a [u8], needle: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    hay.windows(needle.len())
        .enumerate()
        .filter(move |(_, w)| *w == needle)
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A steam_api whose flat functions are its objects' methods: each method name gets
    /// an address, and a version's vtable holds those in its order.
    fn flat_for(family_iface: &str, versions: &[&str]) -> HashMap<String, usize> {
        let mut flat = HashMap::new();
        for v in versions {
            for n in layout(v).unwrap().1 {
                let method = n.split('~').next().unwrap();
                let next = 0x1000 + flat.len() * 16;
                flat.entry(format!("SteamAPI_{family_iface}_{method}"))
                    .or_insert(next);
            }
        }
        flat
    }

    fn vtable_of(version: &str, iface: &str, flat: &HashMap<String, usize>) -> Vec<usize> {
        layout(version)
            .unwrap()
            .1
            .iter()
            .map(|n| flat[&format!("SteamAPI_{iface}_{}", n.split('~').next().unwrap())])
            .collect()
    }

    #[test]
    fn an_unnamed_version_is_told_from_the_vtable() {
        let all: Vec<&str> = tables()
            .map(|(v, _)| v)
            .filter(|v| family(v) == "SteamMatchMaking")
            .collect();
        let flat = flat_for("ISteamMatchmaking", &all);
        for v in [
            "SteamMatchMaking009",
            "SteamMatchMaking008",
            "SteamMatchMaking006",
        ] {
            let vt = vtable_of(v, "ISteamMatchmaking", &flat);
            assert_eq!(
                version_from_vtable("SteamMatchMaking", &flat, |i| vt.get(i).copied()),
                Some(v),
                "{v}"
            );
        }
        let users: Vec<&str> = tables()
            .map(|(v, _)| v)
            .filter(|v| family(v) == "SteamUser")
            .collect();
        let flat = flat_for("ISteamUser", &users);
        let vt = vtable_of("SteamUser019", "ISteamUser", &flat);
        let got = version_from_vtable("SteamUser", &flat, |i| vt.get(i).copied()).unwrap();
        // Versions that differ only in a changed signature look alike; the oldest is
        // taken, so the changed method is forwarded rather than served.
        assert_eq!(
            layout(got).unwrap().1.len(),
            layout("SteamUser019").unwrap().1.len()
        );
        assert!(got <= "SteamUser019");
    }

    #[test]
    fn a_class_name_says_its_version() {
        assert_eq!(
            version_of_class(".?AVSteamMatchmaking9@@"),
            Some("SteamMatchMaking009")
        );
        assert_eq!(
            version_of_class(".?AVISteamFriends015@@"),
            Some("SteamFriends015")
        );
        assert_eq!(
            version_of_class(".?AVSteamUserStats11@@"),
            Some("STEAMUSERSTATS_INTERFACE_VERSION011")
        );
        assert_eq!(
            version_of_class(".?AVSteamApps5@@"),
            Some("STEAMAPPS_INTERFACE_VERSION005")
        );
        assert_eq!(
            version_of_class(".?AVCSteamUser16@ns@@"),
            Some("SteamUser016")
        );
        // Steam's own classes carry no version; a version PeerParty has no layout for
        // isn't one; other classes aren't Steam's.
        assert_eq!(version_of_class(".?AVCSteamMatchmaking@@"), None);
        assert_eq!(version_of_class(".?AVSteamUser99@@"), None);
        assert_eq!(version_of_class(".?AVPlayer2@@"), None);
        assert_eq!(version_of_class("SteamUser16"), None);
    }

    #[test]
    fn a_vtable_of_other_functions_is_left_alone() {
        let flat = flat_for("ISteamMatchmaking", &["SteamMatchMaking009"]);
        // Steam's own objects: the flat functions only call into them.
        assert_eq!(
            version_from_vtable("SteamMatchMaking", &flat, |i| Some(0x9000_0000 + i * 8)),
            None
        );
        assert_eq!(
            version_from_vtable("SteamMatchMaking", &flat, |_| None),
            None
        );
        assert_eq!(version_from_vtable("SteamUnknown", &flat, |_| None), None);
    }

    #[test]
    fn layouts_have_the_lobby_and_p2p_methods_where_steam_puts_them() {
        assert_eq!(slot("SteamMatchMaking009", "CreateLobby"), Some(13));
        assert_eq!(slot("SteamMatchMaking009", "GetLobbyOwner"), Some(35));
        assert_eq!(slot("SteamNetworking005", "SendP2PPacket"), Some(0));
        assert_eq!(slot("SteamNetworking005", "ReadP2PPacket"), Some(2));
        assert_eq!(slot("SteamUser019", "GetSteamID"), Some(2));
        assert_eq!(slot("SteamClient017", "GetISteamMatchmaking"), Some(10));
        assert_eq!(
            slot("SteamFriends015", "ActivateGameOverlayInviteDialog"),
            Some(33)
        );
        assert_eq!(slot("SteamNetworkingSockets013", "ConnectP2P"), Some(3));
        assert_eq!(
            slot("SteamNetworkingMessages002", "SendMessageToUser"),
            Some(0)
        );
        assert!(slot("SteamNetworkingUtils004", "SetConfigValue").is_some());
        // A changed signature is left alone, or taken by its older shape's name.
        assert_eq!(slot("SteamUser019", "GetAuthSessionTicket"), None);
        assert!(slot("SteamNetworkingSockets008", "SendMessages~3").is_some());
        // ISteamUtils's call results: slots 11-13 until GetCSERIPPort went in 011.
        assert_eq!(slot("SteamUtils005", "IsAPICallCompleted"), Some(11));
        assert_eq!(slot("SteamUtils005", "GetAPICallResult"), Some(13));
        assert_eq!(slot("SteamUtils010", "GetAPICallFailureReason"), Some(12));
        assert_eq!(slot("SteamUtils011", "IsAPICallCompleted"), Some(10));
        assert_eq!(slot("SteamClient010", "GetISteamUtils"), Some(9));
        assert!(slot("SteamNetworkingSockets004", "ConnectP2P~2").is_some());
        assert!(tables().all(|(_, n)| n.len() <= vtable::MAX_SLOTS));
        // The C++ interfaces steamown and Steam Input's gating stand in front of.
        for v in [
            "SteamInput001",
            "SteamInput006",
            "SteamController003",
            "SteamController008",
        ] {
            assert!(
                slot(v, "GetDigitalActionData").is_some()
                    && slot(v, "GetAnalogActionData").is_some(),
                "{v}"
            );
        }
        assert!(slot("STEAMAPPS_INTERFACE_VERSION008", "GetAppOwner").is_some());
        assert!(slot("STEAMUGC_INTERFACE_VERSION016", "CreateQueryUserUGCRequest").is_some());
        // GetUserStat's two overloads: two slots of one name, told apart by `@N`.
        let a = slot("STEAMUSERSTATS_INTERFACE_VERSION012", "GetUserStat~3@0").unwrap();
        let b = slot("STEAMUSERSTATS_INTERFACE_VERSION012", "GetUserStat~3@1").unwrap();
        assert_eq!(b, a + 1);
        assert_eq!(
            slot("STEAMUSERSTATS_INTERFACE_VERSION012", "GetUserStat~3"),
            Some(a)
        );
        assert_eq!(
            slot("STEAMUSERSTATS_INTERFACE_VERSION012", "GetUserStat~3@2"),
            None
        );
        assert!(
            slot(
                "STEAMUSERSTATS_INTERFACE_VERSION012",
                "GetUserAchievementAndUnlockTime"
            )
            .is_some()
        );
    }

    // A fake ISteamNetworking005: each method returns the `this` it was given plus
    // 100 times its slot plus its argument.
    vmethod! { fn fake_slot_20(this: usize, a: u32) -> usize { this.wrapping_add(2000 + a as usize) } }
    vmethod! { fn fake_slot_21(this: usize, a: u32) -> usize { this.wrapping_add(2100 + a as usize) } }

    /// A game server on the game's own pipe can be handed the object the player has:
    /// the server gets a stand-in of its own (its P2P sessions are the server's).
    #[test]
    fn one_real_object_gets_a_players_and_a_servers_stand_in() {
        let vt = vec![0usize; layout("SteamNetworking006").unwrap().1.len()];
        let real = Box::leak(Box::new(Box::leak(vt.into_boxed_slice()).as_ptr() as usize))
            as *const usize as usize;
        let player = wrap_as_if(real, "SteamNetworking006", false, true);
        let server = wrap_as_if(real, "SteamNetworking006", true, true);
        assert!(player != real && server != real && player != server);
        assert!(!is_server(player) && is_server(server));
        assert_eq!(
            wrap_as_if(real, "SteamNetworking006", true, true),
            server,
            "same server stand-in again"
        );
        assert_eq!((unwrap(player), unwrap(server)), (real, real));
        let first = |p: usize| unsafe { **(p as *const *const usize) };
        assert_eq!(
            first(player),
            networking()[0].1,
            "the player's SendP2PPacket"
        );
        assert_eq!(
            first(server),
            crate::steam::p2p::server_networking()[0].1,
            "the server's SendP2PPacket"
        );
    }

    #[test]
    fn stand_ins_forward_other_methods_to_the_real_object() {
        let n = layout("SteamNetworking005").unwrap().1.len();
        let mut vt = vec![0usize; n];
        vt[20] = fake_slot_20 as *const () as usize;
        vt[21] = fake_slot_21 as *const () as usize;
        // The real object: just a vtable pointer. Use a small address-like key for `this`.
        let real = Box::leak(Box::new(vt.as_ptr() as usize)) as *const usize as usize;
        let proxy = wrap_for_test(real, "SteamNetworking005");
        assert_ne!(proxy, real, "wrapped");
        assert_eq!(
            wrap_for_test(real, "SteamNetworking005"),
            proxy,
            "same stand-in again"
        );
        assert_eq!(unwrap(proxy), real);
        let pvt = unsafe { *(proxy as *const *const usize) };
        // Slot 0 is PeerParty's SendP2PPacket, not the real one.
        assert_eq!(unsafe { *pvt }, networking()[0].1);
        for slot in [20usize, 21] {
            let f = unsafe { *pvt.add(slot) };
            let got = call_vmethod!(f, proxy, fn(u32) -> usize, 7);
            assert_eq!(
                got,
                real.wrapping_add(slot * 100 + 7),
                "slot {slot} reached the real method with the real this"
            );
        }
        std::mem::forget(vt);
    }

    /// Every ISteamUser's auth ticket goes through PeerParty, whichever shape it has:
    /// one that didn't went out without PeerParty's proof, and the host refused it.
    #[test]
    fn every_steam_user_version_has_its_ticket_answered() {
        let mine = crate::steam::p2p::user();
        for (version, names) in tables().filter(|(v, _)| v.starts_with("SteamUser")) {
            let ticket = names.iter().find(|n| n.starts_with("GetAuthSessionTicket"));
            if let Some(ticket) = ticket {
                assert!(
                    mine.iter().any(|(m, _)| m == ticket),
                    "{version}'s {ticket} isn't answered"
                );
            }
        }
    }

    fn networking() -> Vec<(&'static str, usize)> {
        crate::steam::p2p::networking()
    }

    // A fake ISteamInput006's GetDigitalActionData (C++: the struct through a pointer
    #[test]
    fn the_older_flat_api_is_the_one_without_versioned_accessors() {
        let class = |names: &[&str]| returns_class_flat(names.iter().copied());
        assert!(class(&[
            "SteamAPI_Init",
            "SteamAPI_ISteamUser_GetSteamID",
            "SteamAPI_ISteamClient_GetISteamUser"
        ]));
        assert!(!class(&[
            "SteamAPI_ISteamUser_GetSteamID",
            "SteamAPI_SteamUser_v020"
        ]));
        // Any interface's accessor counts, ones PeerParty leaves alone too.
        assert!(!class(&["SteamAPI_SteamApps_v008"]));
        assert!(!class(&["SteamAPI_SteamNetworkingSockets_SteamAPI_v012"]));
        assert!(class(&["SteamAPI_SteamUser_vX", "SteamAPI_SteamUser_v"]));
    }

    unsafe extern "C" fn old_flat_id(out: *mut u64, this: usize, i: i32) -> *mut u64 {
        unsafe { *out = this as u64 * 10 + i as u64 };
        out
    }

    /// The C++ method a register-form flat function calls, as Valve's do: its slot 2,
    /// the CSteamID through a hidden pointer after `this`.
    #[cfg(target_arch = "x86")]
    type IdMethod = unsafe extern "thiscall" fn(usize, *mut u64, u64, i32) -> *mut u64;
    #[cfg(not(target_arch = "x86"))]
    type IdMethod = unsafe extern "C" fn(usize, *mut u64, u64, i32) -> *mut u64;

    #[cfg(target_arch = "x86")]
    unsafe extern "thiscall" fn real_id_method(
        _this: usize,
        out: *mut u64,
        lobby: u64,
        i: i32,
    ) -> *mut u64 {
        unsafe { *out = lobby * 10 + i as u64 };
        out
    }
    #[cfg(not(target_arch = "x86"))]
    unsafe extern "C" fn real_id_method(
        _this: usize,
        out: *mut u64,
        lobby: u64,
        i: i32,
    ) -> *mut u64 {
        unsafe { *out = lobby * 10 + i as u64 };
        out
    }

    unsafe extern "C" fn new_flat_id(this: usize, lobby: u64, i: i32) -> u64 {
        let m: IdMethod = unsafe { std::mem::transmute(*(*(this as *const *const usize)).add(2)) };
        let mut out = 0u64;
        unsafe { m(this, &mut out, lobby, i) };
        out
    }

    unsafe extern "C" fn direct_flat_id(_this: usize) -> u64 {
        0x0110_0001_0BED_6549
    }

    #[test]
    fn flat_ids_are_read_the_way_each_flat_api_returns_them() {
        let old = old_flat_id as *const () as usize;
        let new = new_flat_id as *const () as usize;
        let direct = direct_flat_id as *const () as usize;
        // The hidden-pointer form is found by the first call, which gives its ID.
        forget_flat_id();
        assert_eq!(call_flat_id!(old, 7, 3 => i32), 73);
        assert!(flat_returns_class());
        assert_eq!(call_flat_id!(old, 8, 1 => i32), 81);
        // The register form takes the decoy for its object and calls the decoy's method
        // (popping the arguments on x86); the real call follows, with the real object.
        forget_flat_id();
        let vt: [usize; 3] = [0, 0, real_id_method as *const () as usize];
        let obj = [vt.as_ptr() as usize];
        let this = obj.as_ptr() as usize;
        assert_eq!(call_flat_id!(new, this, 7u64 => u64, 3 => i32), 73);
        assert!(!flat_returns_class());
        assert_eq!(call_flat_id!(new, this, 8u64 => u64, 1 => i32), 81);
        // A register-form flat function that returns a SteamID directly without touching `self`.
        forget_flat_id();
        assert_eq!(call_flat_id!(direct, this), 0x0110_0001_0BED_6549);
        assert!(!flat_returns_class());
        // Concurrent callers during the first probe must wait for the probed ABI instead of
        // falling back to a wrong export-name guess (which would call `class` on a register-ABI
        // build and pass `&mut 0` as `self`).
        forget_flat_id();
        STATE.flat.returns_class.store(true, Ordering::Relaxed);
        let probe_entered = std::sync::Arc::new(AtomicBool::new(false));
        let waiter_ready = std::sync::Arc::new(AtomicBool::new(false));
        let pe = std::sync::Arc::clone(&probe_entered);
        let wr = std::sync::Arc::clone(&waiter_ready);
        let waiter = std::thread::spawn(move || {
            while !pe.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            wr.store(true, Ordering::Release);
            flat_id(
                0,
                &|_| panic!("concurrent caller fell back to class ABI during probe"),
                &|| 0x0110_0001_0BED_6549,
            )
        });
        let got_main = flat_id(
            size_of::<u64>() + size_of::<i32>(),
            &|out| {
                // Probing must never hold an internal lock across the external `steam_api` callout.
                crate::sys::lock_order::assert_no_locks_held("probe_flat_id.callout");
                probe_entered.store(true, Ordering::Release);
                while !waiter_ready.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                unsafe { new_flat_id(out as usize, 7, 3) }
            },
            &|| 0x0110_0001_0BED_6549,
        );
        let got_waiter = waiter.join().expect("waiter thread panicked");
        assert_eq!(got_main, 0x0110_0001_0BED_6549);
        assert_eq!(got_waiter, 0x0110_0001_0BED_6549);
        assert!(!flat_returns_class());
        STATE.flat.returns_class.store(false, Ordering::Relaxed);
        forget_flat_id();
        // The game's own call into the older flat API gets the ID at its pointer.
        let mut out = 99u64;
        let p: *mut u64 = &mut out;
        assert_eq!(unsafe { flat_lobby_by_index_old(p, 0, 2) }, p);
        assert_eq!(out, 0);
    }

    #[test]
    fn flat_accessors_name_their_interface_version() {
        let got = |n: &str| flat_accessor(n);
        assert_eq!(
            got("SteamAPI_SteamUser_v023"),
            Some(("SteamUser023".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamMatchmaking_v009"),
            Some(("SteamMatchMaking009".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamNetworkingSockets_SteamAPI_v012"),
            Some(("SteamNetworkingSockets012".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamNetworkingSockets_v008"),
            Some(("SteamNetworkingSockets008".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamGameServer_v015"),
            Some(("SteamGameServer015".into(), true))
        );
        assert_eq!(
            got("SteamAPI_SteamGameServerNetworking_v006"),
            Some(("SteamNetworking006".into(), true))
        );
        assert_eq!(
            got("SteamAPI_SteamUtils_v010"),
            Some(("SteamUtils010".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamGameServerUtils_v010"),
            Some(("SteamUtils010".into(), true))
        );
        assert_eq!(
            got("SteamAPI_SteamGameServerNetworkingMessages_SteamAPI_v002"),
            Some(("SteamNetworkingMessages002".into(), true))
        );
        assert_eq!(
            got("SteamAPI_SteamRemoteStorage_v016"),
            Some(("STEAMREMOTESTORAGE_INTERFACE_VERSION016".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamApps_v009"),
            Some(("STEAMAPPS_INTERFACE_VERSION009".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamUserStats_v013"),
            Some(("STEAMUSERSTATS_INTERFACE_VERSION013".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamUGC_v021"),
            Some(("STEAMUGC_INTERFACE_VERSION021".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamInput_v007"),
            Some(("SteamInput007".into(), false))
        );
        assert_eq!(
            got("SteamAPI_SteamController_v008"),
            Some(("SteamController008".into(), false))
        );
        // Not accessors, or interfaces PeerParty leaves alone.
        assert_eq!(got("SteamAPI_SteamVideo_v007"), None);
        assert_eq!(got("SteamAPI_ISteamUser_GetSteamID"), None);
        assert_eq!(got("SteamAPI_SteamUser_vX"), None);
        // Every client accessor names a version PeerParty has a layout for.
        for v in [
            "SteamUser023",
            "SteamFriends017",
            "SteamMatchMaking009",
            "SteamNetworking006",
            "SteamUtils010",
            "STEAMREMOTESTORAGE_INTERFACE_VERSION016",
            "STEAMAPPS_INTERFACE_VERSION009",
            "STEAMUSERSTATS_INTERFACE_VERSION013",
            "STEAMUGC_INTERFACE_VERSION021",
            "SteamInput007",
            "SteamController008",
        ] {
            assert!(layout(v).is_some(), "{v}");
        }
    }

    #[test]
    fn flat_interface_and_returns_class_cover_wrapped_interfaces() {
        for (export, expected_method) in [
            ("SteamAPI_ISteamRemoteStorage_FileWrite", Some("FileWrite")),
            (
                "SteamAPI_ISteamApps_GetLaunchCommandLine",
                Some("GetLaunchCommandLine"),
            ),
            (
                "SteamAPI_ISteamUserStats_RequestUserStats",
                Some("RequestUserStats"),
            ),
            (
                "SteamAPI_ISteamUGC_CreateQueryUserUGCRequest",
                Some("CreateQueryUserUGCRequest"),
            ),
            (
                "SteamAPI_ISteamInput_GetConnectedControllers",
                Some("GetConnectedControllers"),
            ),
            ("SteamAPI_ISteamController_RunFrame", Some("RunFrame")),
            // Struct-by-value methods stay on steam_api's flat function (hidden sret ABI).
            ("SteamAPI_ISteamApps_GetAppOwner", None),
            ("SteamAPI_ISteamInput_GetDigitalActionData", None),
            ("SteamAPI_ISteamInput_GetAnalogActionData", None),
            ("SteamAPI_ISteamInput_GetMotionData", None),
            ("SteamAPI_ISteamController_GetDigitalActionData", None),
            ("SteamAPI_ISteamController_GetAnalogActionData", None),
            ("SteamAPI_ISteamController_GetMotionData", None),
        ] {
            assert_eq!(flat_method(export), expected_method, "{export}");
        }
    }

    #[test]
    fn stand_in_slot_resolves_unique_suffixed_and_deprecated_names() {
        // Unique `~N`-suffixed fallback on older interface versions, and exact match on newer.
        assert_eq!(
            stand_in_slot("SteamNetworkingSockets012", "SendMessages"),
            slot("SteamNetworkingSockets012", "SendMessages~3")
        );
        assert_eq!(
            stand_in_slot("SteamNetworkingSockets012", "SendMessages"),
            Some(12)
        );
        assert_eq!(
            stand_in_slot("SteamNetworkingSockets012", "CreateSocketPair"),
            slot("SteamNetworkingSockets012", "CreateSocketPair~5")
        );
        assert_eq!(
            stand_in_slot("SteamNetworkingSockets012", "CreateSocketPair"),
            Some(19)
        );
        assert_eq!(
            stand_in_slot("SteamNetworkingSockets013", "SendMessages"),
            Some(12)
        );
        assert_eq!(
            stand_in_slot("SteamNetworkingSockets013", "CreateSocketPair"),
            Some(19)
        );
        // Ambiguous overloaded `~N` entries must not be mis-dispatched.
        assert_eq!(
            stand_in_slot("STEAMUSERSTATS_INTERFACE_VERSION013", "GetStat"),
            None
        );
        assert_eq!(stand_in_slot("SteamFriends001", "SendMsgToFriend"), None);
        // SAME_CALL aliases remain intact.
        assert_eq!(
            stand_in_slot("SteamFriends004", "GetFriendCount"),
            slot("SteamFriends004", "GetFriendCount")
        );
        assert!(stand_in_slot("SteamFriends004", "GetFriendCount").is_some());
        // `_DEPRECATED`-suffixed flat exports resolve to the base stand-in slot.
        assert_eq!(
            stand_in_slot(
                "SteamGameServer015",
                "SendUserConnectAndAuthenticate_DEPRECATED"
            ),
            slot("SteamGameServer015", "SendUserConnectAndAuthenticate")
        );
        assert_eq!(
            stand_in_slot("SteamGameServer015", "SendUserDisconnect_DEPRECATED"),
            slot("SteamGameServer015", "SendUserDisconnect")
        );
        assert_eq!(
            stand_in_slot("SteamUser023", "InitiateGameConnection_DEPRECATED"),
            slot("SteamUser023", "InitiateGameConnection")
        );
        assert_eq!(
            stand_in_slot("SteamUser023", "TerminateGameConnection_DEPRECATED"),
            slot("SteamUser023", "TerminateGameConnection")
        );
        // Literal `_DEPRECATED` entries in vt.rs still match directly.
        assert_eq!(
            stand_in_slot(
                "SteamGameServer015",
                "SetMasterServerHeartbeatInterval_DEPRECATED"
            ),
            slot(
                "SteamGameServer015",
                "SetMasterServerHeartbeatInterval_DEPRECATED"
            )
        );
        assert!(
            stand_in_slot(
                "SteamGameServer015",
                "SetMasterServerHeartbeatInterval_DEPRECATED"
            )
            .is_some()
        );
    }

    #[test]
    fn finds_the_version_an_old_steam_api_was_built_with() {
        let img = b"..SteamFriends014\0..SteamFriends015\0..SteamFriends0155..SteamUser019\0";
        assert_eq!(
            newest_named(img, "SteamFriends").as_deref(),
            Some("SteamFriends015")
        );
        assert_eq!(
            newest_named(img, "SteamUser").as_deref(),
            Some("SteamUser019")
        );
        assert_eq!(newest_named(img, "SteamNetworking"), None);
        // A family name too near the end doesn't hide the versions before it.
        let img = b"..SteamUser019\0..SteamUser01";
        assert_eq!(
            newest_named(img, "SteamUser").as_deref(),
            Some("SteamUser019")
        );
        let img = b"..SteamUser019\0..SteamUser";
        assert_eq!(
            newest_named(img, "SteamUser").as_deref(),
            Some("SteamUser019")
        );
    }

    #[test]
    fn this_modules_data_sections_hold_its_strings() {
        unsafe extern "system" {
            fn GetModuleHandleW(name: *const u16) -> usize;
        }
        let base = unsafe { GetModuleHandleW(std::ptr::null()) };
        let s = unsafe { data_sections(base) };
        assert!(!s.is_empty());
        let marker = std::hint::black_box("SteamFriends015\0");
        assert!(
            s.iter().any(|d| newest_named(d, "SteamFriends").is_some()),
            "{marker}"
        );
    }

    #[test]
    fn obj_state_reset_clears_proxy_caches_and_abi_flags() {
        let state = ObjState::new();
        {
            let mut proxies = crate::sys::lock(&state.proxies);
            proxies.insert((0x1000, false), 0x2000);
            state.reals.write().insert(0x2000, 0x1000);
        }
        crate::sys::lock(&state.seen).insert("SteamUser", (0x1000, "SteamUser023"));
        crate::sys::lock(&state.seen_passes).insert((1, "GetSteamID".into()));
        state
            .slots
            .write()
            .entry(1)
            .or_default()
            .insert("GetSteamID".into(), Some(2));
        state.wrapped_any.store(true, Ordering::Relaxed);
        state.context_init_calls.store(3, Ordering::Relaxed);
        state.context_init_logged.store(true, Ordering::Relaxed);
        state.flat.returns_class.store(true, Ordering::Relaxed);
        state.flat.public_ip_struct.store(true, Ordering::Relaxed);
        state.flat.id_abi.store(ID_CLASS, Ordering::Relaxed);
        state.flat.decoy_called.store(1, Ordering::Relaxed);
        crate::sys::lock(&state.flat.decoy_tables).insert(8, 0x3000);

        state.reset();

        assert!(crate::sys::lock(&state.proxies).is_empty());
        assert!(state.reals.read().is_empty());
        assert!(crate::sys::lock(&state.seen).is_empty());
        assert!(crate::sys::lock(&state.seen_passes).is_empty());
        assert!(state.slots.read().is_empty());
        assert!(!state.wrapped_any.load(Ordering::Relaxed));
        assert_eq!(state.context_init_calls.load(Ordering::Relaxed), 0);
        assert!(!state.context_init_logged.load(Ordering::Relaxed));
        assert!(!state.flat.returns_class.load(Ordering::Relaxed));
        assert!(!state.flat.public_ip_struct.load(Ordering::Relaxed));
        assert_eq!(state.flat.id_abi.load(Ordering::Relaxed), ID_UNKNOWN);
        assert_eq!(state.flat.decoy_called.load(Ordering::Relaxed), 0);
        assert!(crate::sys::lock(&state.flat.decoy_tables).is_empty());
    }

    #[test]
    fn client_and_legacy_tables_have_unique_entries() {
        let mut seen_client = HashSet::new();
        let client_entries = client();
        assert_eq!(client_entries.len(), 14);
        for (name, addr) in client_entries {
            assert!(seen_client.insert(name), "duplicate client getter {name}");
            assert_ne!(addr, 0);
        }

        let mut seen_legacy = HashSet::new();
        assert_eq!(LEGACY_FNS.len(), 15);
        for &(name, f) in LEGACY_FNS {
            assert!(seen_legacy.insert(name), "duplicate legacy accessor {name}");
            assert_ne!(f as usize, 0);
        }
    }

    #[test]
    fn context_init_bypass_logs_once_when_unwrapped_and_skips_when_wrapped() {
        let state = ObjState::new();
        assert_eq!(should_log_context_init_bypass(&state, false), None);
        assert_eq!(state.context_init_calls.load(Ordering::Relaxed), 0);

        assert_eq!(should_log_context_init_bypass(&state, true), None);
        assert_eq!(should_log_context_init_bypass(&state, true), Some(2));
        assert_eq!(should_log_context_init_bypass(&state, true), None);

        let wrapped = ObjState::new();
        wrapped.wrapped_any.store(true, Ordering::Relaxed);
        assert_eq!(should_log_context_init_bypass(&wrapped, true), None);
        assert_eq!(should_log_context_init_bypass(&wrapped, true), None);
    }

    #[test]
    fn read_context_init_header_reads_valid_struct_and_rejects_null() {
        assert_eq!(read_context_init_header(0), None);
        let header: [usize; 2] = [0x1234_5678, 7];
        let ptr = header.as_ptr() as usize;
        assert_eq!(read_context_init_header(ptr), Some((0x1234_5678, 7)));
    }
}
