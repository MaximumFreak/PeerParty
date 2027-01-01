//! Lets a second copy of a game start on the same PC, for testing two players on one
//! machine. With PEERPARTY_MULTI_INSTANCE set (the launcher's `--multi-instance`):
//!
//! - a named mutex, event, semaphore or file mapping that looks like a single-instance
//!   check gets this process's id appended, so each copy owns its own: Unity's "Force
//!   Single Instance" one (`SingleInstanceMutex`), any whose name says "instance" or
//!   "singleton" or holds the game's program name (`MyGame_Running`), and any named
//!   mutex, event or semaphore created or opened directly by the game's own executable or
//!   a DLL in its folder (whatever it's named — a codename, a GUID, an engine lock).
//!   SDK, driver, browser-runtime and Windows objects (`NEVER` prefixes, names that
//!   already embed this process's id, and calls from system/driver/SDK modules) are left
//!   alone: they are how a game talks to its store's client, drivers, child processes and
//!   Windows' own services.
//! - FindWindow(Ex) doesn't find the other copy's windows (a game that looks for its own
//!   window class at start-up and quits, or hands over to it, when one is there).
//!
//! A check that still slips past (for example a file mapping with an unrelated name) is
//! visible in the log: the start says whether another copy of the program is running, and
//! any named object the game finds already there that isn't renamed is logged once by
//! name.

#[path = "instance_find.rs"]
mod instance_find;
#[cfg(test)]
#[path = "instance_tests.rs"]
mod tests;

pub use instance_find::attach_user32;
use instance_find::log_other_copies;

use peerparty_core::sync::traced::Mutex;
use std::collections::HashSet;
use std::sync::{LazyLock, OnceLock};

use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, SetLastError,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::sys::pe::Export;
use crate::sys::read;
use crate::sys::win::LastErrorGuard;

type CreateMutexW = unsafe extern "system" fn(*const core::ffi::c_void, i32, *const u16) -> isize;
type CreateMutexExW =
    unsafe extern "system" fn(*const core::ffi::c_void, *const u16, u32, u32) -> isize;
type OpenMutexW = unsafe extern "system" fn(u32, i32, *const u16) -> isize;
/// CreateEventW: (attributes, manual reset, initial state, name).
type CreateEventW =
    unsafe extern "system" fn(*const core::ffi::c_void, i32, i32, *const u16) -> isize;
/// CreateSemaphoreW: (attributes, initial count, maximum, name).
type CreateSemaphoreW =
    unsafe extern "system" fn(*const core::ffi::c_void, i32, i32, *const u16) -> isize;
/// CreateSemaphoreExW: (attributes, initial, maximum, name, flags, access).
type CreateSemaphoreExW =
    unsafe extern "system" fn(*const core::ffi::c_void, i32, i32, *const u16, u32, u32) -> isize;
/// CreateFileMappingW: (file, attributes, protection, size high, size low, name).
type CreateFileMappingW =
    unsafe extern "system" fn(isize, *const core::ffi::c_void, u32, u32, u32, *const u16) -> isize;

type FindWindowW = unsafe extern "system" fn(*const u16, *const u16) -> isize;
type FindWindowA = unsafe extern "system" fn(*const u8, *const u8) -> isize;
type FindWindowExW = unsafe extern "system" fn(isize, isize, *const u16, *const u16) -> isize;
type FindWindowExA = unsafe extern "system" fn(isize, isize, *const u8, *const u8) -> isize;

/// Armed `kernelbase` sync-object and `user32` `FindWindow*` detours (`DetourSlot`, write-once
/// at attach, lock-free on read).
struct InstanceHooks {
    create: DetourSlot<CreateMutexW>,
    create_ex: DetourSlot<CreateMutexExW>,
    open: DetourSlot<OpenMutexW>,
    event: DetourSlot<CreateEventW>,
    event_ex: DetourSlot<CreateMutexExW>,
    open_event: DetourSlot<OpenMutexW>,
    semaphore: DetourSlot<CreateSemaphoreW>,
    semaphore_ex: DetourSlot<CreateSemaphoreExW>,
    open_semaphore: DetourSlot<OpenMutexW>,
    mapping: DetourSlot<CreateFileMappingW>,
    open_mapping: DetourSlot<OpenMutexW>,
    find_w: DetourSlot<FindWindowW>,
    find_a: DetourSlot<FindWindowA>,
    find_ex_w: DetourSlot<FindWindowExW>,
    find_ex_a: DetourSlot<FindWindowExA>,
}

