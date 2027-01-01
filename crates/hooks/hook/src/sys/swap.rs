//! Swapping an SDK's functions by name, without touching its code.
//!
//! A front end registers the SDK module and a resolver. Then:
//! - `GetProcAddress` on that module returns the resolver's function (.NET and IL2CPP
//!   P/Invoke, Mono, manual lookups). By default that's done in the import tables of
//!   the game's modules (the exe, Mono, GameAssembly, the .NET runtime...): their
//!   `GetProcAddress` slot points here, and kernelbase itself isn't touched, for
//!   compatibility: some games won't start once kernelbase's code has been patched.
//!   A slot another module already redirected (a mod loader such as Unity Doorstop,
//!   which BepInEx and MelonLoader use, does it to UnityPlayer.dll from its DllMain)
//!   keeps that redirect behind PeerParty's, so the mod loader still sees every lookup
//!   PeerParty doesn't answer itself. Asking
//!   for `GetProcAddress` itself gets this one too. Windows' own modules and packed
//!   modules are left alone. `PEERPARTY_SWAP=inline` hooks kernelbase's
//!   `GetProcAddress` / `GetProcAddressForCaller` instead, which also catches code
//!   that found GetProcAddress some other way.
//! - Static imports of the module get their slots rewritten. A module's imports are
//!   only resolved once its load finishes, so `patch_imports` runs when the SDK is
//!   first used and then now and again, not as modules map.

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::hook::with_lock;
use crate::sys::pe::Export;
use crate::sys::win::{LastErrorGuard, module_of};

pub type Resolver = fn(&str) -> Option<usize>;

struct Module {
    base: usize,
    name: String,
    resolve: Resolver,
}

type GetProcAddressFn = unsafe extern "system" fn(usize, *const u8) -> usize;
type GetProcAddressForCallerFn = unsafe extern "system" fn(usize, *const u8, usize) -> usize;

/// GetProcAddress redirects found in place (`chain`), each with a detour of its own
/// that hands on to it: CHAINS of them at most.
const CHAINS: usize = 16;

macro_rules! chained_detours {
    ($($n:literal)*) => { [$(chained_get_proc::<$n> as GetProcAddressFn),*] };
}
const CHAINED: [GetProcAddressFn; CHAINS] = chained_detours!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15);

fn init_patched() -> Mutex<HashSet<(usize, usize)>> {
    Mutex::new("sys.swap.patched", HashSet::new())
}

fn init_importers() -> Mutex<HashSet<(usize, usize)>> {
    Mutex::new("sys.swap.importers", HashSet::new())
}

fn init_iat_done() -> Mutex<HashSet<usize>> {
    Mutex::new("sys.swap.iat_done", HashSet::new())
}

fn init_leave_alone() -> Mutex<HashSet<usize>> {
    Mutex::new("sys.swap.leave_alone", HashSet::new())
}

/// Consolidated process-global state for SDK export/IAT swapping and `GetProcAddress` chaining.
///
/// Lock discipline:
/// - `modules`, `patched`, `importers`, `iat_done`, `leave_alone`, and `chain_lock` are
///   independent leaf traced mutexes; never hold two simultaneously, and never hold any
///   across `pe::imports`, `pe::write_slot`, `watch::modules*`, or Win32/detour calls.
/// - `generation`, `get_proc_done`, `imports_done`, `real_get_proc`, and `chain_next` are
///   lock-free atomics preserving the existing `Acquire`/`Release`/`AcqRel` fast paths.
/// - `get_proc`, `get_proc_for_caller`, `inline`, and `windows_dir` are write-once `OnceLock`s.
struct SwapState {
    modules: Mutex<Vec<Module>>,
    patched: LazyLock<Mutex<HashSet<(usize, usize)>>>,
    /// (importer, SDK) pairs whose imports point here.
    importers: LazyLock<Mutex<HashSet<(usize, usize)>>>,
    get_proc: DetourSlot<GetProcAddressFn>,
    get_proc_for_caller: DetourSlot<GetProcAddressForCallerFn>,
    /// kernelbase's own GetProcAddress, which the import-table detour calls.
    real_get_proc: AtomicUsize,
    /// Cached base addresses of `kernel32.dll` and `kernelbase.dll` to avoid loader-lock walks.
    loader_k32: AtomicUsize,
    loader_kb: AtomicUsize,
    /// Modules whose GetProcAddress imports point here, and modules never to touch.
    iat_done: LazyLock<Mutex<HashSet<usize>>>,
    leave_alone: LazyLock<Mutex<HashSet<usize>>>,
    inline: OnceLock<bool>,
    windows_dir: OnceLock<String>,
    /// Bumped when a module loads or an SDK registers: the passes over every module's imports
    /// below walk the loader's list and read each import table, and one that finished with
    /// nothing left to retry needn't run again until something changed (EOS and Vivox ask
    /// for one every few hundred calls).
    generation: AtomicU64,
    /// The generation the last full pass of each kind finished at with nothing left unbound.
    get_proc_done: AtomicU64,
    imports_done: AtomicU64,
    /// Nesting depth for `pause()` / `pause_guard()`, serialized under `hook_lock`.
    pause_depth: AtomicUsize,
    chain_next: [AtomicUsize; CHAINS],
    chain_lock: Mutex<()>,
}

