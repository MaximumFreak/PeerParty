//! Module watch. Static imports are already mapped when the hook DLL's entry
//! runs (the launcher's APC is after the loader maps them, before the entry
//! point), so the first pass walks the PEB. Later loads come from
//! `LdrRegisterDllNotification`, which runs before `LoadLibrary` returns to the
//! game.
//!
//! A packed DLL is mapped with its code still compressed and unpacks itself in its
//! DllMain, so it can't be hooked before that; PeerParty doesn't unpack it. Such a module
//! (its exports' first bytes all zero) waits, and is hooked once it has unpacked itself: when the game first looks up one of its functions (GetProcAddress on it,
//! which a packer never does on itself mid-unpack), or by a short-lived poller once its
//! code has stayed in place for two polls, whichever comes first.

pub(crate) mod sdk;

use peerparty_core::sync::traced::Mutex;
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::{collections::HashMap, collections::HashSet, mem, ptr};

use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleFileNameW, GetModuleHandleW, GetProcAddress,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use crate::log;
use crate::sys::pe;
use crate::sys::win::wide;

struct Mod {
    base: *mut core::ffi::c_void,
    full: String,
    name: String,
}

type LdrLockFn = unsafe extern "system" fn(u32, *mut u32, *mut usize) -> i32;
type LdrUnlockFn = unsafe extern "system" fn(u32, usize) -> i32;

fn init_seen() -> Mutex<HashSet<usize>> {
    Mutex::new("watch.seen", HashSet::new())
}

fn init_attached_sdks() -> Mutex<HashMap<sdk::Sdk, (usize, String)>> {
    Mutex::new("watch.attached_sdks", HashMap::new())
}

fn init_wrapped() -> Mutex<HashMap<usize, usize>> {
    Mutex::new("watch.wrapped", HashMap::new())
}

fn init_loader_lock_fns() -> Option<(LdrLockFn, LdrUnlockFn)> {
    let ntdll = unsafe { GetModuleHandleW(wide("ntdll.dll").as_ptr()) };
    if ntdll.is_null() {
        return None;
    }
    let lock = unsafe { GetProcAddress(ntdll, c"LdrLockLoaderLock".as_ptr().cast()) }?;
    let unlock = unsafe { GetProcAddress(ntdll, c"LdrUnlockLoaderLock".as_ptr().cast()) }?;
    Some(unsafe {
        (
            mem::transmute::<_, LdrLockFn>(lock),
            mem::transmute::<_, LdrUnlockFn>(unlock),
        )
    })
}

/// Consolidated process-global state for module watching, SDK single-attach guards,
/// packed-DLL unpacking, and `ntdll` loader-lock helpers.
///
/// Lock discipline:
/// - `seen`, `attached_sdks`, `packed`, and `wrapped` are independent leaf traced mutexes;
///   never hold two simultaneously, and never hold any across `watch_module`, `unpacked`
///   (which pins/frees modules and can trigger `on_dll` unload notifications), or Win32
///   loader calls (except `wrapped` inside `wrap_entry`, which already holds the loader lock).
/// - `any_packed` (`Relaxed` hot-path check in `looked_up`, `AcqRel`/`Release` updates) and
///   `cookie` are lock-free atomics.
/// - `loader_lock_fns` is resolved once via `LazyLock`.
struct WatchState {
    seen: LazyLock<Mutex<HashSet<usize>>>,
    /// SDK kinds already hooked in this process, with the first module's base and path.
    /// A wrapper DLL that loads the real SDK DLL behind it must find the second copy
    /// untouched, or its lookups into it bounce back into the first copy's detours and
    /// overflow the stack.
    attached_sdks: LazyLock<Mutex<HashMap<sdk::Sdk, (usize, String)>>>,
    /// Packed modules waiting to unpack: (base, full path, name, seen unpacked by the poller).
    packed: Mutex<Vec<(usize, String, String, bool)>>,
    any_packed: AtomicBool,
    cookie: AtomicPtr<core::ffi::c_void>,
    /// Packed modules whose entry point (DllMain) PeerParty stands in for: base -> theirs.
    wrapped: LazyLock<Mutex<HashMap<usize, usize>>>,
    loader_lock_fns: LazyLock<Option<(LdrLockFn, LdrUnlockFn)>>,
}

impl WatchState {
    const fn new() -> Self {
        Self {
            seen: LazyLock::new(init_seen),
            attached_sdks: LazyLock::new(init_attached_sdks),
            packed: Mutex::new("watch.packed", Vec::new()),
            any_packed: AtomicBool::new(false),
            cookie: AtomicPtr::new(ptr::null_mut()),
            wrapped: LazyLock::new(init_wrapped),
            loader_lock_fns: LazyLock::new(init_loader_lock_fns),
        }
    }
}

static STATE: WatchState = WatchState::new();

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// The hook's own start (`init`, from DllMain): the loader lock is held and the game's
    /// entry point hasn't run, so none of its threads exist yet.
    static STARTING: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Vec<Mod>> = const { RefCell::new(Vec::new()) };
}

pub fn init(module: *mut core::ffi::c_void) {
    crate::sys::register_runtime_hooks();
    crate::video::register_host();
    crate::input::register_host();
    crate::window::register_host();
    crate::photon::register_host();
    crate::rallyhere::register_host();
    crate::voice::register_host();
    crate::eos::register_host();
    crate::playfab::register_host();
    crate::steam::register_host();
    crate::galaxy::register_host();
    crate::discord::register_host();
    crate::ugs::register_host();
    crate::gfwl::register_host();
    crate::demonware::register_host();
    crate::xboxlive::register_host();
    STARTING.with(|s| s.set(true));
    struct Started;
    impl Drop for Started {
        fn drop(&mut self) {
            STARTING.with(|s| s.set(false));
        }
    }
    let _started = Started;
    unsafe { DisableThreadLibraryCalls(module) };
    let exe = module_path(ptr::null_mut());
    let dll = module_path(module);
    let exe_name = exe.file_stem().and_then(|s| s.to_str()).unwrap_or("game");
    let dll_dir = dll.parent().unwrap_or(Path::new(".")).to_path_buf();
    if let Some(path) = log::open(dll_dir, exe_name) {
        log::install_panic_hook();
        log!(
            "peerparty_hook {} exe={} dll={} log={}",
            env!("CARGO_PKG_VERSION"),
            exe.display(),
            dll.display(),
            path.display()
        );
        if let Ok(cwd) = std::env::current_dir() {
            let exe_dir = exe.parent().unwrap_or(Path::new(""));
            if !cwd.as_os_str().eq_ignore_ascii_case(exe_dir.as_os_str()) {
                log!("cwd: {}", cwd.display());
            }
        }
        // Where the stand-ins keep this game's saves: a portable PeerParty's are beside
        // peerparty.exe (PEERPARTY_DATA_DIR), not in the usual folder.
        let named = std::env::var_os(peerparty_protocol::env::DATA_DIR)
            .is_some_and(|d| Path::new(&d).is_absolute());
        if let Some(d) = crate::util::local_store::peerparty_dir() {
            log!(
                "peerparty folder: {} ({})",
                d.display(),
                if named {
                    peerparty_protocol::env::DATA_DIR
                } else {
                    "the usual one"
                }
            );
        }
    }
    crate::sys::wine::log_if_present();
    ensure_plugin_dll_dir(&exe);
    crate::cpu::init_from_env();
    crate::window::init_from_env();
    let notified = register_notification();
    if !crate::child::is_helper() {
        // A child a starter passed PeerParty to connects once it turns out to be the
        // game (child.rs).
        if !crate::child::claim_later() {
            crate::ipc::start();
        }
        crate::config::modes::start();
        // RallyHere's longer public values, once, when that layer is on. Off, this
        // changes nothing for any other service.
        crate::rallyhere::wanted();
        crate::input::init_from_env();
    }
    let mods = loaded_modules();
    if let Some(m) = mods
        .iter()
        .find(|m| sdk::is_anticheat(&m.name) || sdk::is_anticheat(&m.full))
    {
        refuse(m);
    }
    let gfwl_mods: Vec<(usize, String)> = mods
        .iter()
        .map(|m| (m.base as usize, m.full.clone()))
        .collect();
    for m in mods {
        watch_module(m);
    }
    crate::gfwl::init(&gfwl_mods);
    if !notified {
        poll_modules();
    }
}