impl InstanceHooks {
    const fn new() -> Self {
        Self {
            create: DetourSlot::new(),
            create_ex: DetourSlot::new(),
            open: DetourSlot::new(),
            event: DetourSlot::new(),
            event_ex: DetourSlot::new(),
            open_event: DetourSlot::new(),
            semaphore: DetourSlot::new(),
            semaphore_ex: DetourSlot::new(),
            open_semaphore: DetourSlot::new(),
            mapping: DetourSlot::new(),
            open_mapping: DetourSlot::new(),
            find_w: DetourSlot::new(),
            find_a: DetourSlot::new(),
            find_ex_w: DetourSlot::new(),
            find_ex_a: DetourSlot::new(),
        }
    }
}

fn init_renamed() -> Mutex<HashSet<String>> {
    Mutex::new("instance.renamed", HashSet::new())
}

fn init_seen_renamed() -> Mutex<HashSet<String>> {
    Mutex::new("instance.seen_renamed", HashSet::new())
}

fn init_seen_unrenamed_open() -> Mutex<HashSet<String>> {
    Mutex::new("instance.seen_unrenamed_open", HashSet::new())
}

fn init_seen_found() -> Mutex<HashSet<String>> {
    Mutex::new("instance.seen_found", HashSet::new())
}

fn init_seen_starter_mapping() -> Mutex<HashSet<String>> {
    Mutex::new("instance.seen_starter_mapping", HashSet::new())
}

/// Consolidated runtime state for multi-instance sync-object isolation.
///
/// Lock discipline:
/// - `callers`, `renamed`, and `seen_*` are independent leaf traced mutexes; never hold
///   two simultaneously, and never hold any across Win32 sync/module calls or logging.
/// - `game_dirs` and `stem` are write-once `OnceLock`s, lock-free after first read.
struct InstanceState {
    callers: Mutex<Vec<(usize, Caller, String)>>,
    game_dirs: OnceLock<Vec<String>>,
    stem: OnceLock<String>,
    /// Normalized keys of caller-isolated sync objects that this process successfully created
    /// via a `Create*` call, so later `Open*` / `Create*` calls on the same name from unpacked
    /// code or helper DLLs in the same process still resolve to this process's renamed object.
    renamed: LazyLock<Mutex<HashSet<String>>>,
    seen_renamed: LazyLock<Mutex<HashSet<String>>>,
    seen_unrenamed_open: LazyLock<Mutex<HashSet<String>>>,
    seen_found: LazyLock<Mutex<HashSet<String>>>,
    seen_starter_mapping: LazyLock<Mutex<HashSet<String>>>,
}

impl InstanceState {
    const fn new() -> Self {
        Self {
            callers: Mutex::new("instance.callers", Vec::new()),
            game_dirs: OnceLock::new(),
            stem: OnceLock::new(),
            renamed: LazyLock::new(init_renamed),
            seen_renamed: LazyLock::new(init_seen_renamed),
            seen_unrenamed_open: LazyLock::new(init_seen_unrenamed_open),
            seen_found: LazyLock::new(init_seen_found),
            seen_starter_mapping: LazyLock::new(init_seen_starter_mapping),
        }
    }
}

static HOOKS: InstanceHooks = InstanceHooks::new();
static STATE: InstanceState = InstanceState::new();

const MARKER: &str = "SingleInstanceMutex";

/// Names of SDKs', Windows' and PeerParty's own objects, never renamed (lower case, as
/// prefixes of the name after any `Global\` / `Local\`): a game's program name inside
/// one (`game.exe` and `GameInput...`) doesn't make it a single-instance check.
const NEVER: [&str; 15] = [
    "steam",
    "valve",
    "galaxy",
    "gog",
    "eos",
    "epic",
    "easyanticheat",
    "peerparty",
    "playfab",
    "msctf",
    "gameinput",
    "gamebar",
    "xbox",
    "xgame",
    "dbwinmutex",
];

fn bare_bytes(name: &str) -> &[u8] {
    name.rsplit_once('\\')
        .map_or(name, |(_, tail)| tail)
        .as_bytes()
}