impl SwapState {
    const fn new() -> Self {
        Self {
            modules: Mutex::new("sys.swap.modules", Vec::new()),
            patched: LazyLock::new(init_patched),
            importers: LazyLock::new(init_importers),
            get_proc: DetourSlot::new(),
            get_proc_for_caller: DetourSlot::new(),
            real_get_proc: AtomicUsize::new(0),
            loader_k32: AtomicUsize::new(0),
            loader_kb: AtomicUsize::new(0),
            iat_done: LazyLock::new(init_iat_done),
            leave_alone: LazyLock::new(init_leave_alone),
            inline: OnceLock::new(),
            windows_dir: OnceLock::new(),
            generation: AtomicU64::new(1),
            get_proc_done: AtomicU64::new(0),
            imports_done: AtomicU64::new(0),
            pause_depth: AtomicUsize::new(0),
            chain_next: [const { AtomicUsize::new(0) }; CHAINS],
            chain_lock: Mutex::new("sys.swap.chain_lock", ()),
        }
    }
}

static STATE: SwapState = SwapState::new();

fn inline() -> bool {
    *STATE
        .inline
        .get_or_init(|| crate::config::HookConfig::global().process.swap_inline)
}

/// A module loaded (watch::consider): the next passes look at every module again.
pub fn module_loaded() {
    STATE.generation.fetch_add(1, Ordering::AcqRel);
}

/// Forgets cached registration and IAT-patching state for a module that just unloaded
/// (`watch::on_dll`), so a later DLL mapped at the same base address is neither skipped
/// nor routed through the old module's SDK resolver.
pub fn on_unload(base: usize) {
    if base == 0 {
        return;
    }
    // Advance generation before evicting sets so any concurrent pass that began at an
    // older generation observes the mismatch while holding each set's lock and refuses
    // to re-insert stale entries after our removals.
    STATE.generation.fetch_add(1, Ordering::AcqRel);
    let _ = STATE
        .loader_k32
        .compare_exchange(base, 0, Ordering::AcqRel, Ordering::Acquire);
    let _ = STATE
        .loader_kb
        .compare_exchange(base, 0, Ordering::AcqRel, Ordering::Acquire);
    crate::sys::lock(&STATE.modules).retain(|m| m.base != base);
    crate::sys::lock(&STATE.iat_done).remove(&base);
    crate::sys::lock(&STATE.leave_alone).remove(&base);
    crate::sys::lock(&STATE.patched).retain(|&(m, sdk)| m != base && sdk != base);
    crate::sys::lock(&STATE.importers).retain(|&(m, sdk)| m != base && sdk != base);
    crate::sys::hook::evict_swapped(base);
    // Advance again after eviction so a pass that started mid-unload cannot stamp
    // `get_proc_done` / `imports_done` as current for the post-unload state.
    STATE.generation.fetch_add(1, Ordering::AcqRel);
}

/// Inserts `value` into `set` only if `STATE.generation` still equals `generation`
/// while holding `set`'s lock, preventing a stale pass from re-inserting an entry
/// evicted by a concurrent `on_unload`.
fn insert_if_generation<T: Eq + std::hash::Hash>(
    set: &Mutex<HashSet<T>>,
    value: T,
    generation: u64,
) -> bool {
    let mut guard = crate::sys::lock(set);
    if STATE.generation.load(Ordering::Acquire) == generation {
        guard.insert(value);
        true
    } else {
        false
    }
}

