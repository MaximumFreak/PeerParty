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

mod attach;
mod loader;
pub(crate) mod sdk;

use peerparty_core::sync::traced::Mutex;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::{collections::HashMap, collections::HashSet, ptr};

use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleFileNameW, GetModuleHandleW, GetProcAddress,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use crate::log;
use crate::sys::pe;
use crate::sys::win::wide;

use attach::{attach_sdk_layer, consider_non_sdk_module, notify_disabled_sdk_layer};
#[cfg(test)]
use loader::file_name;
use loader::{
    LdrLockFn, LdrUnlockFn, init_loader_lock_fns, loaded_modules, register_notification,
    start_packed_poller, still_packed, wrap_entry,
};

struct Mod {
    base: *mut core::ffi::c_void,
    full: String,
    name: String,
}

fn init_seen() -> Mutex<HashSet<usize>> {
    Mutex::new("watch.seen", HashSet::new())
}

fn init_attached_sdks() -> Mutex<HashMap<sdk::Sdk, (usize, String)>> {
    Mutex::new("watch.attached_sdks", HashMap::new())
}

fn init_wrapped() -> Mutex<HashMap<usize, usize>> {
    Mutex::new("watch.wrapped", HashMap::new())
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
    crate::register_host_services();
    STARTING.with(|s| s.set(true));
    struct Started;
    impl Drop for Started {
        fn drop(&mut self) {
            STARTING.with(|s| s.set(false));
        }
    }
    let _started = Started;
    // SAFETY: `module` is this DLL's `HMODULE` passed from `DllMain`.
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
    let mods = loaded_modules().unwrap_or_default();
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
    if name
        .as_bytes()
        .last_chunk::<4>()
        .is_none_or(|s| !s.eq_ignore_ascii_case(b".dll"))
    {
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
        // SAFETY: `real` is the original `KERNELBASE!LoadLibraryExW` forwarding caller arguments verbatim.
        let handle = unsafe { real.call(name, file, flags) };
        if !handle.is_null() || name.is_null() || is_system32_only_search(flags) {
            return handle;
        }
        // SAFETY: `GetLastError` has no preconditions.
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
                    // SAFETY: `SetLastError` restores the thread's saved Win32 error code.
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
        let Some(end) = crate::sys::win::readable_end(name as usize) else {
            return handle;
        };
        let max_len = (end.saturating_sub(name as usize) / std::mem::size_of::<u16>()).min(512);
        let mut buf = [0u16; 512];
        let mut len = 0usize;
        while len < max_len {
            // SAFETY: `len < max_len` stays inside the readable region reported by `readable_end`,
            // and `read_unaligned` handles arbitrary pointer alignment.
            let c = unsafe { name.add(len).read_unaligned() };
            if c == 0 {
                break;
            }
            if let Some(slot) = buf.get_mut(len) {
                *slot = c;
            }
            len += 1;
        }
        if len == 0 || len == 512 {
            return handle;
        }
        let req = String::from_utf16_lossy(buf.get(..len).unwrap_or(&buf));
        let Some(full) = resolve_plugin_dll(plugin_dir, &req) else {
            return handle;
        };
        let Some(full_str) = full.to_str() else {
            return handle;
        };
        let w = wide(full_str);
        // SAFETY: `real` is the original `LoadLibraryExW` and `w` is a NUL-terminated UTF-16 path.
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
    // SAFETY: `wide("KERNELBASE.dll")` is a NUL-terminated UTF-16 module name.
    let kb = unsafe { GetModuleHandleW(wide("KERNELBASE.dll").as_ptr()) };
    if kb.is_null() {
        return;
    }
    // SAFETY: `kb` is a non-null loaded module handle and `"LoadLibraryExW"` is NUL-terminated ASCII.
    let Some(addr) = (unsafe { GetProcAddress(kb, c"LoadLibraryExW".as_ptr().cast()) }) else {
        return;
    };
    // SAFETY: `addr` is the resolved `LoadLibraryExW` export matching `LoadLibraryExWFn`.
    if unsafe {
        LOAD_EX_W_SLOT.arm_at(
            addr as usize,
            load_library_ex_w_hook as LoadLibraryExWFn,
            "loader:",
            "LoadLibraryExW",
        )
    } {
        log!(
            "loader: install path contains ';'; hooked LoadLibraryExW for {}",
            plugin_dir.display()
        );
    }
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
    if let Err(err) = std::thread::Builder::new()
        .name("peerparty-modules".into())
        .spawn(|| {
            loop {
                std::thread::sleep(EVERY);
                let Some(mods) = loaded_modules() else {
                    continue;
                };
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
        })
    {
        log!("module watch: failed to spawn peerparty-modules thread: {err}");
    }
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
    // SAFETY: `m.base` is a loaded module base obtained from the loader notification or PEB walk under the loader lock.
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

/// The game looked up a function in `module`: if it's a packed module waiting, it has
/// finished loading (and unpacking), so hook it now, before the lookup returns.
pub fn looked_up(module: usize) {
    if STATE.any_packed.load(Ordering::Relaxed) {
        loader::recheck(Some(module));
    }
}

fn noteworthy(name: &str) -> bool {
    if sdk::is_anticheat(name) {
        return true;
    }
    let bytes = name.as_bytes();
    [b"steam".as_slice(), b"playfab", b"party", b"eos", b"photon"]
        .iter()
        .any(|k| bytes.windows(k.len()).any(|w| w.eq_ignore_ascii_case(k)))
}

fn refuse(m: &Mod) -> ! {
    stop(&format!("anti-cheat module {}", m.full))
}

/// Ends a game that uses anti-cheat: PeerParty isn't for those games (LEGAL.md).
pub(crate) fn stop(what: &str) -> ! {
    log!("refusing to start: {what}");
    log::line(format_args!(""));
    // SAFETY: `GetCurrentProcess` returns the current process pseudo-handle and `TerminateProcess` exits immediately.
    unsafe { TerminateProcess(GetCurrentProcess(), 1) };
    std::process::abort();
}

fn module_path(module: *mut core::ffi::c_void) -> PathBuf {
    let mut buf = [0u16; 1024];
    // SAFETY: `module` is either null (current exe) or a valid module handle; `buf` holds 1024 `u16` elements.
    let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 {
        return PathBuf::from("unknown");
    }
    PathBuf::from(String::from_utf16_lossy(
        buf.get(..n as usize).unwrap_or(&buf),
    ))
}

/// (base, full path) of every loaded module.
pub(crate) fn modules_full() -> Vec<(usize, String)> {
    loaded_modules()
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.base as usize, m.full))
        .collect()
}

/// (base, file name) of every loaded module.
pub(crate) fn modules() -> Vec<(usize, String)> {
    loaded_modules()
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.base as usize, m.name))
        .collect()
}

fn on_module_unloaded(base: usize) {
    crate::sys::lock(&STATE.seen).remove(&base);
    release_attached_sdk(&mut crate::sys::lock(&STATE.attached_sdks), base);
    crate::sys::lock(&STATE.packed).retain(|(b, _, _, _)| *b != base);
    crate::sys::lock(&STATE.wrapped).remove(&base);
    crate::sys::swap::on_unload(base);
    crate::video::module_unloaded(base);
}

#[cfg(test)]
mod tests;