fn starts_with_ascii_ci(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Whether a named object `name` looks like a single-instance check of the game `stem`
/// (its program's name, lower case).
fn single_instance(name: &str, stem: &str) -> bool {
    if name.contains(MARKER) {
        return true;
    }
    if shared_on_purpose(name) {
        return false;
    }
    let bare = bare_bytes(name);
    contains_ascii_ci(bare, b"instance")
        || contains_ascii_ci(bare, b"singleton")
        || (stem.len() >= 4 && contains_ascii_ci(bare, stem.as_bytes()))
}

/// Whether `name` is an SDK's, Windows', anti-cheat's or PeerParty's object (`NEVER`
/// or `is_anticheat_sync`): shared with other programs on purpose and never renamed.
fn shared_on_purpose(name: &str) -> bool {
    if crate::watch::sdk::is_anticheat_sync(name) {
        return true;
    }
    let bare = bare_bytes(name);
    NEVER
        .iter()
        .any(|n| starts_with_ascii_ci(bare, n.as_bytes()))
}

/// Whether `name` already embeds `pid` as a standalone decimal token (e.g.
/// `Local\SM0:7108:168:...` or `Crashpad_7108_Lock`): already per-process, so it cannot
/// collide with another copy, and renaming it could break IPC with an unhooked child.
fn contains_pid(name: &str, pid: u32) -> bool {
    if pid < 100 {
        return false;
    }
    let needle = pid.to_string();
    let bytes = name.as_bytes();
    let mut start = 0;
    while let Some(off) = name[start..].find(&needle) {
        let pos = start + off;
        let end = pos + needle.len();
        let before_ok = pos == 0
            || bytes
                .get(pos - 1)
                .is_none_or(|b| !b.is_ascii_alphanumeric());
        let after_ok = bytes.get(end).is_none_or(|b| !b.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

/// What a module on the call stack is when deciding whether a named sync object came from
/// the game itself: PeerParty, the kernel/CRT wrappers (`Passed`) are walked past to find
/// the real caller; a module inside the game's directory (`Game`, excluding store SDKs
/// and embedded browser runtimes) gets its named sync objects isolated per copy; any
/// other module (Windows subsystems like d3d9/combase/winmm, graphics drivers, store
/// clients) stops the walk and leaves the object shared.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Caller {
    Passed,
    Game,
    Other,
}

/// Directories whose binaries belong to this game (lower case, ending with `\`).
fn game_dirs() -> &'static Vec<String> {
    STATE.game_dirs.get_or_init(|| {
        let mut out = Vec::new();
        let mut push = |p: &str| {
            let mut s = p.replace('/', "\\").to_ascii_lowercase();
            while s.ends_with('\\') {
                s.pop();
            }
            if !s.is_empty() {
                s.push('\\');
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        };
        if let Some(root) = crate::config::HookConfig::global()
            .process
            .game_root
            .as_deref()
        {
            push(root);
        }
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned()))
        {
            push(&dir);
        }
        out
    })
}

/// Classifies a module by its full path (lower case) against the game's directories.
fn classify_path(path: &str, dirs: &[String]) -> Caller {
    let file = path.rsplit('\\').next().unwrap_or(path);
    if matches!(
        file,
        "kernelbase.dll" | "kernel32.dll" | "ntdll.dll" | "ucrtbase.dll" | "ucrtbased.dll"
    ) || file.starts_with("vcruntime")
        || file.starts_with("msvcr")
        || file.starts_with("msvcp")
        || file.starts_with("api-ms-win-")
    {
        return Caller::Passed;
    }
    if dirs.iter().any(|d| path.starts_with(d.as_str())) {
        // Store SDKs and embedded browser runtimes in the game folder share named objects
        // with external clients or helper subprocesses on purpose.
        if file.starts_with("steam_api")
            || file.starts_with("steamclient")
            || file.starts_with("eossdk")
            || file.starts_with("galaxy")
            || file.starts_with("playfab")
            || file.starts_with("vivoxsdk")
            || matches!(file, "libcef.dll" | "chromehtml.dll")
        {
            return Caller::Other;
        }
        return Caller::Game;
    }
    Caller::Other
}

fn caller_kind(m: usize) -> (Caller, String) {
    if let Some((_, k, name)) =
        lock_ordered(&STATE.callers, LockLevel::SdkState, "instance.callers")
            .iter()
            .find(|(b, _, _)| *b == m)
    {
        return (*k, name.clone());
    }
    let mut buf = [0u16; 520];
    // SAFETY: `buf` is writable for `buf.len()` UTF-16 code units; `m` is a module handle obtained from `GetModuleHandleExW`.
    let len = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
            m as _,
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    } as usize;
    let path = String::from_utf16_lossy(buf.get(..len).unwrap_or(&buf)).to_ascii_lowercase();
    let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
    let kind = classify_path(&path, game_dirs());
    let mut c = lock_ordered(&STATE.callers, LockLevel::SdkState, "instance.callers");
    if c.len() < 256 {
        c.push((m, kind, name.clone()));
    }
    (kind, name)
}