/// Finds a Unity native plugin folder (`<stem>_Data/Plugins/<arch>` or
/// `<stem>_Data/Plugins`) when the executable's directory contains `;`.
///
/// Semicolons inside a folder path (for example, HTML-escaped install folder names)
/// split `;`-delimited `PATH` lookups so P/Invoke calls like `LoadLibrary("steam_api64")`
/// fail with `DllNotFoundException`.
fn find_plugin_dll_dir(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    if !dir.to_string_lossy().contains(';') {
        return None;
    }
    let stem = exe.file_stem()?.to_str()?;
    let plugins = dir.join(format!("{stem}_Data")).join("Plugins");
    let arch = if cfg!(target_pointer_width = "64") {
        "x86_64"
    } else {
        "x86"
    };
    let arch_dir = plugins.join(arch);
    if arch_dir.is_dir() {
        return Some(arch_dir);
    }
    plugins.is_dir().then_some(plugins)
}

/// Resolves a bare DLL name (e.g. `"steam_api64"` or `"steam_api64.dll"`) inside
/// `plugin_dir`. Returns `None` for absolute/relative paths or missing files.
fn resolve_plugin_dll(plugin_dir: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\\') || name.contains('/') || name.contains(':') {
        return None;
    }
    let exact = plugin_dir.join(name);
    if exact.is_file() {
        return Some(exact);
    }
    if !name.to_ascii_lowercase().ends_with(".dll") {
        let with_ext = plugin_dir.join(format!("{name}.dll"));
        if with_ext.is_file() {
            return Some(with_ext);
        }
    }
    None
}

type LoadLibraryExWFn =
    unsafe extern "system" fn(*const u16, *mut core::ffi::c_void, u32) -> *mut core::ffi::c_void;

static PLUGIN_DLL_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static LOAD_EX_W_SLOT: crate::sys::detour::DetourSlot<LoadLibraryExWFn> =
    crate::sys::detour::DetourSlot::new();

const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
const LOAD_LIBRARY_SEARCH_APPLICATION_DIR: u32 = 0x0000_0200;
const LOAD_LIBRARY_SEARCH_USER_DIRS: u32 = 0x0000_0400;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;

fn is_system32_only_search(flags: u32) -> bool {
    (flags & LOAD_LIBRARY_SEARCH_SYSTEM32) != 0
        && (flags
            & (LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
                | LOAD_LIBRARY_SEARCH_APPLICATION_DIR
                | LOAD_LIBRARY_SEARCH_USER_DIRS
                | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS))
            == 0
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn load_library_ex_w_hook(
        name: *const u16,
        file: *mut core::ffi::c_void,
        flags: u32,
    ) -> *mut core::ffi::c_void {
        let Some(real) = LOAD_EX_W_SLOT.get() else {
            return ptr::null_mut();
        };
        let handle = unsafe { real.call(name, file, flags) };
        if !handle.is_null() || name.is_null() || is_system32_only_search(flags) {
            return handle;
        }
        let saved_err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        thread_local!(static INSIDE: Cell<bool> = const { Cell::new(false) });
        if INSIDE.with(|i| i.replace(true)) {
            return handle;
        }
        struct Leave {
            err: u32,
            restore: bool,
        }
        impl Drop for Leave {
            fn drop(&mut self) {
                INSIDE.with(|i| i.set(false));
                if self.restore {
                    unsafe { windows_sys::Win32::Foundation::SetLastError(self.err) };
                }
            }
        }
        let mut leave = Leave {
            err: saved_err,
            restore: true,
        };
        let Some(plugin_dir) = PLUGIN_DLL_DIR.get() else {
            return handle;
        };
        let mut len = 0usize;
        while len < 512 && unsafe { *name.add(len) } != 0 {
            len += 1;
        }
        if len == 0 || len == 512 {
            return handle;
        }
        let slice = unsafe { std::slice::from_raw_parts(name, len) };
        let req = String::from_utf16_lossy(slice);
        let Some(full) = resolve_plugin_dll(plugin_dir, &req) else {
            return handle;
        };
        let Some(full_str) = full.to_str() else {
            return handle;
        };
        let w = wide(full_str);
        let retry = unsafe { real.call(w.as_ptr(), file, flags) };
        if !retry.is_null() {
            leave.restore = false;
            log!(
                "loader: resolved bare '{}' from semicolon install path -> {}",
                req,
                full.display()
            );
            return retry;
        }
        handle
    }
}

/// Hooks `KERNELBASE.dll!LoadLibraryExW` when the install path contains `;` so bare
/// native plugin lookups fall back to `<exe_dir>/<stem>_Data/Plugins/<arch>/<name>`.
/// (`SetDllDirectoryW` rejects paths containing `;` with `ERROR_INVALID_PARAMETER`.)
fn ensure_plugin_dll_dir(exe: &Path) {
    let Some(plugin_dir) = find_plugin_dll_dir(exe) else {
        return;
    };
    let _ = PLUGIN_DLL_DIR.set(plugin_dir.clone());
    let kb = unsafe { GetModuleHandleW(wide("KERNELBASE.dll").as_ptr()) };
    if kb.is_null() {
        return;
    }
    let Some(addr) = (unsafe { GetProcAddress(kb, c"LoadLibraryExW".as_ptr().cast()) }) else {
        return;
    };
    if LOAD_EX_W_SLOT.arm_at(
        addr as usize,
        load_library_ex_w_hook as LoadLibraryExWFn,
        "loader:",
        "LoadLibraryExW",
    ) {
        log!(
            "loader: install path contains ';'; hooked LoadLibraryExW for {}",
            plugin_dir.display()
        );
    }
}

/// Asks the loader to say when a module loads. False when it can't (a Wine without
/// `LdrRegisterDllNotification`, or one that refuses it): `poll_modules` stands in.
fn register_notification() -> bool {
    let wide: Vec<u16> = OsStr::new("ntdll.dll")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let ntdll = unsafe { GetModuleHandleW(wide.as_ptr()) };
    if ntdll.is_null() {
        log!(
            "LdrRegisterDllNotification: ntdll not loaded{}",
            crate::sys::wine::tag()
        );
        return false;
    }
    let Some(proc) =
        (unsafe { GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) })
    else {
        log!(
            "LdrRegisterDllNotification missing{}",
            crate::sys::wine::tag()
        );
        return false;
    };
    type Reg = unsafe extern "system" fn(
        u32,
        *const core::ffi::c_void,
        *mut core::ffi::c_void,
        *mut *mut core::ffi::c_void,
    ) -> i32;
    let reg: Reg = unsafe { mem::transmute(proc) };
    let mut cookie = ptr::null_mut();
    let status = unsafe {
        reg(
            0,
            on_dll as *const core::ffi::c_void,
            ptr::null_mut(),
            &mut cookie,
        )
    };
    if status < 0 {
        log!(
            "LdrRegisterDllNotification failed {status:#x}{}",
            crate::sys::wine::tag()
        );
        return false;
    }
    STATE.cookie.store(cookie, Ordering::Relaxed);
    true
}