/// A packed module: its import table stays as the loader left it, for compatibility.
pub fn leave_alone(base: usize) {
    crate::sys::lock(&STATE.leave_alone).insert(base);
}

pub(crate) struct SwapHostHooks {
    pub modules: fn() -> Vec<(usize, String)>,
    pub modules_full: fn() -> Vec<(usize, String)>,
    pub looked_up: fn(usize),
    pub vr_refused: fn(*const u8) -> bool,
    pub screen_swap_lookup: fn(*const u8, usize) -> usize,
}

static HOST_HOOKS: std::sync::OnceLock<SwapHostHooks> = std::sync::OnceLock::new();

pub(crate) fn register_host_hooks(hooks: SwapHostHooks) {
    if HOST_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: sys::swap::register_host_hooks called more than once; ignoring duplicate"
        );
    }
}

fn watch_modules() -> Vec<(usize, String)> {
    HOST_HOOKS.get().map(|h| (h.modules)()).unwrap_or_default()
}

fn watch_modules_full() -> Vec<(usize, String)> {
    HOST_HOOKS
        .get()
        .map(|h| (h.modules_full)())
        .unwrap_or_default()
}

fn watch_looked_up(module: usize) {
    if let Some(h) = HOST_HOOKS.get() {
        (h.looked_up)(module);
    }
}

fn vr_refused(name: *const u8) -> bool {
    HOST_HOOKS.get().is_some_and(|h| (h.vr_refused)(name))
}

fn screen_swap_lookup(name: *const u8, addr: usize) -> usize {
    HOST_HOOKS
        .get()
        .map(|h| (h.screen_swap_lookup)(name, addr))
        .unwrap_or(addr)
}