/// If the call came directly from one of the game's own modules (walking past PeerParty
/// and kernel/CRT wrappers only), returns that module's filename.
#[inline(never)]
fn game_caller() -> Option<String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW,
    };
    let mut frames = [std::ptr::null_mut(); 12];
    // SAFETY: `frames` is writable for `frames.len()` pointers; hash pointer is null.
    let n = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            1,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let owner = |addr: usize| {
        let mut m = std::ptr::null_mut();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: `m` is a valid out-pointer; `addr` is treated as an address token due to `FLAG_FROM_ADDRESS`.
        (unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) } != 0)
            .then_some(m as usize)
    };
    let ours = owner(game_caller as *const () as usize);
    for &f in frames.iter().take(n) {
        let m = owner(f as usize)?;
        if Some(m) == ours {
            continue;
        }
        let (kind, name) = caller_kind(m);
        match kind {
            Caller::Passed => continue,
            Caller::Game => return Some(name),
            Caller::Other => return None,
        }
    }
    None
}

/// This program's name without its extension, lower case.
fn stem() -> &'static str {
    STATE.stem.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.file_stem()
                    .map(|s| s.to_string_lossy().to_ascii_lowercase())
            })
            .unwrap_or_default()
    })
}

pub fn enabled() -> bool {
    crate::config::HookConfig::global().split.multi_instance
}

/// Hooks kernelbase's sync-object entry points. kernel32's exports forward here.
/// Always armed so active anti-cheat sync objects are caught in single-instance launches
/// too; renaming and multi-instance logging only run when `enabled()` is true.
pub fn attach_kernelbase(exports: &[Export]) -> usize {
    if enabled() {
        log_other_copies();
    }
    let mut n = 0;
    n += hook_one(exports, "CreateMutexW", |addr| {
        // SAFETY: `addr` is the `CreateMutexW` export matching `CreateMutexW`'s signature.
        let target: CreateMutexW = unsafe { std::mem::transmute(addr) };
        arm(&HOOKS.create, target, detour_create, "CreateMutexW")
    });
    n += hook_one(exports, "CreateMutexExW", |addr| {
        // SAFETY: `addr` is the `CreateMutexExW` export matching `CreateMutexExW`'s signature.
        let target: CreateMutexExW = unsafe { std::mem::transmute(addr) };
        arm(&HOOKS.create_ex, target, detour_create_ex, "CreateMutexExW")
    });
    n += hook_one(exports, "OpenMutexW", |addr| {
        // SAFETY: `addr` is the `OpenMutexW` export matching `OpenMutexW`'s signature.
        let target: OpenMutexW = unsafe { std::mem::transmute(addr) };
        arm(&HOOKS.open, target, detour_open, "OpenMutexW")
    });
    n += hook_one(exports, "CreateEventW", |a| {
        arm(
            &HOOKS.event,
            // SAFETY: `a` is the `CreateEventW` export matching `CreateEventW`'s signature.
            unsafe { std::mem::transmute::<*const (), CreateEventW>(a) },
            detour_event,
            "CreateEventW",
        )
    });
    n += hook_one(exports, "CreateEventExW", |a| {
        arm(
            &HOOKS.event_ex,
            // SAFETY: `a` is the `CreateEventExW` export matching `CreateMutexExW`'s signature.
            unsafe { std::mem::transmute::<*const (), CreateMutexExW>(a) },
            detour_event_ex,
            "CreateEventExW",
        )
    });
    n += hook_one(exports, "OpenEventW", |a| {
        arm(
            &HOOKS.open_event,
            // SAFETY: `a` is the `OpenEventW` export matching `OpenMutexW`'s signature.
            unsafe { std::mem::transmute::<*const (), OpenMutexW>(a) },
            detour_open_event,
            "OpenEventW",
        )
    });
    n += hook_one(exports, "CreateSemaphoreW", |a| {
        arm(
            &HOOKS.semaphore,
            // SAFETY: `a` is the `CreateSemaphoreW` export matching `CreateSemaphoreW`'s signature.
            unsafe { std::mem::transmute::<*const (), CreateSemaphoreW>(a) },
            detour_semaphore,
            "CreateSemaphoreW",
        )
    });
    n += hook_one(exports, "CreateSemaphoreExW", |a| {
        arm(
            &HOOKS.semaphore_ex,
            // SAFETY: `a` is the `CreateSemaphoreExW` export matching `CreateSemaphoreExW`'s signature.
            unsafe { std::mem::transmute::<*const (), CreateSemaphoreExW>(a) },
            detour_semaphore_ex,
            "CreateSemaphoreExW",
        )
    });
    n += hook_one(exports, "OpenSemaphoreW", |a| {
        arm(
            &HOOKS.open_semaphore,
            // SAFETY: `a` is the `OpenSemaphoreW` export matching `OpenMutexW`'s signature.
            unsafe { std::mem::transmute::<*const (), OpenMutexW>(a) },
            detour_open_semaphore,
            "OpenSemaphoreW",
        )
    });
    n += hook_one(exports, "CreateFileMappingW", |a| {
        arm(
            &HOOKS.mapping,
            // SAFETY: `a` is the `CreateFileMappingW` export matching `CreateFileMappingW`'s signature.
            unsafe { std::mem::transmute::<*const (), CreateFileMappingW>(a) },
            detour_mapping,
            "CreateFileMappingW",
        )
    });
    n += hook_one(exports, "OpenFileMappingW", |a| {
        arm(
            &HOOKS.open_mapping,
            // SAFETY: `a` is the `OpenFileMappingW` export matching `OpenMutexW`'s signature.
            unsafe { std::mem::transmute::<*const (), OpenMutexW>(a) },
            detour_open_mapping,
            "OpenFileMappingW",
        )
    });
    n
}