/// Without load notifications, the loader's list is read now and again for modules not
/// seen yet, so an SDK the game loads later (most load theirs after start-up) is still
/// hooked, if a little after its load rather than before LoadLibrary returns.
fn poll_modules() {
    const EVERY: std::time::Duration = std::time::Duration::from_millis(200);
    log!(
        "module watch: no load notifications; checking the loaded modules every {} ms instead",
        EVERY.as_millis()
    );
    let _ = std::thread::Builder::new()
        .name("peerparty-modules".into())
        .spawn(|| {
            loop {
                std::thread::sleep(EVERY);
                let mods = loaded_modules();
                let live: HashSet<usize> = mods.iter().map(|m| m.base as usize).collect();
                let (seen, unloaded) = {
                    let s = crate::sys::lock(&STATE.seen);
                    let unloaded: Vec<usize> =
                        s.iter().copied().filter(|b| !live.contains(b)).collect();
                    (s.clone(), unloaded)
                };
                for base in unloaded {
                    on_module_unloaded(base);
                }
                crate::sys::lock(&STATE.attached_sdks).retain(|_, (b, _)| live.contains(b));
                for m in mods {
                    if sdk::is_anticheat(&m.name) || sdk::is_anticheat(&m.full) {
                        refuse(&m);
                    }
                    if !seen.contains(&(m.base as usize)) {
                        watch_module(m);
                    }
                }
            }
        });
}

/// Whether this thread is inside a module load (PeerParty's load notification or its
/// own start, both under the loader lock): nothing here may wait on another thread,
/// which would need that lock to load anything.
pub fn in_loader() -> bool {
    DEPTH.with(|d| d.get()) > 0 || starting()
}

/// Whether this thread is in the hook's own start (`init`): under the loader lock, before
/// the game's entry point, so no thread of the game's can be in a function being hooked.
pub fn starting() -> bool {
    STARTING.with(Cell::get)
}

/// Whether `kind` keeps process-wide detours and swap tables for one module at a time.
fn single_instance_sdk(kind: sdk::Sdk) -> bool {
    !matches!(kind, sdk::Sdk::SteamClient | sdk::Sdk::PlayFabCore)
}

/// Returns the first module's path if `kind` is already hooked. When `claim` is true,
/// records `(base, full)` as the hooked module for `kind` if none is yet.
fn already_attached_sdk(kind: sdk::Sdk, base: usize, full: &str, claim: bool) -> Option<String> {
    if !single_instance_sdk(kind) {
        return None;
    }
    claim_sdk(
        &mut crate::sys::lock(&STATE.attached_sdks),
        kind,
        base,
        full,
        claim,
    )
}

fn claim_sdk(
    attached: &mut HashMap<sdk::Sdk, (usize, String)>,
    kind: sdk::Sdk,
    base: usize,
    full: &str,
    claim: bool,
) -> Option<String> {
    if let Some((_, first)) = attached.get(&kind) {
        return Some(first.clone());
    }
    if claim {
        attached.insert(kind, (base, full.to_string()));
    }
    None
}

fn release_attached_sdk(attached: &mut HashMap<sdk::Sdk, (usize, String)>, base: usize) {
    attached.retain(|_, (b, _)| *b != base);
}

fn watch_module(m: Mod) {
    if DEPTH.with(|d| d.get()) > 0 {
        PENDING.with(|p| p.borrow_mut().push(m));
        return;
    }
    DEPTH.with(|d| d.set(1));
    let mut batch = vec![m];
    while let Some(m) = batch.pop() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| consider(m)));
        let more: Vec<Mod> = PENDING.with(|p| p.borrow_mut().drain(..).collect());
        batch.extend(more);
    }
    DEPTH.with(|d| d.set(0));
}

fn consider(m: Mod) {
    if sdk::is_anticheat(&m.name) || sdk::is_anticheat(&m.full) {
        refuse(&m);
    }
    {
        let mut seen = crate::sys::lock(&STATE.seen);
        if !seen.insert(m.base as usize) {
            return;
        }
    }
    // Modules loaded before this one have bound their imports by now. A game that
    // imports an SDK statically never asks GetProcAddress for it, and only its import
    // slots lead it to PeerParty's functions.
    crate::sys::swap::module_loaded();
    crate::sys::swap::patch_imports();
    crate::gfwl::on_module_loaded(m.base as usize, &m.full);
    let listed = attach_listed_curl(&m);
    let table = match unsafe { pe::exports(m.base.cast()) } {
        Ok(t) => t,
        Err(e) => {
            if noteworthy(&m.name) {
                log!("module {} ({e})", m.full);
            }
            return;
        }
    };
    let names: Vec<&str> = table.code.iter().map(|e| e.name.as_str()).collect();
    let kind = sdk::identify_module(&m.name, &names);
    if kind.is_some_and(|k| k != sdk::Sdk::SteamClient) {
        crate::child::sdk_loaded(&m.name);
    }
    if let Some(kind) = kind {
        consider_sdk_module(&m, kind, &table);
    } else {
        consider_non_sdk_module(&m, &table, &names, listed);
    }
}

/// Hooks a listed module's curl by signature, or auto-discovers static libcurl/OpenSSL.
fn attach_listed_curl(m: &Mod) -> bool {
    if !crate::curl::enabled() {
        return false;
    }
    if let Some(hooks) = crate::config::hooks::for_module(&m.name, m.base as usize, &m.full) {
        crate::curl::attach_listed(m.base as usize, &m.name, hooks);
        return true;
    }
    crate::curl::auto::attach(m.base as usize, &m.name, &m.full);
    false
}

fn log_already_attached(m: &Mod, kind: sdk::Sdk, first: &str) {
    log!(
        "module {} base={:p} sdk={} left untouched ({} is already hooked)",
        m.full,
        m.base,
        sdk::label(kind),
        first
    );
}

fn defer_packed_module(m: &Mod) {
    log!(
        "module {} is packed: hooking it once it has unpacked",
        m.full
    );
    crate::sys::swap::leave_alone(m.base as usize);
    if wrap_entry(m.base as usize) {
        log!(
            "module {} starts through peerparty: hooked as soon as its start-up returns",
            m.full
        );
    }
    crate::sys::lock(&STATE.seen).remove(&(m.base as usize));
    {
        let mut packed = crate::sys::lock(&STATE.packed);
        if !packed.iter().any(|(b, _, _, _)| *b == m.base as usize) {
            packed.push((m.base as usize, m.full.clone(), m.name.clone(), false));
        }
    }
    if !STATE.any_packed.swap(true, Ordering::AcqRel) {
        start_packed_poller();
    }
}

fn notify_disabled_sdk_layer(kind: sdk::Sdk) {
    if !crate::net::enabled() {
        return;
    }
    // A service the player turned off: the overlay says what that costs.
    let layer = match kind {
        sdk::Sdk::SteamApi => Some("steam"),
        sdk::Sdk::Eos => Some("eos"),
        sdk::Sdk::Party | sdk::Sdk::PartyXbl => Some("party"),
        sdk::Sdk::PlayFabCore => Some("playfab"),
        sdk::Sdk::PlayFabMultiplayer => Some("pfmp"),
        sdk::Sdk::Galaxy => Some("galaxy"),
        sdk::Sdk::Vivox => Some("vivox"),
        sdk::Sdk::Odin => Some("odin"),
        sdk::Sdk::Agora => Some("agora"),
        sdk::Sdk::Shift => Some("shift"),
        sdk::Sdk::Discord | sdk::Sdk::DiscordSocial => Some("discord"),
        sdk::Sdk::SteamClient => None,
    };
    if let Some(layer) = layer {
        crate::net::needed_but_off(layer);
    }
}