/// Points the GetProcAddress imports of every loaded game module here. Modules whose
/// imports aren't bound yet are tried again on the next pass.
pub fn patch_get_proc_imports() {
    if inline() || STATE.real_get_proc.load(Ordering::Relaxed) == 0 {
        return;
    }
    let generation = STATE.generation.load(Ordering::Acquire);
    if STATE.get_proc_done.load(Ordering::Acquire) == generation {
        return;
    }
    let windows = STATE.windows_dir.get_or_init(|| {
        std::env::var("SystemRoot")
            .unwrap_or_else(|_| r"C:\Windows".into())
            .to_ascii_lowercase()
    });
    let mut pending = false;
    let modules = watch_modules_full();
    for (base, full) in &modules {
        let base = *base;
        if crate::sys::lock(&STATE.iat_done).contains(&base)
            || crate::sys::lock(&STATE.leave_alone).contains(&base)
        {
            continue;
        }
        let lower = full.to_ascii_lowercase();
        let file = lower.rsplit(['\\', '/']).next().unwrap_or_default();
        let system = (lower.starts_with(windows.as_str()) && !lower.contains(r"\microsoft.net\"))
            || lower.contains(r"\microsoft\windows defender\")
            || lower.contains(r"\windows defender\");
        // Skip PeerParty's own hook DLL and external OSD hook DLLs (such as RTSS) whose
        // own GetProcAddress lookups shouldn't be routed through PeerParty.
        if system || file.starts_with("peerparty_hook") || file.starts_with("rtsshooks") {
            continue;
        }
        // SAFETY: `base` is a loaded module base returned by `watch::modules_full()`.
        let imports = unsafe { crate::sys::pe::imports(base as *const u8) };
        let mut n = 0;
        let mut chained = Vec::new();
        let mut unbound = false;
        for imp in imports
            .iter()
            .filter(|i| i.name == "GetProcAddress" && loader_dll(&i.dll))
        {
            // SAFETY: `imp.slot` points to an initialized IAT entry within the loaded module.
            let now = unsafe { imp.slot.read() };
            // An unbound slot still holds its ILT value; a bound one an address in a DLL.
            if now == imp.unbound || now < 0x1_0000 {
                unbound = true;
                continue;
            }
            if is_ours(now) {
                continue;
            }
            // Another module already redirected this slot (a mod loader such as Unity
            // Doorstop does this from its DllMain, before the hook loads, to see the
            // runtime's init lookups): its function stays in the chain, called for
            // whatever PeerParty doesn't answer itself.
            let target_mod = module_of(now);
            let ours = if is_loader_module_in(&modules, target_mod) {
                detour_get_proc as *const () as usize
            } else {
                match chain(now) {
                    Some(f) => {
                        chained.push(module_name_in(&modules, target_mod));
                        f
                    }
                    None => {
                        log!(
                            "swap {full}: GetProcAddress already redirected and no chain slot left; left as it is"
                        );
                        continue;
                    }
                }
            };
            // SAFETY: `imp.slot` is a valid IAT slot in the loaded module and `ours` is a
            // matching `GetProcAddressFn` detour pointer.
            if unsafe { crate::sys::pe::write_slot(imp.slot, ours) } {
                n += 1;
            }
        }
        if unbound {
            pending = true;
            continue;
        }
        if !insert_if_generation(&STATE.iat_done, base, generation) {
            pending = true;
        }
        if n > 0 {
            log!("swap {full}: GetProcAddress comes to peerparty");
        }
        for by in chained {
            log!(
                "swap {full}: GetProcAddress was already redirected to {by}; peerparty passes it what it doesn't answer"
            );
        }
    }
    if !pending {
        STATE.get_proc_done.store(generation, Ordering::Release);
    }
}

fn loader_dll(dll: &str) -> bool {
    const PREFIX: &[u8] = b"api-ms-win-core-libraryloader-";
    dll.eq_ignore_ascii_case("kernel32.dll")
        || dll.eq_ignore_ascii_case("kernelbase.dll")
        || dll
            .as_bytes()
            .get(..PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
}

fn module_name_in(modules: &[(usize, String)], base: usize) -> String {
    modules
        .iter()
        .find(|(b, _)| *b == base)
        .map(|(_, f)| f.clone())
        .unwrap_or_else(|| format!("{base:#x}"))
}

/// The detour that answers what PeerParty answers and hands everything else to `next`
/// (another module's GetProcAddress redirect). The same `next` shares one detour.
fn chain(next: usize) -> Option<usize> {
    let _g = crate::sys::lock(&STATE.chain_lock);
    let mut free = None;
    for (i, slot) in STATE.chain_next.iter().enumerate() {
        match slot.load(Ordering::Acquire) {
            n if n == next => return CHAINED.get(i).map(|&c| c as usize),
            0 if free.is_none() => free = Some(i),
            _ => {}
        }
    }
    let i = free?;
    STATE.chain_next.get(i)?.store(next, Ordering::Release);
    CHAINED.get(i).map(|&c| c as usize)
}

fn is_ours(f: usize) -> bool {
    f == detour_get_proc as *const () as usize || CHAINED.iter().any(|c| *c as usize == f)
}

fn ends_ci(hay: &str, suffix: &[u8]) -> bool {
    let b = hay.as_bytes();
    b.len() >= suffix.len()
        && b.get(b.len() - suffix.len()..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

fn is_loader_module_in(modules: &[(usize, String)], module: usize) -> bool {
    let mut found = false;
    for &(b, ref full) in modules {
        let is_k32 = ends_ci(full, br"\kernel32.dll");
        let is_kb = ends_ci(full, br"\kernelbase.dll");
        if is_k32 {
            STATE.loader_k32.store(b, Ordering::Release);
        } else if is_kb {
            STATE.loader_kb.store(b, Ordering::Release);
        }
        if b == module && (is_k32 || is_kb) {
            found = true;
        }
    }
    found
}

fn is_loader_module(module: usize) -> bool {
    if module == 0 {
        return false;
    }
    let k32 = STATE.loader_k32.load(Ordering::Acquire);
    let kb = STATE.loader_kb.load(Ordering::Acquire);
    if k32 == module || kb == module {
        return true;
    }
    if k32 != 0 && kb != 0 {
        return false;
    }
    let modules = watch_modules_full();
    is_loader_module_in(&modules, module)
}

pub fn register(base: usize, name: &str, resolve: Resolver) {
    STATE.generation.fetch_add(1, Ordering::AcqRel);
    {
        let mut m = crate::sys::lock(&STATE.modules);
        m.retain(|x| x.base != base);
        m.push(Module {
            base,
            name: name.to_ascii_lowercase(),
            resolve,
        });
    }
    // Modules loaded since the last pass have bound their imports by now.
    patch_get_proc_imports();
}

fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.arm(target, detour, "swap", label)
}

pub fn attach_kernelbase(exports: &[Export]) -> usize {
    if let Some(e) = exports.iter().find(|e| e.name == "GetProcAddress") {
        STATE
            .real_get_proc
            .store(e.addr as usize, Ordering::Relaxed);
    }
    if !inline() {
        patch_get_proc_imports();
        return usize::from(STATE.real_get_proc.load(Ordering::Relaxed) != 0);
    }
    let mut n = 0;
    if let Some(e) = exports.iter().find(|e| e.name == "GetProcAddress") {
        // SAFETY: `GetProcAddress` matches the `GetProcAddressFn` signature.
        let target: GetProcAddressFn = unsafe { std::mem::transmute(e.addr) };
        n += usize::from(arm(
            &STATE.get_proc,
            target,
            detour_get_proc,
            "GetProcAddress",
        ));
    }
    if let Some(e) = exports.iter().find(|e| e.name == "GetProcAddressForCaller") {
        // SAFETY: `GetProcAddressForCaller` matches the `GetProcAddressForCallerFn` signature.
        let target: GetProcAddressForCallerFn = unsafe { std::mem::transmute(e.addr) };
        n += usize::from(arm(
            &STATE.get_proc_for_caller,
            target,
            detour_get_proc_for_caller,
            "GetProcAddressForCaller",
        ));
    }
    n
}

/// Takes the GetProcAddress detours out (or puts them back) while a packed module
/// starts, for compatibility: some games won't start with GetProcAddress patched.
///
/// Refcounted under `hook_lock` so nested packed DLLs (`DllMain` loading another
/// packed DLL) keep detours disabled until the outermost packed module finishes.
pub fn pause(paused: bool) {
    // SAFETY: Serialized under `hook_lock`, and detours are only toggled when the refcount
    // transitions between 0 and 1.
    with_lock(|| unsafe {
        if paused {
            if STATE.pause_depth.fetch_add(1, Ordering::AcqRel) > 0 {
                return;
            }
            for d in [STATE.get_proc.get()].into_iter().flatten() {
                let _ = d.disable();
            }
            for d in [STATE.get_proc_for_caller.get()].into_iter().flatten() {
                let _ = d.disable();
            }
        } else {
            let prev = STATE.pause_depth.load(Ordering::Acquire);
            if prev == 0 {
                return;
            }
            let next = prev - 1;
            STATE.pause_depth.store(next, Ordering::Release);
            if next > 0 {
                return;
            }
            for d in [STATE.get_proc.get()].into_iter().flatten() {
                let _ = d.enable();
            }
            for d in [STATE.get_proc_for_caller.get()].into_iter().flatten() {
                let _ = d.enable();
            }
        }
    });
}

/// RAII guard that pauses `GetProcAddress` detours until dropped.
pub struct PauseGuard {
    _private: (),
}

pub fn pause_guard() -> PauseGuard {
    pause(true);
    PauseGuard { _private: () }
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        pause(false);
    }
}

fn substitute(module: usize, name: *const u8) -> Option<usize> {
    // Hooked for VR lookups alone (vr.rs), nothing else is swapped.
    if module == 0
        || (name as usize) <= 0xffff
        || !crate::net::enabled()
        || crate::net::skip("swap")
    {
        return None;
    }
    let resolve = {
        let m = crate::sys::lock(&STATE.modules);
        m.iter().find(|x| x.base == module)?.resolve
    };
    answer(module, resolve, &crate::sys::read::cstr(name as usize)?)
}

/// What the game gets for `name` in the SDK at `base`: the front end's own function,
/// else the export's call-logging stub (`hook::install` through the swap), else none.
fn answer(base: usize, resolve: Resolver, name: &str) -> Option<usize> {
    resolve(name).or_else(|| crate::sys::hook::stub_for(base, name))
}

/// Whether the SDK at `base` is registered here (its names are swapped).
pub fn registered(base: usize) -> bool {
    crate::sys::lock(&STATE.modules)
        .iter()
        .any(|m| m.base == base)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_get_proc(module: usize, name: *const u8) -> usize {
        // SAFETY: Forwarding the caller's `module` and `name` arguments to `get_proc`.
        unsafe { get_proc(module, name, 0) }
    }
}

unsafe extern "system" fn chained_get_proc<const N: usize>(
    module: usize,
    name: *const u8,
) -> usize {
    // SAFETY: Forwarding the caller's `module` and `name` arguments along with the chained target.
    crate::sys::ffi::catch_ffi(0, || unsafe {
        let next = STATE
            .chain_next
            .get(N)
            .map_or(0, |s| s.load(Ordering::Acquire));
        get_proc(module, name, next)
    })
}

/// GetProcAddress as the game sees it: PeerParty's swaps, else `next` (another
/// module's redirect this slot held before; 0 for none), else the real one. A copy in a
/// pane also gets Unity's scripting registration call wrapped (screen_prefs.rs).
///
/// # Safety
///
/// `name` must be either a valid NUL-terminated ASCII string pointer or an ordinal value
/// (`<= 0xffff`), matching the Windows `GetProcAddress` contract. If `next` is non-zero, it
/// must be a valid `GetProcAddressFn` address.
unsafe fn get_proc(module: usize, name: *const u8, next: usize) -> usize {
    // SAFETY: Preconditions are forwarded from `get_proc`.
    screen_swap_lookup(name, unsafe { lookup(module, name, next) })
}

/// Performs the inner `GetProcAddress` lookup for `get_proc`.
///
/// # Safety
///
/// Same preconditions as `get_proc`: `name` must be a valid NUL-terminated ASCII string or
/// ordinal, and any non-zero `next` must be a valid `GetProcAddressFn` pointer.
unsafe fn lookup(module: usize, name: *const u8, next: usize) -> usize {
    {
        let _err = LastErrorGuard::new();
        watch_looked_up(module);
        crate::voice::vivox::looked_up(module);
        crate::voice::odin::looked_up(module);
        crate::voice::agora::looked_up(module);
    }
    if vr_refused(name) {
        return not_found();
    }
    if let Some(f) = {
        let _err = LastErrorGuard::new();
        substitute(module, name)
    } {
        return f;
    }
    if let Some(hook) = STATE.get_proc.get() {
        // SAFETY: Forwarding `module` and `name` to the original `GetProcAddress`.
        return unsafe { hook.call(module, name) };
    }
    if next != 0 {
        // SAFETY: Caller guarantees non-zero `next` is a valid `GetProcAddressFn` address.
        let next: GetProcAddressFn = unsafe { std::mem::transmute(next) };
        // SAFETY: Forwarding `module` and `name` to the chained `GetProcAddress` redirect.
        return unsafe { next(module, name) };
    }
    // Import-table mode: someone asking for GetProcAddress itself gets this one.
    if (name as usize) > 0xffff
        && crate::sys::read::cstr(name as usize).as_deref() == Some("GetProcAddress")
        && is_loader_module(module)
    {
        return detour_get_proc as *const () as usize;
    }
    let real = STATE.real_get_proc.load(Ordering::Relaxed);
    if real == 0 {
        return 0;
    }
    // SAFETY: `real` was loaded from `kernelbase`'s `GetProcAddress` export.
    let real: GetProcAddressFn = unsafe { std::mem::transmute(real) };
    // SAFETY: Forwarding `module` and `name` to the real `GetProcAddress`.
    unsafe { real(module, name) }
}

/// GetProcAddress's answer for a name it doesn't find.
fn not_found() -> usize {
    // ERROR_PROC_NOT_FOUND.
    // SAFETY: Setting the calling thread's last-error code is always valid.
    unsafe { windows_sys::Win32::Foundation::SetLastError(127) };
    0
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_get_proc_for_caller(
        module: usize,
        name: *const u8,
        caller: usize,
    ) -> usize {
        {
            let _err = LastErrorGuard::new();
            watch_looked_up(module);
            crate::voice::vivox::looked_up(module);
            crate::voice::odin::looked_up(module);
            crate::voice::agora::looked_up(module);
        }
        if vr_refused(name) {
            return not_found();
        }
        if let Some(f) = {
            let _err = LastErrorGuard::new();
            substitute(module, name)
        } {
            return f;
        }
        let Some(hook) = STATE.get_proc_for_caller.get() else {
            return 0;
        };
        // SAFETY: Forwarding `module`, `name`, and `caller` to the original `GetProcAddressForCaller`.
        screen_swap_lookup(name, unsafe { hook.call(module, name, caller) })
    }
}

/// How many modules have had their imports of the SDK at `base` pointed here. (Vivox
/// asks; there's no 32-bit Vivox stand-in.)
pub fn importers_patched(base: usize) -> usize {
    crate::sys::lock(&STATE.importers)
        .iter()
        .filter(|(_, b)| *b == base)
        .count()
}

/// Points every module's static imports of a registered SDK at the resolver's
/// functions. Each (importer, SDK) pair is done once, once the loader has bound the
/// importer's slots: a slot written before that would be overwritten by the loader
/// (a DLL that imports the SDK is often still loading when the SDK is registered).
pub fn patch_imports() {
    patch_get_proc_imports();
    let generation = STATE.generation.load(Ordering::Acquire);
    if STATE.imports_done.load(Ordering::Acquire) == generation {
        return;
    }
    let mut pending = false;
    let sdks: Vec<(usize, String, Resolver)> = crate::sys::lock(&STATE.modules)
        .iter()
        .map(|m| (m.base, m.name.clone(), m.resolve))
        .collect();
    if sdks.is_empty() {
        return;
    }
    for (module, _) in watch_modules() {
        if crate::sys::lock(&STATE.leave_alone).contains(&module) {
            continue;
        }
        for (base, sdk, resolve) in &sdks {
            if module == *base || crate::sys::lock(&STATE.patched).contains(&(module, *base)) {
                continue;
            }
            let mut cache: HashMap<String, Option<usize>> = HashMap::new();
            let mut n = 0;
            // SAFETY: `module` is a loaded module base returned by `watch::modules()`.
            let imports = unsafe { crate::sys::pe::imports(module as *const u8) };
            let theirs: Vec<_> = imports
                .iter()
                .filter(|i| i.dll.eq_ignore_ascii_case(sdk))
                .collect();
            if theirs.iter().any(|i| {
                // SAFETY: `i.slot` points to an initialized IAT entry within the loaded module.
                let now = unsafe { i.slot.read() };
                now == i.unbound || now < 0x1_0000
            }) {
                pending = true;
                continue;
            }
            // Only patch imports bound to this loaded instance of `sdk`, so a second
            // module with the same file name never overwrites slots bound to the first.
            if !theirs.is_empty()
                && !theirs.iter().any(|i| {
                    // SAFETY: `i.slot` points to a bound IAT entry within the loaded module.
                    module_of(unsafe { i.slot.read() }) == *base
                })
            {
                if !insert_if_generation(&STATE.patched, (module, *base), generation) {
                    pending = true;
                }
                continue;
            }
            for imp in theirs {
                let f = if let Some(&f) = cache.get(&imp.name) {
                    f
                } else {
                    let f = answer(*base, *resolve, &imp.name);
                    cache.insert(imp.name.clone(), f);
                    f
                };
                if let Some(f) = f
                    // SAFETY: `imp.slot` is a valid IAT slot and `f` is the matching replacement fn.
                    && unsafe { crate::sys::pe::write_slot(imp.slot, f) }
                {
                    n += 1;
                }
            }
            if !cache.is_empty()
                && !insert_if_generation(&STATE.importers, (module, *base), generation)
            {
                pending = true;
            }
            if !insert_if_generation(&STATE.patched, (module, *base), generation) {
                pending = true;
            }
            if n > 0 {
                log!("swap patched {n} imports of {sdk} in module {module:#x}");
            }
        }
    }
    if !pending {
        STATE.imports_done.store(generation, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "system" fn mod_loader_a(_: usize, _: *const u8) -> usize {
        0xa11
    }
    unsafe extern "system" fn mod_loader_b(_: usize, _: *const u8) -> usize {
        0xb22
    }

    #[test]
    fn a_redirect_found_in_a_slot_still_gets_the_lookups_peerparty_doesnt_answer() {
        let a = chain(mod_loader_a as *const () as usize).unwrap();
        let b = chain(mod_loader_b as *const () as usize).unwrap();
        assert_ne!(a, b);
        // The same redirect found in another module's slot shares its detour.
        assert_eq!(chain(mod_loader_a as *const () as usize), Some(a));
        assert!(is_ours(a) && is_ours(b) && is_ours(detour_get_proc as *const () as usize));
        let name = c"il2cpp_init";
        for (f, want) in [(a, 0xa11), (b, 0xb22)] {
            // SAFETY: `f` is a detour returned by `chain` with the `GetProcAddressFn` signature.
            let f: GetProcAddressFn = unsafe { std::mem::transmute(f) };
            // SAFETY: `name` is a valid NUL-terminated C string and `f` targets our test stub.
            assert_eq!(unsafe { f(0x1234_0000, name.as_ptr().cast()) }, want);
        }
    }

    #[test]
    fn on_unload_evicts_all_cached_state_for_unloaded_base() {
        fn dummy_resolve(_: &str) -> Option<usize> {
            None
        }
        let unloaded = 0xDEAD_0000usize;
        let kept = 0xBEEF_0000usize;
        crate::sys::lock(&STATE.modules).push(Module {
            base: unloaded,
            name: "sdk.dll".into(),
            resolve: dummy_resolve,
        });
        crate::sys::lock(&STATE.modules).push(Module {
            base: kept,
            name: "other.dll".into(),
            resolve: dummy_resolve,
        });
        crate::sys::lock(&STATE.iat_done).insert(unloaded);
        crate::sys::lock(&STATE.iat_done).insert(kept);
        crate::sys::lock(&STATE.leave_alone).insert(unloaded);
        crate::sys::lock(&STATE.patched).insert((unloaded, kept));
        crate::sys::lock(&STATE.patched).insert((kept, unloaded));
        crate::sys::lock(&STATE.patched).insert((kept, kept));
        crate::sys::lock(&STATE.importers).insert((unloaded, kept));
        crate::sys::lock(&STATE.importers).insert((kept, unloaded));
        crate::sys::lock(&STATE.importers).insert((kept, kept));

        on_unload(unloaded);

        assert!(!registered(unloaded));
        assert!(registered(kept));
        assert!(!crate::sys::lock(&STATE.iat_done).contains(&unloaded));
        assert!(crate::sys::lock(&STATE.iat_done).contains(&kept));
        assert!(!crate::sys::lock(&STATE.leave_alone).contains(&unloaded));
        assert!(crate::sys::lock(&STATE.patched).contains(&(kept, kept)));
        assert!(!crate::sys::lock(&STATE.patched).contains(&(unloaded, kept)));
        assert!(!crate::sys::lock(&STATE.patched).contains(&(kept, unloaded)));
        assert!(crate::sys::lock(&STATE.importers).contains(&(kept, kept)));
        assert!(!crate::sys::lock(&STATE.importers).contains(&(unloaded, kept)));
        assert!(!crate::sys::lock(&STATE.importers).contains(&(kept, unloaded)));

        on_unload(kept);
    }

    #[test]
    fn pause_depth_is_refcounted_for_nested_guards() {
        assert_eq!(STATE.pause_depth.load(Ordering::Acquire), 0);
        // Extra unpause at depth 0 does not underflow.
        pause(false);
        assert_eq!(STATE.pause_depth.load(Ordering::Acquire), 0);

        {
            let _outer = pause_guard();
            assert_eq!(STATE.pause_depth.load(Ordering::Acquire), 1);
            {
                let _inner = pause_guard();
                assert_eq!(STATE.pause_depth.load(Ordering::Acquire), 2);
            }
            assert_eq!(STATE.pause_depth.load(Ordering::Acquire), 1);
        }
        assert_eq!(STATE.pause_depth.load(Ordering::Acquire), 0);
    }

    #[test]
    fn insert_if_generation_rejects_stale_pass_after_on_unload() {
        let base = 0xCAFE_9460usize;
        let gen_before = STATE.generation.load(Ordering::Acquire);
        assert!(insert_if_generation(&STATE.iat_done, base, gen_before));
        assert!(crate::sys::lock(&STATE.iat_done).contains(&base));

        on_unload(base);
        assert!(!crate::sys::lock(&STATE.iat_done).contains(&base));
        // A stale pass from before `on_unload` must not re-insert the evicted base.
        assert!(!insert_if_generation(&STATE.iat_done, base, gen_before));
        assert!(!crate::sys::lock(&STATE.iat_done).contains(&base));
    }
}