fn hook_one(exports: &[Export], name: &str, install: impl FnOnce(*const ()) -> bool) -> usize {
    crate::sys::detour::hook_one(exports, "instance", name, install)
}

fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.arm(target, detour, "instance", label)
}

const MAX_RENAMED: usize = 512;

/// Normalizes a Win32 sync object name for `STATE.renamed`: lower-cased, with an optional
/// leading `Local\` stripped (in Win32, `Foo` and `Local\Foo` name the same session-local
/// object, while `Global\Foo` remains distinct).
fn renamed_key(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    lower.strip_prefix("local\\").unwrap_or(&lower).to_string()
}

fn remember_renamed(text: &str) {
    let key = renamed_key(text);
    let mut set = lock_ordered(&STATE.renamed, LockLevel::SdkState, "instance.renamed");
    if set.len() < MAX_RENAMED {
        set.insert(key);
    }
}

fn was_renamed_by_us(text: &str) -> bool {
    lock_ordered(&STATE.renamed, LockLevel::SdkState, "instance.renamed")
        .contains(&renamed_key(text))
}

/// Records `name` in `RENAMED` after a `Create*` call succeeds (`handle != 0`) with a
/// caller-only rename (skipping `single_instance` matches, which are already handled by
/// name, and failed creates). Preserves `GetLastError()`.
fn note_created(name: *const u16, renamed: bool, handle: isize) {
    if !renamed || handle == 0 || name.is_null() {
        return;
    }
    let _err = LastErrorGuard::new();
    if let Some(text) = read::wstr(name as usize)
        && !single_instance(&text, stem())
    {
        remember_renamed(&text);
    }
}

/// The per-process name for an isolated named object, or None to leave `name` alone.
/// `by_caller` enables caller-origin isolation (for mutexes, events and semaphores):
/// any named sync object created or opened directly by a game module is isolated per copy,
/// even when its name doesn't match the heuristic (e.g. a GUID or engine codename).
/// File mappings stay name-only so external tools (such as telemetry readers) still see them.
fn rename(name: *const u16, api: &str, by_caller: bool) -> Option<Vec<u16>> {
    if name.is_null() {
        return None;
    }
    let _err = LastErrorGuard::new();
    let text = read::wstr(name as usize)?;
    // CreateMutexW may reach CreateMutexExW internally; rename only once.
    if text.is_empty() || text.contains("-peerparty-") {
        return None;
    }
    if crate::watch::sdk::is_anticheat_sync(&text) {
        crate::watch::stop(&format!("anti-cheat sync object {text}"));
    }
    // SAFETY: `GetCurrentProcessId` is always safe to call.
    let pid = unsafe { GetCurrentProcessId() };
    let reason = if single_instance(&text, stem()) {
        "name".to_string()
    } else if by_caller && !shared_on_purpose(&text) && !contains_pid(&text, pid) {
        if was_renamed_by_us(&text) {
            "own".to_string()
        } else {
            let caller = game_caller()?;
            format!("caller {caller}")
        }
    } else {
        return None;
    };
    let renamed = format!("{text}-peerparty-{pid}");
    log_renamed(api, &text, &renamed, &reason);
    Some(renamed.encode_utf16().chain(Some(0)).collect())
}

fn log_renamed(api: &str, text: &str, renamed: &str, reason: &str) {
    {
        let mut seen = lock_ordered(
            &STATE.seen_renamed,
            LockLevel::SdkState,
            "instance.seen_renamed",
        );
        if seen.len() >= 64 || !seen.insert(text.to_string()) {
            return;
        }
    }
    log!("instance {api} {text} -> {renamed} ({reason})");
}

fn log_unrenamed_open(api: &str, text: &str) {
    {
        let mut seen = lock_ordered(
            &STATE.seen_unrenamed_open,
            LockLevel::SdkState,
            "instance.seen_unrenamed_open",
        );
        if seen.len() >= MAX_FOUND || !seen.insert(format!("{api}:{text}")) {
            return;
        }
    }
    log!("instance {api} {text}: opened unrenamed object");
}