fn attach_sdk_layer(
    m: &Mod,
    kind: sdk::Sdk,
    exports: &[pe::Export],
    typed: &mut crate::steam::Typed,
) {
    match kind {
        sdk::Sdk::Eos => {
            if crate::net::enabled() {
                // In every mode: a game PeerParty started stays PeerParty's.
                typed.skip.extend(crate::eos::answer_restart_check(exports));
            }
            if crate::eos::enabled()
                && !crate::net::skip("eos")
                && !crate::config::modes::official_now("eos")
            {
                let mine = crate::eos::attach(m.base as usize, &m.name, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::Party => {
            if crate::net::enabled()
                && !crate::net::skip("party")
                && !crate::config::modes::official_now("playfab")
            {
                let mine = crate::playfab::party::attach(m.base as usize, &m.name, exports);
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::PartyXbl => {
            if crate::net::enabled()
                && !crate::net::skip("party")
                && !crate::config::modes::official_now("playfab")
            {
                let mine = crate::playfab::party::xbl::attach(m.base as usize, &m.name, exports);
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::PlayFabCore => {
            if crate::net::enabled()
                && !crate::net::skip("playfab")
                && !crate::config::modes::official_now("playfab")
            {
                crate::playfab::core_loaded(&m.name, exports);
            }
        }
        sdk::Sdk::PlayFabMultiplayer => {
            if crate::net::enabled()
                && !crate::net::skip("pfmp")
                && !crate::config::modes::official_now("playfab")
            {
                let mine = crate::playfab::mp::attach(m.base as usize, &m.name, exports);
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::Galaxy => {
            if crate::net::enabled()
                && !crate::net::skip("galaxy")
                && !crate::config::modes::official_now("galaxy")
            {
                let mine = crate::galaxy::attach(m.base as usize, &m.name, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::Discord => {
            if crate::net::enabled()
                && !crate::net::skip("discord")
                && !crate::config::modes::official_now("discord")
            {
                let mine = crate::discord::attach(m.base as usize, &m.name, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::DiscordSocial => {
            if crate::net::enabled()
                && !crate::net::skip("discord")
                && !crate::config::modes::official_now("discord")
            {
                let mine = crate::discord::attach_social(m.base as usize, &m.name, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::Vivox => {
            // Whether PeerParty answers is decided at the game's first Vivox call, not here
            // under the loader lock (it asks whether the game's Unity sign-in is ours).
            if crate::net::enabled() && !crate::net::skip("vivox") {
                typed.skip.extend(crate::voice::vivox::attach(
                    m.base as usize,
                    &m.name,
                    exports,
                ));
            }
        }
        sdk::Sdk::Odin => {
            if crate::net::enabled()
                && !crate::net::skip("odin")
                && crate::config::HookConfig::global().sdk.odin != Some(false)
            {
                typed.skip.extend(crate::voice::odin::attach(
                    m.base as usize,
                    &m.name,
                    exports,
                ));
            }
        }
        sdk::Sdk::Agora => {
            if crate::net::enabled()
                && !crate::net::skip("agora")
                && crate::config::HookConfig::global().sdk.agora != Some(false)
            {
                typed.skip.extend(crate::voice::agora::attach(
                    m.base as usize,
                    &m.name,
                    exports,
                ));
            }
        }
        sdk::Sdk::SteamApi => {
            if crate::net::enabled()
                && !crate::net::skip("steam")
                && !crate::config::modes::official_now("steam")
            {
                crate::steam::lan::attach(m.base as usize, &m.name, exports);
                let mine = crate::steam::obj::attach(m.base as usize, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::SteamClient | sdk::Sdk::Shift => {}
    }
}

fn consider_sdk_module(m: &Mod, kind: sdk::Sdk, table: &pe::ExportTable) {
    if let Some(first) = already_attached_sdk(kind, m.base as usize, &m.full, false) {
        log_already_attached(m, kind, &first);
        return;
    }
    if still_packed(&table.code) {
        defer_packed_module(m);
        return;
    }
    if let Some(first) = already_attached_sdk(kind, m.base as usize, &m.full, true) {
        log_already_attached(m, kind, &first);
        return;
    }
    let anticheat = table
        .code
        .iter()
        .filter(|e| e.name.contains("AntiCheat") || e.name.contains("EasyAntiCheat"))
        .count();
    // The call-logging hooks are diagnostics only. Steam's own client DLL is never
    // patched: PeerParty's Steam layer works through steam_api.
    // Nor is Vivox's, ODIN's, or Agora's: their calls are taken over by name only.
    let watch = kind != sdk::Sdk::SteamClient
        && kind != sdk::Sdk::Vivox
        && kind != sdk::Sdk::Odin
        && kind != sdk::Sdk::Agora
        && (kind != sdk::Sdk::Shift || peerparty_hook_shift::trace::enabled())
        && !crate::net::skip("calls");
    let mut typed = if watch {
        crate::steam::attach(kind, &table.code)
    } else {
        crate::steam::Typed {
            skip: Default::default(),
            hooked: 0,
        }
    };
    notify_disabled_sdk_layer(kind);
    attach_sdk_layer(m, kind, &table.code, &mut typed);
    // An SDK whose names the swap answers is logged through it, its code untouched.
    let swapped = crate::sys::swap::registered(m.base as usize);
    let summary = if watch {
        crate::sys::hook::install(&table.code, &typed.skip, swapped.then_some(m.base as usize))
    } else {
        crate::sys::hook::Summary {
            hooked: 0,
            failed: 0,
            samples: Vec::new(),
        }
    };
    if swapped {
        // After hook::install so unreplaced static imports receive its call-logging stubs.
        // Importers already bound (the game's exe, when the hook came in after
        // start-up) are pointed here now; the rest on a later module's load.
        crate::sys::swap::patch_imports();
    }
    log!(
        "module {} base={:p} sdk={} exports={} forwarders={} skipped={} anticheat_unhooked={} hooked={} typed={} failed={} calls_logged={}",
        m.full,
        m.base,
        sdk::label(kind),
        table.code.len(),
        table.forwarders,
        table.skipped,
        anticheat,
        summary.hooked,
        typed.hooked,
        summary.failed,
        if !watch {
            "off"
        } else if swapped {
            "by name (code untouched)"
        } else {
            "in the code"
        }
    );
    for sample in &summary.samples {
        log!("hook failed {sample}");
    }
    if kind == sdk::Sdk::Eos && anticheat > 0 {
        log!(
            "eos anti-cheat exports present: not detoured; with the EOS layer on, starting a session stops the game and the rest fail as offline"
        );
    }
}

fn consider_non_sdk_module(m: &Mod, table: &pe::ExportTable, names: &[&str], listed: bool) {
    let vr_kinds = crate::vr::identify(names.iter().copied());
    if !vr_kinds.is_empty() {
        for vr in vr_kinds {
            crate::vr::attach(&m.full, vr, &table.code);
        }
    } else if crate::video::is_graphics_module(&m.name) {
        crate::video::module_loaded(&m.name, m.base);
    } else if is_input_module(&m.name) {
        crate::input::module_loaded(&m.name);
    } else if m.name.eq_ignore_ascii_case("mmdevapi.dll") {
        crate::input::audio_loaded();
    } else if m.name.eq_ignore_ascii_case("xgameruntime.dll") {
        attach_xgameruntime(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("ws2_32.dll") {
        attach_ws2_32(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("iphlpapi.dll") {
        attach_iphlpapi(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("kernelbase.dll") {
        attach_kernelbase(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("crypt32.dll") {
        attach_crypt32(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("sspicli.dll") {
        attach_sspicli(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("xcurl.dll") {
        attach_xcurl(m, &table.code);
    } else if !listed && table.code.iter().any(|e| e.name == "curl_easy_setopt") {
        // libcurl in a DLL of its own (any name): its TLS isn't crypt32's (curl/tls.rs).
        if crate::curl::enabled() {
            crate::curl::attach_library(&m.name, &table.code);
        }
    } else if !listed
        && table.code.iter().any(|e| e.name == "MatcherCreate")
        && table.code.iter().any(|e| e.name == "MatcherConnect")
    {
        crate::normcore::attach_native(&m.name, &table.code);
    } else if m.name.eq_ignore_ascii_case("winhttp.dll") {
        attach_winhttp(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("wininet.dll") {
        attach_wininet(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("user32.dll") {
        attach_user32(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("dnsapi.dll") {
        attach_dnsapi(m, &table.code);
    } else if noteworthy(&m.name) {
        log!(
            "module {} (no sdk signature, {} exports)",
            m.full,
            table.code.len()
        );
    }
}

fn is_input_module(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("xinput")
        || name.eq_ignore_ascii_case("dinput8.dll")
        || name.eq_ignore_ascii_case("dinput.dll")
        || name.eq_ignore_ascii_case("winmm.dll")
        || name.eq_ignore_ascii_case("gameinput.dll")
        || name.eq_ignore_ascii_case("gameinputredist.dll")
        || name.eq_ignore_ascii_case("windows.gaming.input.dll")
        || name.eq_ignore_ascii_case("combase.dll")
}

fn attach_xgameruntime(m: &Mod, exports: &[pe::Export]) {
    if crate::net::enabled() && !crate::child::is_helper() {
        crate::net::needed_but_off("xgameui");
    }
    if crate::net::enabled() && !crate::net::skip("xgameui") && !crate::child::is_helper() {
        let n = crate::xboxlive::ui::attach(exports);
        log!("xgameui {} hooked {n}", m.full);
    }
}

fn attach_ws2_32(m: &Mod, exports: &[pe::Export]) {
    let vlan_on = crate::net::vlan::enabled();
    if vlan_on {
        crate::net::vlan::init();
    }
    let n = if crate::net::skip("dns") && !vlan_on {
        0
    } else {
        crate::net::dns::attach_winsock(exports)
    };
    log!("dns {} hooked {n}", m.full);
    let n = crate::net::ipfwd::attach_winsock(exports);
    if n > 0 {
        log!("ipfwd {} hooked {n}", m.full);
    }
    if vlan_on {
        let vn = crate::net::vlan::attach_winsock(exports);
        if vn > 0 {
            log!("vlan {} hooked {vn}", m.full);
        }
    }
}

fn attach_iphlpapi(m: &Mod, exports: &[pe::Export]) {
    if crate::net::vlan::enabled() {
        let n = crate::net::vlan::attach_iphlpapi(exports);
        if n > 0 {
            log!("vlan {} hooked {n}", m.full);
        }
    }
}

fn attach_kernelbase(m: &Mod, exports: &[pe::Export]) {
    if crate::window::virtual_size().is_some() {
        let n = crate::screen_prefs::attach_kernelbase(exports);
        log!("screen {} hooked {n}", m.full);
    }
    if crate::instance::enabled() {
        let n = crate::instance::attach_kernelbase(exports);
        log!("instance {} hooked {n}", m.full);
    }
    let saves = crate::saves::enabled() || crate::saves::own_saves() || crate::saves::watching();
    // A copy in a pane opens an Unreal game's settings file as saves/screen_ini.rs
    // says, from the game's first read of it; official Demonware sessions snapshot
    // finalized files from the game's LPC cache for later LAN runs.
    if saves
        || crate::window::virtual_size().is_some()
        || crate::demonware::storage::harvest_wanted()
    {
        let n = crate::saves::attach_kernelbase(exports);
        log!("saves {} file hooks {n}", m.full);
    }
    if saves {
        let n = crate::saves::registry::attach_kernelbase(exports);
        log!("saves {} registry hooks {n}", m.full);
    }
    let swaps = crate::net::enabled() && !crate::net::skip("swap");
    if swaps || crate::vr::needs_lookups() {
        let n = crate::sys::swap::attach_kernelbase(exports);
        if swaps {
            log!("swap ready for {} ({n})", m.full);
        } else {
            log!(
                "swap: GetProcAddress hooked for VR lookups only (split screen, the network layer {}) ({n})",
                if crate::net::enabled() {
                    "with swaps skipped"
                } else {
                    "off"
                }
            );
        }
    }
    if crate::net::enabled() && !crate::net::skip("invite") && !crate::child::is_helper() {
        crate::invite::start();
    }
    if crate::net::enabled() || crate::window::virtual_size().is_some() {
        crate::sys::exitlog::attach(exports);
    }
    // A split-screen copy's console programs are started without a console window
    // (child.rs `hidden_console`), whether or not they're followed.
    let split = crate::window::wants_hooks();
    if crate::child::enabled() || split {
        let n = crate::child::attach_kernelbase(exports);
        if crate::child::enabled() {
            log!("child: following the processes {} starts ({n})", m.full);
        } else {
            log!(
                "child: the processes {} starts are watched for console windows only (a split-screen copy) ({n})",
                m.full
            );
        }
    }
    if split {
        crate::child::note_own_console();
    }
}

fn attach_crypt32(m: &Mod, exports: &[pe::Export]) {
    // PeerParty's HTTPS server answers the services in `https::services()`: its
    // certificate check is needed unless every one of them is off for this game, its
    // layer turned off or its mode set to the official servers.
    let https = crate::https::services().iter().any(|s| {
        !crate::net::skip(s.name)
            && crate::config::modes::mode(s.name) != crate::config::modes::Mode::Official
    });
    if https && crate::https::attach_crypt32(exports) {
        log!(
            "tls {} certificate check noted (hooked only once PeerParty's HTTPS server starts)",
            m.full
        );
    }
}

fn attach_sspicli(m: &Mod, exports: &[pe::Export]) {
    if crate::hub::SCHANNEL.iter().any(|s| (s.active_or_wanted)()) {
        let n = crate::demonware::schannel::attach(exports);
        log!(
            "schannel {} hooked {n} (SChannel's certificate check, for PeerParty's own hosts only)",
            m.full
        );
    }
}

fn attach_xcurl(m: &Mod, exports: &[pe::Export]) {
    if crate::net::enabled() && !crate::net::skip("xboxlive") && crate::curl::trace() {
        crate::curl::attach_xcurl(&m.name, exports);
    }
}

fn attach_winhttp(m: &Mod, exports: &[pe::Export]) {
    if crate::net::enabled() && crate::curl::trace() {
        let n = crate::xboxlive::winhttp::attach(exports);
        log!(
            "winhttp {} hooked {n} (service HTTP calls are traced)",
            m.full
        );
    } else if crate::https::learn::wanted() {
        let n = crate::https::learn::attach_winhttp(exports);
        if n > 0 {
            log!(
                "https-learn {} hooked {n} (pre-DNS BaaS host auto-discovery)",
                m.full
            );
        }
    }
}

fn attach_wininet(m: &Mod, exports: &[pe::Export]) {
    if crate::https::learn::wanted() {
        let n = crate::https::learn::attach_wininet(exports);
        if n > 0 {
            log!(
                "https-learn {} hooked {n} (pre-DNS BaaS host auto-discovery)",
                m.full
            );
        }
    }
}

fn attach_user32(m: &Mod, exports: &[pe::Export]) {
    if crate::instance::enabled() {
        let n = crate::instance::attach_user32(exports);
        log!("instance {} hooked {n}", m.full);
    }
    if crate::window::wants_hooks() {
        let n = crate::window::attach_user32(exports);
        log!("window {} hooked {n}", m.full);
    }
}

fn attach_dnsapi(m: &Mod, exports: &[pe::Export]) {
    let n = if crate::net::skip("dns") {
        0
    } else {
        crate::net::dns::attach_dnsapi(exports)
    };
    log!("dns {} hooked {n}", m.full);
}

/// Whether a module's code hasn't been unpacked yet: the first bytes of several of its
/// exports are all zero (real code never starts with `add [rax], al` everywhere).
fn still_packed(exports: &[pe::Export]) -> bool {
    let sample: Vec<&pe::Export> = exports
        .iter()
        .step_by((exports.len() / 8).max(1))
        .take(8)
        .collect();
    !sample.is_empty()
        && sample.iter().all(|e| {
            let addr = e.addr as usize;
            if !crate::sys::read::readable(addr, 8) {
                return true;
            }
            let bytes = unsafe { std::slice::from_raw_parts(e.addr as *const u8, 8) };
            bytes.iter().all(|b| *b == 0)
        })
}

/// Whether every sampled export has code now.
fn unpacked(base: usize) -> bool {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleHandleExW,
    };
    struct Pinned(windows_sys::Win32::Foundation::HMODULE);
    impl Drop for Pinned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { FreeLibrary(self.0) };
            }
        }
    }
    let _pinned = if in_loader() {
        if !crate::sys::read::readable(base, 64) {
            return false;
        }
        None
    } else {
        let mut h = ptr::null_mut();
        if unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                base as *const u16,
                &mut h,
            )
        } == 0
        {
            return false;
        }
        let guard = Pinned(h);
        if h as usize != base {
            return false;
        }
        Some(guard)
    };
    let Ok(t) = (unsafe { pe::exports(base as *const u8) }) else {
        return false;
    };
    let sample: Vec<&pe::Export> = t
        .code
        .iter()
        .step_by((t.code.len() / 8).max(1))
        .take(8)
        .collect();
    !sample.is_empty()
        && sample.iter().all(|e| {
            let addr = e.addr as usize;
            if !crate::sys::read::readable(addr, 8) {
                return false;
            }
            let bytes = unsafe { std::slice::from_raw_parts(e.addr as *const u8, 8) };
            bytes.iter().any(|b| *b != 0)
        })
}

type DllMain = unsafe extern "system" fn(usize, u32, usize) -> i32;

/// Points the loader's record of a packed module at `packed_entry`, so its start-up
/// (where it unpacks) runs with GetProcAddress unhooked, and the module is hooked as soon as it returns, before
/// `LoadLibrary` returns to the game. The module's own code isn't touched.
fn wrap_entry(base: usize) -> bool {
    under_loader_lock(|| {
        let Some(ptr) = ldr_entry(base) else {
            return false;
        };
        let entry = unsafe { &mut *ptr };
        let original = entry.entry_point as usize;
        if original == 0 || original == packed_entry as *const () as usize {
            return false;
        }
        crate::sys::lock(&STATE.wrapped).insert(base, original);
        entry.entry_point = packed_entry as *mut core::ffi::c_void;
        true
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn packed_entry(module: usize, reason: u32, reserved: usize) -> i32 {
        let Some(original) = crate::sys::lock(&STATE.wrapped).get(&module).copied() else {
            return 1;
        };
        let original: DllMain = unsafe { std::mem::transmute(original) };
        // DLL_PROCESS_ATTACH
        if reason != 1 {
            return unsafe { original(module, reason, reserved) };
        }
        let ok = {
            let _paused = crate::sys::swap::pause_guard();
            unsafe { original(module, reason, reserved) }
        };
        if ok != 0 {
            recheck(Some(module));
        }
        ok
    }
}

/// The game looked up a function in `module`: if it's a packed module waiting, it has
/// finished loading (and unpacking), so hook it now, before the lookup returns.
pub fn looked_up(module: usize) {
    if STATE.any_packed.load(Ordering::Relaxed) {
        recheck(Some(module));
    }
}

/// Hooks waiting packed modules that are ready: `module` if given (it's loaded),
/// else (the poller) those whose code was already there on the previous poll.
fn recheck(module: Option<usize>) {
    // Checked with PACKED let go: `unpacked` pins the module, and its last FreeLibrary can
    // unload it on this thread, whose unload notice (`on_dll`) takes PACKED.
    let bases: Vec<usize> = crate::sys::lock(&STATE.packed)
        .iter()
        .map(|(b, _, _, _)| *b)
        .filter(|b| module.is_none_or(|m| m == *b))
        .collect();
    let now: HashMap<usize, bool> = bases.into_iter().map(|b| (b, unpacked(b))).collect();
    let ready: Vec<(usize, String, String)> = {
        let mut list = crate::sys::lock(&STATE.packed);
        let mut ready = Vec::new();
        list.retain_mut(|(base, full, name, seen)| {
            let Some(&now) = now.get(base) else {
                return true;
            };
            let done = match module {
                Some(_) => now,
                None => {
                    let stable = now && *seen;
                    *seen = now;
                    stable
                }
            };
            if done {
                ready.push((*base, full.clone(), name.clone()));
            }
            !done
        });
        ready
    };
    for (base, full, name) in ready {
        log!("module {full} has unpacked");
        watch_module(Mod {
            base: base as *mut core::ffi::c_void,
            full,
            name,
        });
    }
}

/// A fallback for a packed module nothing else rechecks: polls for a minute.
fn start_packed_poller() {
    let spawned = std::thread::Builder::new()
        .name("peerparty-unpack".into())
        .spawn(|| {
            for _ in 0..1200 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                {
                    let packed = crate::sys::lock(&STATE.packed);
                    if packed.is_empty() {
                        STATE.any_packed.store(false, Ordering::Release);
                        return;
                    }
                }
                recheck(None);
            }
            if crate::sys::lock(&STATE.packed).is_empty() {
                STATE.any_packed.store(false, Ordering::Release);
            }
        });
    if spawned.is_err() {
        STATE.any_packed.store(false, Ordering::Release);
    }
}

fn noteworthy(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "steam", "playfab", "party", "eos", "photon", "easyanti", "battleye", "beclient",
    ]
    .iter()
    .any(|k| n.contains(k))
}

fn refuse(m: &Mod) -> ! {
    stop(&format!("anti-cheat module {}", m.full))
}

/// Ends a game that uses anti-cheat: PeerParty isn't for those games (LEGAL.md).
pub(crate) fn stop(what: &str) -> ! {
    log!("refusing to start: {what}");
    log::line(format_args!(""));
    unsafe { TerminateProcess(GetCurrentProcess(), 1) };
    std::process::abort();
}

fn module_path(module: *mut core::ffi::c_void) -> PathBuf {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 {
        return PathBuf::from("unknown");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]))
}

#[repr(C)]
struct ListEntry {
    flink: *mut ListEntry,
    blink: *mut ListEntry,
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct PebLdr {
    length: u32,
    initialized: u8,
    _pad: [u8; 3],
    ss_handle: *mut core::ffi::c_void,
    in_load_order: ListEntry,
}

#[repr(C)]
struct LdrEntry {
    in_load_order: ListEntry,
    in_memory_order: ListEntry,
    in_init_order: ListEntry,
    dll_base: *mut core::ffi::c_void,
    entry_point: *mut core::ffi::c_void,
    // repr(C) adds the 4 bytes of padding x64 has here; x86 has none.
    size_of_image: u32,
    full_dll_name: UnicodeString,
    base_dll_name: UnicodeString,
}

#[repr(C)]
struct LdrNote {
    flags: u32,
    full_dll_name: *const UnicodeString,
    base_dll_name: *const UnicodeString,
    dll_base: *mut core::ffi::c_void,
    size_of_image: u32,
}

/// (base, full path) of every loaded module.
pub(crate) fn modules_full() -> Vec<(usize, String)> {
    loaded_modules()
        .into_iter()
        .map(|m| (m.base as usize, m.full))
        .collect()
}

/// (base, file name) of every loaded module.
pub(crate) fn modules() -> Vec<(usize, String)> {
    loaded_modules()
        .into_iter()
        .map(|m| (m.base as usize, m.name))
        .collect()
}

fn loaded_modules() -> Vec<Mod> {
    under_loader_lock(|| {
        ldr_entries()
            .into_iter()
            .map(|e| {
                let e = unsafe { &*e };
                let full = utf16(&e.full_dll_name);
                let name = file_name(utf16(&e.base_dll_name), &full);
                Mod {
                    base: e.dll_base,
                    full,
                    name,
                }
            })
            .collect()
    })
}

/// Runs `f` holding the loader lock, so no other thread loads or unloads a module (and
/// frees its record) while `f` walks the loader's list. The lock is only tried for, for
/// up to about 200 ms: a thread holding it (a module's DllMain, or `on_dll`) may be
/// waiting for a lock the caller holds, and waiting on it outright could deadlock the
/// game. Not got by then, `f` runs without it, as it always did before. On a thread that
/// already holds it (`on_dll` runs under it) it's taken again at once.
fn under_loader_lock<R>(f: impl FnOnce() -> R) -> R {
    const TRY_ONLY: u32 = 2;
    const ACQUIRED: u32 = 1;
    let Some((lock, unlock)) = *STATE.loader_lock_fns else {
        return f();
    };
    let mut cookie = 0usize;
    let mut held = false;
    for attempt in 0..200 {
        let mut disposition = 0u32;
        let status = unsafe { lock(TRY_ONLY, &mut disposition, &mut cookie) };
        if status < 0 {
            break;
        }
        if disposition == ACQUIRED {
            held = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(if attempt < 20 {
            0
        } else {
            1
        }));
    }
    struct Guard(LdrUnlockFn, usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { (self.0)(0, self.1) };
        }
    }
    let _guard = held.then_some(Guard(unlock, cookie));
    f()
}
/// The loader's record of the module at `base`. Call under `under_loader_lock`.
fn ldr_entry(base: usize) -> Option<*mut LdrEntry> {
    ldr_entries()
        .into_iter()
        .find(|e| unsafe { (**e).dll_base as usize } == base)
}

/// The loader's list of modules. Call under `under_loader_lock`: a module unloaded
/// mid-walk frees its record.
fn ldr_entries() -> Vec<*mut LdrEntry> {
    let mut peb: *const u8;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[0x60]",
            out(reg) peb,
            options(nostack, preserves_flags),
        );
    }
    #[cfg(target_arch = "x86")]
    unsafe {
        core::arch::asm!(
            "mov {}, fs:[0x30]",
            out(reg) peb,
            options(nostack, preserves_flags),
        );
    }
    if peb.is_null() {
        return Vec::new();
    }
    // PEB.Ldr follows two pointer-sized fields after 4 bytes of flags.
    let ldr_offset = if cfg!(target_pointer_width = "64") {
        0x18
    } else {
        0x0c
    };
    let ldr = unsafe { peb.add(ldr_offset).cast::<*const PebLdr>().read() };
    if ldr.is_null() {
        return Vec::new();
    }
    let head = unsafe { &(*ldr).in_load_order as *const ListEntry };
    let mut cur = unsafe { (*head).flink };
    let mut out = Vec::new();
    for _ in 0..512 {
        if cur.is_null() || std::ptr::eq(cur, head) {
            break;
        }
        let ptr = cur.cast::<LdrEntry>();
        let entry = unsafe { &*ptr };
        if !entry.dll_base.is_null() {
            out.push(ptr);
        }
        cur = entry.in_load_order.flink;
    }
    out
}

/// A module's file name: the loader's, or else the last part of its path, which may be
/// split by `/` as well as `\` (a Unix path Wine hands over as it is).
fn file_name(name: String, full: &str) -> String {
    if !name.is_empty() {
        return name;
    }
    full.rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_string()
}

fn utf16(u: &UnicodeString) -> String {
    if u.buffer.is_null() || u.length < 2 {
        return String::new();
    }
    let n = u.length as usize / 2;
    let slice = unsafe { std::slice::from_raw_parts(u.buffer, n) };
    String::from_utf16_lossy(slice)
}

fn on_module_unloaded(base: usize) {
    crate::sys::lock(&STATE.seen).remove(&base);
    release_attached_sdk(&mut crate::sys::lock(&STATE.attached_sdks), base);
    crate::sys::lock(&STATE.packed).retain(|(b, _, _, _)| *b != base);
    crate::sys::lock(&STATE.wrapped).remove(&base);
    crate::sys::swap::on_unload(base);
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn on_dll(reason: u32, data: *const LdrNote, _0: *mut core::ffi::c_void) {
        if data.is_null() {
            return;
        }
        if reason == 2 {
            let base = unsafe { (*data).dll_base as usize };
            on_module_unloaded(base);
            return;
        }
        if reason != 1 {
            return;
        }
        let data = unsafe { &*data };
        let full = unsafe { data.full_dll_name.as_ref() }
            .map(utf16)
            .unwrap_or_default();
        let name = file_name(
            unsafe { data.base_dll_name.as_ref() }
                .map(utf16)
                .unwrap_or_default(),
            &full,
        );
        watch_module(Mod {
            base: data.dll_base,
            full,
            name,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryExW;

    #[test]
    fn second_copy_of_a_hooked_sdk_is_left_untouched() {
        let mut attached = HashMap::new();
        assert_eq!(
            claim_sdk(
                &mut attached,
                sdk::Sdk::SteamApi,
                0x1000,
                r"C:\game\steam_api64.dll",
                false
            ),
            None
        );
        assert_eq!(
            claim_sdk(
                &mut attached,
                sdk::Sdk::SteamApi,
                0x1000,
                r"C:\game\steam_api64.dll",
                true
            ),
            None
        );
        assert_eq!(
            claim_sdk(
                &mut attached,
                sdk::Sdk::SteamApi,
                0x2000,
                r"C:\game\wrapper\steam_api64.dll",
                false
            )
            .as_deref(),
            Some(r"C:\game\steam_api64.dll")
        );
        assert_eq!(
            claim_sdk(
                &mut attached,
                sdk::Sdk::SteamApi,
                0x2000,
                r"C:\game\wrapper\steam_api64.dll",
                true
            )
            .as_deref(),
            Some(r"C:\game\steam_api64.dll")
        );
        assert_eq!(
            claim_sdk(
                &mut attached,
                sdk::Sdk::Eos,
                0x3000,
                r"C:\game\EOSSDK-Win64-Shipping.dll",
                true
            ),
            None
        );
        // Unloading an unrelated module keeps the hooked one; unloading the hooked one frees it.
        release_attached_sdk(&mut attached, 0x2000);
        assert_eq!(
            claim_sdk(
                &mut attached,
                sdk::Sdk::SteamApi,
                0x4000,
                r"C:\game\steam_api64.dll",
                false
            )
            .as_deref(),
            Some(r"C:\game\steam_api64.dll")
        );
        release_attached_sdk(&mut attached, 0x1000);
        assert_eq!(
            claim_sdk(
                &mut attached,
                sdk::Sdk::SteamApi,
                0x4000,
                r"C:\game\steam_api64.dll",
                true
            ),
            None
        );
        assert_eq!(
            claim_sdk(
                &mut attached,
                sdk::Sdk::Eos,
                0x5000,
                r"C:\game\other\EOSSDK-Win64-Shipping.dll",
                false
            )
            .as_deref(),
            Some(r"C:\game\EOSSDK-Win64-Shipping.dll")
        );
        assert!(!single_instance_sdk(sdk::Sdk::SteamClient));
        assert!(!single_instance_sdk(sdk::Sdk::PlayFabCore));
        assert!(single_instance_sdk(sdk::Sdk::SteamApi));
    }

    /// A module the loader names without a file name gets its path's last part, split
    /// at either slash (Wine paths).
    #[test]
    fn a_module_without_a_name_takes_its_paths() {
        assert_eq!(
            file_name("steam_api64.dll".into(), r"C:\x\other.dll"),
            "steam_api64.dll"
        );
        assert_eq!(
            file_name(String::new(), r"Z:\home\me\Game\sdk.dll"),
            "sdk.dll"
        );
        assert_eq!(
            file_name(String::new(), r"Z:\home/me/Game/sdk.dll"),
            "sdk.dll"
        );
        assert_eq!(file_name(String::new(), "/home/me/Game/sdk.dll"), "sdk.dll");
        assert_eq!(file_name(String::new(), ""), "");
    }

    #[test]
    fn installs_hooks_on_real_sdk_images() {
        // Maps the DLL without running its DllMain, then hooks the real prologues.
        // The functions are not called: unresolved imports would crash. Steam's client
        // DLL is checked where Steam is installed; PPTEST_SDK_DLLS (PPTEST_SDK_DLLS_X86 for
        // a 32-bit build) adds SDK DLLs copied from games you have installed, separated by `;`, each
        // of which must be recognised as an SDK.
        const DONT_RESOLVE: u32 = 0x1;
        #[cfg(target_arch = "x86")]
        let client = r"C:\Program Files (x86)\Steam\steamclient.dll";
        #[cfg(target_arch = "x86_64")]
        let client = r"C:\Program Files (x86)\Steam\steamclient64.dll";
        let listed = std::env::var(if cfg!(target_arch = "x86") {
            "PPTEST_SDK_DLLS_X86"
        } else {
            "PPTEST_SDK_DLLS"
        })
        .unwrap_or_default();
        let mut cases: Vec<(String, Option<sdk::Sdk>)> =
            vec![(client.to_string(), Some(sdk::Sdk::SteamClient))];
        cases.extend(
            listed
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| (s.to_string(), None)),
        );
        // Earlier runs' copies (made over ten minutes ago: a run going now may be about to
        // load its own) go, unless a process still has one loaded.
        let old = |e: &std::fs::DirEntry| {
            e.metadata()
                .and_then(|m| m.created())
                .is_ok_and(|t| t.elapsed().is_ok_and(|a| a.as_secs() > 600))
        };
        for e in std::fs::read_dir(std::env::temp_dir())
            .into_iter()
            .flatten()
            .flatten()
        {
            if e.file_name()
                .to_string_lossy()
                .starts_with("peerparty-probe-")
                && old(&e)
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let mut ran = 0;
        for (path, expect) in &cases {
            let path = path.as_str();
            if !Path::new(path).is_file() {
                assert!(expect.is_some(), "PPTEST_SDK_DLLS: {path} isn't a file");
                continue;
            }
            ran += 1;
            let file_name = Path::new(path).file_name().unwrap();
            // This process's own copy: a loaded DLL can't be overwritten, and another
            // test run (the 32-bit one, a second checkout) may have its copy loaded now.
            let copy = std::env::temp_dir().join(format!(
                "peerparty-probe-{}-{ran}-{}",
                std::process::id(),
                file_name.to_string_lossy()
            ));
            std::fs::copy(path, &copy).unwrap_or_else(|e| panic!("copy {path}: {e}"));
            let wide: Vec<u16> = OsStr::new(&copy).encode_wide().chain(Some(0)).collect();
            let base = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), DONT_RESOLVE) };
            assert!(
                !base.is_null(),
                "{path}: {}",
                std::io::Error::last_os_error()
            );
            let table = unsafe { pe::exports(base.cast()).unwrap() };
            let names: Vec<&str> = table.code.iter().map(|e| e.name.as_str()).collect();
            let found = sdk::identify(names);
            assert!(
                found.is_some() && (expect.is_none() || found == *expect),
                "{path}: {found:?}"
            );
            let expect = found.unwrap();
            let typed = crate::steam::attach(expect, &table.code);
            let summary = crate::sys::hook::install(&table.code, &typed.skip, None);
            let ok = summary.hooked + typed.hooked;
            assert!(
                ok > 20,
                "{path} hooked {ok} failed {} {:?}",
                summary.failed,
                summary.samples
            );
            assert!(
                summary.failed * 5 < ok.max(1),
                "{path} too many failures ({}/{}) {:?}",
                summary.failed,
                ok,
                summary.samples
            );
            if matches!(expect, sdk::Sdk::SteamApi | sdk::Sdk::SteamClient) {
                assert!(
                    typed.hooked > 0,
                    "{path} typed hooks did not install: failed {:?}",
                    summary.samples
                );
            }
        }
        if ran == 0 {
            crate::skip(
                "no SDK image to probe: no Steam client here and PPTEST_SDK_DLLS names none",
            );
        }
    }

    #[test]
    fn find_plugin_dll_dir_handles_semicolon_paths() {
        let base = std::env::temp_dir().join(format!("peerparty-semi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let normal_dir = base.join("normal_game");
        let normal_arch = normal_dir.join("App_Data").join("Plugins").join(
            if cfg!(target_pointer_width = "64") {
                "x86_64"
            } else {
                "x86"
            },
        );
        std::fs::create_dir_all(&normal_arch).unwrap();
        assert_eq!(find_plugin_dll_dir(&normal_dir.join("App.exe")), None);

        let semi_dir = base.join("escaped;folder;game");
        let semi_plugins = semi_dir.join("App_Data").join("Plugins");
        std::fs::create_dir_all(&semi_plugins).unwrap();
        assert_eq!(
            find_plugin_dll_dir(&semi_dir.join("App.exe")),
            Some(semi_plugins.clone())
        );

        let semi_arch = semi_plugins.join(if cfg!(target_pointer_width = "64") {
            "x86_64"
        } else {
            "x86"
        });
        std::fs::create_dir_all(&semi_arch).unwrap();
        assert_eq!(
            find_plugin_dll_dir(&semi_dir.join("App.exe")),
            Some(semi_arch.clone())
        );

        let dummy_dll = semi_arch.join("native_plugin.dll");
        std::fs::write(&dummy_dll, b"").unwrap();
        assert_eq!(
            resolve_plugin_dll(&semi_arch, "native_plugin"),
            Some(dummy_dll.clone())
        );
        assert_eq!(
            resolve_plugin_dll(&semi_arch, "native_plugin.dll"),
            Some(dummy_dll)
        );
        assert_eq!(
            resolve_plugin_dll(&semi_arch, "sub\\native_plugin.dll"),
            None
        );
        assert_eq!(
            resolve_plugin_dll(&semi_arch, "C:\\native_plugin.dll"),
            None
        );
        assert_eq!(resolve_plugin_dll(&semi_arch, "missing"), None);
        assert!(is_system32_only_search(LOAD_LIBRARY_SEARCH_SYSTEM32));
        assert!(!is_system32_only_search(
            LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS
        ));
        assert!(!is_system32_only_search(0));
        let _ = std::fs::remove_dir_all(&base);
    }
}