/// Stops the game if `name` is a known active anti-cheat sync object, without
/// allocating or touching `GetLastError()` when `name` is null.
fn check_anticheat_sync(name: *const u16) {
    if name.is_null() {
        return;
    }
    let _err = LastErrorGuard::new();
    if let Some(text) = read::wstr(name as usize)
        && crate::watch::sdk::is_anticheat_sync(&text)
    {
        crate::watch::stop(&format!("anti-cheat sync object {text}"));
    }
}

/// Calls an `Open*` Win32 API with caller-origin renaming; if the renamed open fails
/// with `ERROR_FILE_NOT_FOUND` on an object that was only renamed by caller origin (not a
/// `single_instance` name match and not created by this process), falls back to the
/// unrenamed name so objects created by external services, starters, or non-game DLLs
/// remain reachable while another PeerParty copy's isolated objects (which were created
/// renamed) stay invisible.
///
/// # Safety
///
/// `name` must be null or point to a valid NUL-terminated UTF-16 string for the duration
/// of the underlying Win32 `Open*` call.
unsafe fn open_sync(
    slot: &DetourSlot<OpenMutexW>,
    api: &str,
    access: u32,
    inherit: i32,
    name: *const u16,
) -> isize {
    let Some(hook) = slot.get() else { return 0 };
    if !enabled() {
        check_anticheat_sync(name);
        // SAFETY: Forwards caller-provided arguments unchanged to the real `Open*` API.
        return unsafe { hook.call(access, inherit, name) };
    }
    // SAFETY: `GetLastError` is always safe to call.
    let prev_err = unsafe { GetLastError() };
    let renamed = rename(name, api, true);
    let at = renamed.as_ref().map_or(name, |w| w.as_ptr());
    // SAFETY: `at` is either a valid owned UTF-16 buffer or the caller-provided `name`.
    let mut h = unsafe { hook.call(access, inherit, at) };
    if h == 0 && renamed.is_some() {
        // SAFETY: `GetLastError` is always safe to call.
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND
            && let Some(text) = read::wstr(name as usize)
            && !single_instance(&text, stem())
            && !was_renamed_by_us(&text)
        {
            // SAFETY: `SetLastError` is always safe to call.
            unsafe { SetLastError(prev_err) };
            // SAFETY: Forwards caller-provided `name` to the real `Open*` API.
            h = unsafe { hook.call(access, inherit, name) };
            if h != 0 {
                log_unrenamed_open(api, &text);
                // SAFETY: `SetLastError` is always safe to call.
                unsafe { SetLastError(prev_err) };
                return h;
            }
            // SAFETY: `GetLastError` is always safe to call.
            let fb_err = unsafe { GetLastError() };
            // SAFETY: `SetLastError` is always safe to call.
            unsafe {
                SetLastError(if fb_err != ERROR_FILE_NOT_FOUND {
                    fb_err
                } else {
                    err
                });
            };
            return 0;
        }
        // SAFETY: `SetLastError` is always safe to call.
        unsafe { SetLastError(err) };
    }
    found(api, name, renamed.is_some(), h, true);
    h
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create(
        attrs: *const core::ffi::c_void,
        owner: i32,
        name: *const u16,
    ) -> isize  {
        let Some(hook) = HOOKS.create.get() else { return 0 };
        if !enabled() {
            check_anticheat_sync(name);
            // SAFETY: Forwards caller args unchanged to the real `CreateMutexW`.
            return unsafe { hook.call(attrs, owner, name) };
        }
        let renamed = rename(name, "CreateMutexW", true);
        let at = renamed.as_ref().map_or(name, |w| w.as_ptr());
        // SAFETY: Forwards caller args with either the caller's `name` or our owned UTF-16 buffer.
        let h = unsafe { hook.call(attrs, owner, at) };
        note_created(name, renamed.is_some(), h);
        found("CreateMutexW", name, renamed.is_some(), h, false);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_ex(
        attrs: *const core::ffi::c_void,
        name: *const u16,
        flags: u32,
        access: u32,
    ) -> isize  {
        let Some(hook) = HOOKS.create_ex.get() else {
            return 0;
        };
        if !enabled() {
            check_anticheat_sync(name);
            // SAFETY: Forwards caller args unchanged to the real `CreateMutexExW`.
            return unsafe { hook.call(attrs, name, flags, access) };
        }
        let renamed = rename(name, "CreateMutexExW", true);
        let at = renamed.as_ref().map_or(name, |w| w.as_ptr());
        // SAFETY: Forwards caller args with either the caller's `name` or our owned UTF-16 buffer.
        let h = unsafe { hook.call(attrs, at, flags, access) };
        note_created(name, renamed.is_some(), h);
        found("CreateMutexExW", name, renamed.is_some(), h, false);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_open(access: u32, inherit: i32, name: *const u16) -> isize {
        // SAFETY: `name` comes directly from the Win32 `OpenMutexW` caller.
        unsafe { open_sync(&HOOKS.open, "OpenMutexW", access, inherit, name) }
    }
}

/// `name`, renamed for this copy when it's a single-instance check's (`rename`).
fn named(name: *const u16, api: &str, by_caller: bool) -> (Option<Vec<u16>>, *const u16) {
    let renamed = rename(name, api, by_caller);
    let at = renamed.as_ref().map_or(name, |w| w.as_ptr());
    (renamed, at)
}

/// The most distinct names `found` logs.
const MAX_FOUND: usize = 32;

/// After a Create* or Open* call on `name` that returned `handle`: a named object this
/// copy found already there, not renamed, is logged once. With another copy running,
/// the one a game checks for itself by is among these. The game's last error is kept.
fn found(api: &str, name: *const u16, renamed: bool, handle: isize, open: bool) {
    let err = LastErrorGuard::new();
    if !renamed && !name.is_null() && handle != 0 && (open || err.saved() == ERROR_ALREADY_EXISTS) {
        note_found(api, name, open);
    }
}

#[inline(never)]
fn note_found(api: &str, name: *const u16, open: bool) {
    let Some(text) = read::wstr(name as usize) else {
        return;
    };
    if text.contains("-peerparty-") || shared_on_purpose(&text) {
        return;
    }
    {
        let mut seen = lock_ordered(
            &STATE.seen_found,
            LockLevel::SdkState,
            "instance.seen_found",
        );
        if seen.len() >= MAX_FOUND || !seen.insert(text.clone()) {
            return;
        }
    }
    crate::log_throttled!(u64::MAX, |_| {
        log!(
            "instance {api} {text}: {}, and shared (not renamed: not named like a single-instance check)",
            if open {
                "opened one another program made"
            } else {
                "already there"
            }
        );
    });
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_event(attrs: *const core::ffi::c_void, manual: i32, initial: i32, name: *const u16) -> isize {
        let Some(hook) = HOOKS.event.get() else { return 0 };
        if !enabled() {
            check_anticheat_sync(name);
            // SAFETY: Forwards caller args unchanged to the real `CreateEventW`.
            return unsafe { hook.call(attrs, manual, initial, name) };
        }
        let (keep, at) = named(name, "CreateEventW", true);
        // SAFETY: Forwards caller args with either the caller's `name` or our owned UTF-16 buffer.
        let h = unsafe { hook.call(attrs, manual, initial, at) };
        note_created(name, keep.is_some(), h);
        found("CreateEventW", name, keep.is_some(), h, false);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_event_ex(attrs: *const core::ffi::c_void, name: *const u16, flags: u32, access: u32) -> isize {
        let Some(hook) = HOOKS.event_ex.get() else { return 0 };
        if !enabled() {
            check_anticheat_sync(name);
            // SAFETY: Forwards caller args unchanged to the real `CreateEventExW`.
            return unsafe { hook.call(attrs, name, flags, access) };
        }
        let (keep, at) = named(name, "CreateEventExW", true);
        // SAFETY: Forwards caller args with either the caller's `name` or our owned UTF-16 buffer.
        let h = unsafe { hook.call(attrs, at, flags, access) };
        note_created(name, keep.is_some(), h);
        found("CreateEventExW", name, keep.is_some(), h, false);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_open_event(access: u32, inherit: i32, name: *const u16) -> isize {
        // SAFETY: `name` comes directly from the Win32 `OpenEventW` caller.
        unsafe { open_sync(&HOOKS.open_event, "OpenEventW", access, inherit, name) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_semaphore(attrs: *const core::ffi::c_void, initial: i32, max: i32, name: *const u16) -> isize {
        let Some(hook) = HOOKS.semaphore.get() else { return 0 };
        if !enabled() {
            check_anticheat_sync(name);
            // SAFETY: Forwards caller args unchanged to the real `CreateSemaphoreW`.
            return unsafe { hook.call(attrs, initial, max, name) };
        }
        let (keep, at) = named(name, "CreateSemaphoreW", true);
        // SAFETY: Forwards caller args with either the caller's `name` or our owned UTF-16 buffer.
        let h = unsafe { hook.call(attrs, initial, max, at) };
        note_created(name, keep.is_some(), h);
        found("CreateSemaphoreW", name, keep.is_some(), h, false);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_semaphore_ex(attrs: *const core::ffi::c_void, initial: i32, max: i32, name: *const u16, flags: u32, access: u32) -> isize {
        let Some(hook) = HOOKS.semaphore_ex.get() else { return 0 };
        if !enabled() {
            check_anticheat_sync(name);
            // SAFETY: Forwards caller args unchanged to the real `CreateSemaphoreExW`.
            return unsafe { hook.call(attrs, initial, max, name, flags, access) };
        }
        let (keep, at) = named(name, "CreateSemaphoreExW", true);
        // SAFETY: Forwards caller args with either the caller's `name` or our owned UTF-16 buffer.
        let h = unsafe { hook.call(attrs, initial, max, at, flags, access) };
        note_created(name, keep.is_some(), h);
        found("CreateSemaphoreExW", name, keep.is_some(), h, false);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_open_semaphore(access: u32, inherit: i32, name: *const u16) -> isize {
        // SAFETY: `name` comes directly from the Win32 `OpenSemaphoreW` caller.
        unsafe { open_sync(&HOOKS.open_semaphore, "OpenSemaphoreW", access, inherit, name) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mapping(file: isize, attrs: *const core::ffi::c_void, protect: u32, high: u32, low: u32, name: *const u16) -> isize {
        let Some(hook) = HOOKS.mapping.get() else { return 0 };
        if !enabled() {
            check_anticheat_sync(name);
            // SAFETY: Forwards caller args unchanged to the real `CreateFileMappingW`.
            return unsafe { hook.call(file, attrs, protect, high, low, name) };
        }
        let (keep, at) = named(name, "CreateFileMappingW", false);
        // SAFETY: Forwards caller args with either the caller's `name` or our owned UTF-16 buffer.
        let h = unsafe { hook.call(file, attrs, protect, high, low, at) };
        found("CreateFileMappingW", name, keep.is_some(), h, false);
        h
    }
}

/// Whether `name` matched `single_instance` solely because it embeds `stem` (and not an
/// explicit `SingleInstanceMutex` / `instance` / `singleton` marker, which a starter with
/// a different exe name would already have renamed).
fn stem_only_match(name: &str, stem: &str) -> bool {
    if name.contains(MARKER) || shared_on_purpose(name) || stem.len() < 4 {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let bare = lower.rsplit('\\').next().unwrap_or(&lower);
    !bare.contains("instance") && !bare.contains("singleton") && bare.contains(stem)
}

fn log_starter_mapping(text: &str) {
    {
        let mut seen = lock_ordered(
            &STATE.seen_starter_mapping,
            LockLevel::SdkState,
            "instance.seen_starter_mapping",
        );
        if seen.len() >= MAX_FOUND || !seen.insert(text.to_string()) {
            return;
        }
    }
    log!("instance OpenFileMappingW {text}: opened unrenamed mapping from starter");
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_open_mapping(access: u32, inherit: i32, name: *const u16) -> isize {
        let Some(hook) = HOOKS.open_mapping.get() else { return 0 };
        if !enabled() {
            check_anticheat_sync(name);
            // SAFETY: Forwards caller args unchanged to the real `OpenFileMappingW`.
            return unsafe { hook.call(access, inherit, name) };
        }
        // SAFETY: `GetLastError` is always safe to call.
        let prev_err = unsafe { GetLastError() };
        let (keep, at) = named(name, "OpenFileMappingW", false);
        // SAFETY: `at` is either a valid owned UTF-16 buffer or the caller-provided `name`.
        let mut h = unsafe { hook.call(access, inherit, at) };
        // A starter in the same install folder may hand launch state to its child via a file
        // mapping named after the child's exe; the starter didn't rename it because its own
        // exe name differed. Fall back to the unrenamed name only for stem-only matches in a
        // followed child (explicit single-instance markers stay isolated, and PeerParty copies
        // never create an unrenamed mapping).
        if h == 0 && keep.is_some() && crate::child::was_followed() {
            // SAFETY: `GetLastError` is always safe to call.
            let err = unsafe { GetLastError() };
            if let Some(text) = read::wstr(name as usize)
                && stem_only_match(&text, stem())
            {
                // SAFETY: Forwards caller-provided `name` to the real `OpenFileMappingW`.
                h = unsafe { hook.call(access, inherit, name) };
                if h != 0 {
                    log_starter_mapping(&text);
                    // SAFETY: `SetLastError` is always safe to call.
                    unsafe { SetLastError(prev_err) };
                    return h;
                }
            }
            // SAFETY: `SetLastError` is always safe to call.
            unsafe { SetLastError(err) };
        }
        found("OpenFileMappingW", name, keep.is_some(), h, true);
        h
    }
}
