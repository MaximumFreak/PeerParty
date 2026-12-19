//! A later player's registry: a game's keys under `HKCU\Software\<vendor>` (Unity's
//! PlayerPrefs, `HKCU\Software\<company>\<product>`, and any game's own settings and
//! progress there) are the player's own, under
//! `HKCU\Software\PeerParty\Saves\<game>\p<N>\<vendor>\...` (protocol's `registry_key`).
//! Windows', drivers' and stores' keys (`game_registry_key`) stay shared.
//!
//! The calls that name a key by path are hooked in kernelbase (advapi32's forward
//! there; advapi32's own older ones too): opening, creating and deleting keys, and the
//! ones that read, write or delete a value by subkey. A key opened relative to a
//! redirected one is the player's already; one opened relative to a handle to
//! `HKCU\Software` itself is followed (`SOFTWARE`).
//!
//! In player 1's copy with watching on, a game key opened for writing is noted in
//! `discovered.txt`, for the launcher to copy it to other players.
//!
//! A key the player has none of, opened only to read, and that player 1's game was never
//! seen writing (one its installer wrote: where the game is, its version) is read as it
//! is (`read_through`). A subkey of HKCU some other way (`HKEY_USERS\<sid>`,
//! `RegOpenCurrentUser`) isn't followed.

use peerparty_core::sync::traced::Mutex;
use std::collections::HashSet;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;
use peerparty_protocol::saves::{self as layout, Discovered};

use super::vfs;
use crate::log;
use crate::sys::pe::Export;

/// `HKEY_CURRENT_USER`, as a handle value (sign-extended, as Windows defines it).
const HKCU: isize = 0x8000_0001u32 as i32 as isize;
/// Access that writes: set value, create subkey (KEY_WRITE, KEY_ALL_ACCESS), delete.
const WRITE_ACCESS: u32 = 0x2 | 0x4 | 0x1_0000 | 0x0200_0000 | 0x1000_0000 | 0x4000_0000;
/// `ERROR_GEN_FAILURE`, returned if a detour fires before its trampoline is stored.
const ERROR_GEN_FAILURE: i32 = 31;

fn init_software() -> Mutex<HashSet<isize>> {
    Mutex::new("saves.registry.software", HashSet::new())
}

fn init_told_passthrough() -> Mutex<HashSet<String>> {
    Mutex::new("saves.registry.told", HashSet::new())
}

/// Process-global registry hook arming, `HKCU\Software` handle tracking, and log-once state.
///
/// # Lock ordering
/// `software` and `told_passthrough` are independent leaf locks, never nested with each
/// other or held across Win32 registry calls. `software_len` is a lock-free fast-path
/// counter paired with `software`; `told` and `armed` are lock-free atomics. TLS `BUSY`
/// guards re-entrancy on hooked registry APIs.
struct RegistryState {
    /// Handles the game holds to `HKCU\Software` itself: a key opened under one is a path
    /// under `Software`.
    software: LazyLock<Mutex<HashSet<isize>>>,
    /// How many: none nearly always, and then every RegCloseKey and every open under some
    /// other key passes without the lock.
    software_len: std::sync::atomic::AtomicUsize,
    told: AtomicBool,
    armed: AtomicBool,
    told_passthrough: LazyLock<Mutex<HashSet<String>>>,
}

impl RegistryState {
    const fn new() -> Self {
        Self {
            software: LazyLock::new(init_software),
            software_len: std::sync::atomic::AtomicUsize::new(0),
            told: AtomicBool::new(false),
            armed: AtomicBool::new(false),
            told_passthrough: LazyLock::new(init_told_passthrough),
        }
    }
}

static STATE: RegistryState = RegistryState::new();

/// `h` is a handle to `HKCU\Software` itself (`STATE.software`).
fn follow(h: isize) {
    let mut s = super::lock_sdk(&STATE.software, "saves.registry.software");
    s.insert(h);
    STATE.software_len.store(s.len(), Ordering::Release);
}

/// Handle `h` is closed: no longer followed.
fn unfollow(h: isize) {
    if STATE.software_len.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut s = super::lock_sdk(&STATE.software, "saves.registry.software");
    s.remove(&h);
    STATE.software_len.store(s.len(), Ordering::Release);
}

fn followed(h: isize) -> bool {
    STATE.software_len.load(Ordering::Acquire) != 0
        && super::lock_sdk(&STATE.software, "saves.registry.software").contains(&h)
}

thread_local! {
    static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The key a call names (`key` and `sub`), as the player's own: (the key to call with,
/// the subkey), or None to pass the game's. `write` notes it for player 1.
pub fn route(key: isize, sub: &str, write: bool) -> Option<(isize, String)> {
    let st = vfs::state()?;
    let path = if key == HKCU {
        sub.to_string()
    } else if followed(key) {
        format!("Software\\{}", sub.trim_start_matches('\\'))
    } else {
        return None;
    };
    let rest = layout::game_registry_key(&path)?;
    if st.slot == 0 {
        if write {
            let comps: Vec<&str> = rest.split('\\').filter(|c| !c.is_empty()).take(2).collect();
            vfs::note(
                &st,
                Discovered::Registry(format!("Software\\{}", comps.join("\\"))),
            );
        }
        return None;
    }
    let to = format!("{}\\{}", layout::registry_key(&st.game, st.slot), rest);
    if !STATE.told.swap(true, Ordering::Relaxed) {
        log!(
            "saves: player {}'s registry keys are its own: HKCU\\Software\\{rest} is HKCU\\{to}",
            st.slot + 1
        );
    }
    Some((HKCU, to))
}

fn is_software(key: isize, sub: &str) -> bool {
    key == HKCU && sub.trim_matches('\\').eq_ignore_ascii_case("software")
}

trait RegChar: Copy + std::panic::RefUnwindSafe {
    fn read(p: *const Self) -> Option<String>;
    fn encode(s: &str) -> Option<Vec<Self>>;
    fn key_exists(key: isize, sub: *const Self) -> bool;
}

impl RegChar for u16 {
    fn read(p: *const Self) -> Option<String> {
        if p.is_null() {
            None
        } else {
            crate::sys::read::wstr(p as usize)
        }
    }
    fn encode(s: &str) -> Option<Vec<Self>> {
        Some(s.encode_utf16().chain(Some(0)).collect())
    }
    fn key_exists(key: isize, sub: *const Self) -> bool {
        const KEY_QUERY_VALUE: u32 = 0x0001;
        const ERROR_FILE_NOT_FOUND: i32 = 2;
        const ERROR_PATH_NOT_FOUND: i32 = 3;
        let _err = LastErrorGuard::new();
        let mut h: isize = 0;
        let rc = if let Some(real) = OPEN_EX_W.get() {
            unsafe { real.call(key, sub, 0, KEY_QUERY_VALUE, &mut h) }
        } else {
            use windows_sys::Win32::System::Registry::{HKEY, RegOpenKeyExW};
            let mut hk: HKEY = std::ptr::null_mut();
            let rc = unsafe { RegOpenKeyExW(key as HKEY, sub, 0, KEY_QUERY_VALUE, &mut hk) } as i32;
            h = hk as isize;
            rc
        };
        if rc == 0 {
            if let Some(close) = CLOSE.get() {
                unsafe { close.call(h) };
            } else {
                unsafe {
                    windows_sys::Win32::System::Registry::RegCloseKey(
                        h as windows_sys::Win32::System::Registry::HKEY,
                    );
                }
            }
            return true;
        }
        !matches!(rc, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
    }
}

impl RegChar for u8 {
    fn read(p: *const Self) -> Option<String> {
        if p.is_null() { None } else { super::ansi(p) }
    }
    fn encode(s: &str) -> Option<Vec<Self>> {
        use windows_sys::Win32::Globalization::{
            CP_SYMBOL, CP_UTF7, CP_UTF8, GetACP, WideCharToMultiByte,
        };
        const CP_GB18030: u32 = 54936;
        let w: Vec<u16> = s.encode_utf16().collect();
        if w.is_empty() {
            return Some(vec![0]);
        }
        let acp = unsafe { GetACP() };
        let mut used_default = 0i32;
        let used_ptr = if matches!(acp, CP_UTF7 | CP_UTF8 | CP_SYMBOL | CP_GB18030) {
            std::ptr::null_mut()
        } else {
            &mut used_default
        };
        let n = unsafe {
            WideCharToMultiByte(
                acp,
                0,
                w.as_ptr(),
                w.len() as i32,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                used_ptr,
            )
        };
        if n <= 0 || used_default != 0 {
            return None;
        }
        let mut out = vec![0u8; n as usize + 1];
        let written = unsafe {
            WideCharToMultiByte(
                acp,
                0,
                w.as_ptr(),
                w.len() as i32,
                out.as_mut_ptr(),
                n,
                std::ptr::null(),
                used_ptr,
            )
        };
        if written <= 0 || used_default != 0 {
            return None;
        }
        Some(out)
    }
    fn key_exists(key: isize, sub: *const Self) -> bool {
        const KEY_QUERY_VALUE: u32 = 0x0001;
        const ERROR_FILE_NOT_FOUND: i32 = 2;
        const ERROR_PATH_NOT_FOUND: i32 = 3;
        let _err = LastErrorGuard::new();
        let mut h: isize = 0;
        let rc = if let Some(real) = OPEN_EX_A.get() {
            unsafe { real.call(key, sub, 0, KEY_QUERY_VALUE, &mut h) }
        } else {
            use windows_sys::Win32::System::Registry::{HKEY, RegOpenKeyExA};
            let mut hk: HKEY = std::ptr::null_mut();
            let rc = unsafe { RegOpenKeyExA(key as HKEY, sub, 0, KEY_QUERY_VALUE, &mut hk) } as i32;
            h = hk as isize;
            rc
        };
        if rc == 0 {
            if let Some(close) = CLOSE.get() {
                unsafe { close.call(h) };
            } else {
                unsafe {
                    windows_sys::Win32::System::Registry::RegCloseKey(
                        h as windows_sys::Win32::System::Registry::HKEY,
                    );
                }
            }
            return true;
        }
        !matches!(rc, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
    }
}

/// The routed subkey for a wide or ANSI call: (key, NUL-terminated subkey), or None.
fn own_reg<C: RegChar>(key: isize, sub: *const C, write: bool) -> Option<(isize, Vec<C>)> {
    if BUSY.with(|b| b.get()) || (key != HKCU && !followed(key)) {
        return None;
    }
    let st = vfs::state()?;
    if st.slot == 0 && !write {
        return None;
    }
    BUSY.with(|b| b.set(true));
    let r = std::panic::catch_unwind(|| route(key, &C::read(sub).unwrap_or_default(), write))
        .ok()
        .flatten();
    BUSY.with(|b| b.set(false));
    let (k, s) = r?;
    Some((k, C::encode(&s)?))
}

/// Rebinds `$key` and `$sub` to the player's own (kept alive in `$keep`).
macro_rules! own {
    ($key:ident, $sub:ident, $write:expr, $keep:ident) => {
        let $keep = own_reg($key, $sub, $write);
        let ($key, $sub) = match &$keep {
            Some((k, v)) => (*k, v.as_ptr()),
            None => ($key, $sub),
        };
    };
}

/// After a successful open: a handle to `HKCU\Software` itself is followed.
fn opened_reg<C: RegChar>(key: isize, sub: *const C, out: *mut isize, rc: i32) {
    if rc == 0
        && key == HKCU
        && !out.is_null()
        && C::read(sub).is_some_and(|s| is_software(key, &s))
    {
        follow(unsafe { *out });
    }
}

macro_rules! detours {
    ($($name:ident : $ty:ty;)*) => {
        $(static $name: DetourSlot<$ty> = DetourSlot::new();)*
    };
}

type OpenExW = unsafe extern "system" fn(isize, *const u16, u32, u32, *mut isize) -> i32;
type OpenExA = unsafe extern "system" fn(isize, *const u8, u32, u32, *mut isize) -> i32;
type CreateExW = unsafe extern "system" fn(
    isize,
    *const u16,
    u32,
    *mut u16,
    u32,
    u32,
    usize,
    *mut isize,
    *mut u32,
) -> i32;
type CreateExA = unsafe extern "system" fn(
    isize,
    *const u8,
    u32,
    *mut u8,
    u32,
    u32,
    usize,
    *mut isize,
    *mut u32,
) -> i32;
type OpenW = unsafe extern "system" fn(isize, *const u16, *mut isize) -> i32;
type OpenA = unsafe extern "system" fn(isize, *const u8, *mut isize) -> i32;
type DeleteExW = unsafe extern "system" fn(isize, *const u16, u32, u32) -> i32;
type DeleteExA = unsafe extern "system" fn(isize, *const u8, u32, u32) -> i32;
type DeleteW = unsafe extern "system" fn(isize, *const u16) -> i32;
type DeleteA = unsafe extern "system" fn(isize, *const u8) -> i32;
type GetValueW = unsafe extern "system" fn(
    isize,
    *const u16,
    *const u16,
    u32,
    *mut u32,
    *mut u8,
    *mut u32,
) -> i32;
type GetValueA =
    unsafe extern "system" fn(isize, *const u8, *const u8, u32, *mut u32, *mut u8, *mut u32) -> i32;
type SetKeyValueW =
    unsafe extern "system" fn(isize, *const u16, *const u16, u32, *const u8, u32) -> i32;
type SetKeyValueA =
    unsafe extern "system" fn(isize, *const u8, *const u8, u32, *const u8, u32) -> i32;
type DeleteKeyValueW = unsafe extern "system" fn(isize, *const u16, *const u16) -> i32;
type DeleteKeyValueA = unsafe extern "system" fn(isize, *const u8, *const u8) -> i32;
type Close = unsafe extern "system" fn(isize) -> i32;

detours! {
    OPEN_EX_W: OpenExW;
    OPEN_EX_A: OpenExA;
    CREATE_EX_W: CreateExW;
    CREATE_EX_A: CreateExA;
    OPEN_W: OpenW;
    OPEN_A: OpenA;
    CREATE_W: OpenW;
    CREATE_A: OpenA;
    DELETE_EX_W: DeleteExW;
    DELETE_EX_A: DeleteExA;
    DELETE_W: DeleteW;
    DELETE_A: DeleteA;
    DELETE_TREE_W: DeleteW;
    DELETE_TREE_A: DeleteA;
    GET_VALUE_W: GetValueW;
    GET_VALUE_A: GetValueA;
    SET_KEY_VALUE_W: SetKeyValueW;
    SET_KEY_VALUE_A: SetKeyValueA;
    DELETE_KEY_VALUE_W: DeleteKeyValueW;
    DELETE_KEY_VALUE_A: DeleteKeyValueA;
    CLOSE: Close;
}

fn arm<T>(lists: &[&[Export]], name: &str, slot: &DetourSlot<T>, detour: T) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if slot.is_armed() {
        return 0;
    }
    let Some(e) = lists.iter().flat_map(|l| l.iter()).find(|e| e.name == name) else {
        return 0;
    };
    let target: T = unsafe { T::from_ptr(e.addr) };
    usize::from(
        slot.try_arm(target, detour, "saves", name, true) == crate::sys::detour::Armed::Hooked,
    )
}

fn exports_of(dll: &str) -> Vec<Export> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let name: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
    let base = unsafe { GetModuleHandleW(name.as_ptr()) };
    if base.is_null() {
        return Vec::new();
    }
    unsafe { crate::sys::pe::exports(base.cast()) }
        .map(|t| t.code)
        .unwrap_or_default()
}

/// Hooks the registry's key calls (once), in a later player's copy or player 1's when
/// watching.
pub fn attach_kernelbase(kb: &[Export]) -> usize {
    if vfs::state().is_none() || STATE.armed.swap(true, Ordering::SeqCst) {
        return 0;
    }
    let adv = exports_of("advapi32.dll");
    let l: &[&[Export]] = &[kb, &adv];
    let mut n = arm(l, "RegOpenKeyExW", &OPEN_EX_W, open_ex_w as OpenExW)
        + arm(l, "RegOpenKeyExA", &OPEN_EX_A, open_ex_a as OpenExA)
        + arm(l, "RegCreateKeyExW", &CREATE_EX_W, create_ex_w as CreateExW)
        + arm(l, "RegCreateKeyExA", &CREATE_EX_A, create_ex_a as CreateExA)
        + arm(l, "RegOpenKeyW", &OPEN_W, open_w as OpenW)
        + arm(l, "RegOpenKeyA", &OPEN_A, open_a as OpenA)
        + arm(l, "RegCreateKeyW", &CREATE_W, create_w as OpenW)
        + arm(l, "RegCreateKeyA", &CREATE_A, create_a as OpenA)
        + arm(l, "RegDeleteKeyExW", &DELETE_EX_W, delete_ex_w as DeleteExW)
        + arm(l, "RegDeleteKeyExA", &DELETE_EX_A, delete_ex_a as DeleteExA)
        + arm(l, "RegDeleteKeyW", &DELETE_W, delete_w as DeleteW)
        + arm(l, "RegDeleteKeyA", &DELETE_A, delete_a as DeleteA)
        + arm(
            l,
            "RegDeleteTreeW",
            &DELETE_TREE_W,
            delete_tree_w as DeleteW,
        )
        + arm(
            l,
            "RegDeleteTreeA",
            &DELETE_TREE_A,
            delete_tree_a as DeleteA,
        )
        + arm(
            l,
            "RegSetKeyValueW",
            &SET_KEY_VALUE_W,
            set_key_value_w as SetKeyValueW,
        )
        + arm(
            l,
            "RegSetKeyValueA",
            &SET_KEY_VALUE_A,
            set_key_value_a as SetKeyValueA,
        )
        + arm(
            l,
            "RegDeleteKeyValueW",
            &DELETE_KEY_VALUE_W,
            delete_key_value_w as DeleteKeyValueW,
        )
        + arm(
            l,
            "RegDeleteKeyValueA",
            &DELETE_KEY_VALUE_A,
            delete_key_value_a as DeleteKeyValueA,
        )
        + arm(l, "RegCloseKey", &CLOSE, close as Close)
        + arm(l, "RegGetValueA", &GET_VALUE_A, get_value_a as GetValueA);
    // A pane's copy has RegGetValueW hooked already for its screen settings, which then
    // delegates routing and read-through to `get_value_w_with` here (screen_prefs.rs):
    // one detour on it, not two.
    if !crate::screen_prefs::get_value_hooked() {
        n += arm(l, "RegGetValueW", &GET_VALUE_W, get_value_w as GetValueW);
    }
    n
}

/// Arms the registry hooks now (a copy that learnt its player from the LAN).
pub fn arm_now() {
    if STATE.armed.load(Ordering::SeqCst) {
        return;
    }
    let kb = exports_of("kernelbase.dll");
    let n = crate::sys::detour::batch(|| attach_kernelbase(&kb));
    log!("saves registry hooks {n}");
}

/// For RegGetValueW's other detour (screen_prefs.rs): routes the subkey to the player's
/// own registry tree and falls back to the real key when the player does not own the
/// subkey and player 1 was never seen writing it. Returns `(rc, effective_key,
/// routed_subkey)` so the caller sees which key actually answered.
pub fn get_value_w_with(
    key: isize,
    sub: *const u16,
    call: impl FnMut(isize, *const u16) -> i32,
) -> (i32, isize, Option<Vec<u16>>) {
    get_value_impl(key, sub, call)
}

/// A later player's game keys start with the engine's record of the build's screen
/// defaults that player 1's hold (Unity's `Screenmanager … Default_h…`). Unity compares it
/// with the build's at start: with none, it takes any saved screen size as stale and
/// starts at the build's, never asking for the saved one, which a copy in a pane answers
/// with its pane's (screen_prefs.rs). The values are the build's, the same for every
/// player: none of player 1's settings or progress come with them.
pub fn seed_build_defaults() {
    let Some(st) = vfs::state().filter(|s| s.slot != 0) else {
        return;
    };
    BUSY.with(|b| b.set(true));
    let r = std::panic::catch_unwind(|| {
        for k in vfs::noted_registry().iter().take(16) {
            let Some(rest) = layout::game_registry_key(k) else {
                continue;
            };
            let mine = format!("{}\\{}", layout::registry_key(&st.game, st.slot), rest);
            seed_key(k, &mine, st.slot);
        }
    });
    BUSY.with(|b| b.set(false));
    if r.is_err() {
        log!(
            "saves: copying the engine's screen defaults to player {}'s keys failed",
            st.slot + 1
        );
    }
}

/// `seed_build_defaults` for one key: player 1's `real`, the player's own `mine`.
fn seed_key(real: &str, mine: &str, slot: u32) {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
        RegCloseKey, RegCreateKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW,
    };
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let mut h: HKEY = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w(real).as_ptr(), 0, KEY_READ, &mut h) } != 0 {
        return;
    }
    let (mut defaults, mut screen) = (Vec::new(), false);
    for i in 0..4096 {
        let mut name = [0u16; 256];
        let (mut name_len, mut kind, mut v, mut len) = (name.len() as u32, 0u32, 0u32, 4u32);
        let rc = unsafe {
            RegEnumValueW(
                h,
                i,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                &mut kind,
                (&mut v as *mut u32).cast(),
                &mut len,
            )
        };
        const ERROR_MORE_DATA: u32 = 234;
        if rc == ERROR_MORE_DATA {
            continue;
        }
        if rc != 0 {
            break;
        }
        let n = String::from_utf16_lossy(&name[..name_len as usize]);
        match crate::screen_prefs::is_default(&n) {
            Some(true) if kind == REG_DWORD && len == 4 => defaults.push((n, v)),
            Some(_) => screen = true,
            None => {}
        }
    }
    unsafe { RegCloseKey(h) };
    if defaults.is_empty() {
        if screen {
            log!(
                "saves: player 1's HKCU\\{real} has the engine's saved screen size but not its record of the build's defaults: player {} starts at the build's size until its copy has run once",
                slot + 1
            );
        }
        return;
    }
    let mut mh: HKEY = std::ptr::null_mut();
    if unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w(mine).as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            std::ptr::null(),
            &mut mh,
            std::ptr::null_mut(),
        )
    } != 0
    {
        log!(
            "saves: player {}'s HKCU\\{mine} couldn't be made for the engine's screen defaults",
            slot + 1
        );
        return;
    }
    let mut copied = Vec::new();
    for (n, v) in &defaults {
        let name = w(n);
        let mut len = 0u32;
        if unsafe {
            RegQueryValueExW(
                mh,
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut len,
            )
        } == 0
        {
            continue;
        }
        if unsafe { RegSetValueExW(mh, name.as_ptr(), 0, REG_DWORD, (v as *const u32).cast(), 4) }
            == 0
        {
            copied.push(format!(
                "{}={v}",
                n.split("_h")
                    .next()
                    .unwrap_or(n)
                    .trim_start_matches("Screenmanager ")
            ));
        }
    }
    unsafe { RegCloseKey(mh) };
    if copied.is_empty() {
        log!(
            "saves: player {} has the engine's record of the build's screen defaults already ({} values)",
            slot + 1,
            defaults.len()
        );
    } else {
        log!(
            "saves: player {}'s keys get the engine's record of the build's screen defaults from player 1's ({}): the engine then reads the saved screen size, which a pane answers with its own",
            slot + 1,
            copied.join(", ")
        );
    }
}

/// A read-only open of a key the later player has none of, and that player 1's game was
/// never seen writing (an installer's: the game's folder, its version): the real key is
/// read. A key the game writes (its settings, PlayerPrefs, progress) is the player's own
/// or nothing, and a handle opened to write is always the player's.
fn read_through(key: isize, sub: &str, rc: i32) -> bool {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    if rc != ERROR_FILE_NOT_FOUND {
        return false;
    }
    let path = if key == HKCU {
        sub.to_string()
    } else {
        format!("Software\\{}", sub.trim_start_matches('\\'))
    };
    let Some(rest) = layout::game_registry_key(&path) else {
        return false;
    };
    if vfs::written_by_first(&path) {
        return false;
    }
    let root: Vec<&str> = rest.split('\\').filter(|c| !c.is_empty()).take(2).collect();
    let root = root.join("\\");
    let mut told = super::lock_sdk(&STATE.told_passthrough, "saves.registry.told");
    if told.len() < 32 && told.insert(root.to_lowercase()) {
        log!(
            "saves: HKCU\\Software\\{root} is read as it is (only read, none of the player's own, and player 1's game was never seen writing it)"
        );
    }
    true
}

fn open_ex_impl<C: RegChar>(
    key: isize,
    sub: *const C,
    sam: u32,
    out: *mut isize,
    call: impl Fn(isize, *const C) -> i32,
) -> i32 {
    let (k0, s0) = (key, sub);
    let write = sam & WRITE_ACCESS != 0;
    own!(key, sub, write, keep);
    let mut rc = call(key, sub);
    if keep.is_some()
        && !write
        && !s0.is_null()
        && read_through(k0, &C::read(s0).unwrap_or_default(), rc)
    {
        rc = call(k0, s0);
    }
    {
        let _err = LastErrorGuard::new();
        opened_reg(k0, s0, out, rc);
    }
    rc
}

fn open_write_impl<C: RegChar>(
    key: isize,
    sub: *const C,
    out: *mut isize,
    call: impl FnOnce(isize, *const C) -> i32,
) -> i32 {
    let (k0, s0) = (key, sub);
    own!(key, sub, true, keep);
    let rc = call(key, sub);
    {
        let _err = LastErrorGuard::new();
        opened_reg(k0, s0, out, rc);
    }
    rc
}

fn subkey_write_impl<C: RegChar>(
    key: isize,
    sub: *const C,
    skip_null: bool,
    call: impl FnOnce(isize, *const C) -> i32,
) -> i32 {
    if skip_null && sub.is_null() {
        return call(key, sub);
    }
    own!(key, sub, true, keep);
    call(key, sub)
}

fn get_value_impl<C: RegChar>(
    key: isize,
    sub: *const C,
    mut call: impl FnMut(isize, *const C) -> i32,
) -> (i32, isize, Option<Vec<C>>) {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    if sub.is_null() {
        return (call(key, sub), key, None);
    }
    let (k0, s0) = (key, sub);
    own!(key, sub, false, keep);
    let rc = call(key, sub);
    // RegGetValue returns ERROR_FILE_NOT_FOUND for both a missing subkey and a missing
    // value inside an existing subkey. Only read through when the player does not own
    // the subkey itself, so an absent or deleted value never leaks player 1's value.
    if keep.is_some() && rc == ERROR_FILE_NOT_FOUND {
        let fallback = {
            let _err = LastErrorGuard::new();
            !C::key_exists(key, sub) && read_through(k0, &C::read(s0).unwrap_or_default(), rc)
        };
        if fallback {
            return (call(k0, s0), k0, None);
        }
    }
    (rc, key, keep.map(|(_, s)| s))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open_ex_w(key: isize, sub: *const u16, options: u32, sam: u32, out: *mut isize) -> i32 {
        let Some(real) = OPEN_EX_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        open_ex_impl(key, sub, sam, out, |k, s| unsafe { real.call(k, s, options, sam, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open_ex_a(key: isize, sub: *const u8, options: u32, sam: u32, out: *mut isize) -> i32 {
        let Some(real) = OPEN_EX_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        open_ex_impl(key, sub, sam, out, |k, s| unsafe { real.call(k, s, options, sam, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_ex_w(key: isize, sub: *const u16, reserved: u32, class: *mut u16, options: u32, sam: u32, sa: usize, out: *mut isize, disposition: *mut u32) -> i32 {
        let Some(real) = CREATE_EX_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, reserved, class, options, sam, sa, out, disposition) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_ex_a(key: isize, sub: *const u8, reserved: u32, class: *mut u8, options: u32, sam: u32, sa: usize, out: *mut isize, disposition: *mut u32) -> i32 {
        let Some(real) = CREATE_EX_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, reserved, class, options, sam, sa, out, disposition) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open_w(key: isize, sub: *const u16, out: *mut isize) -> i32 {
        let Some(real) = OPEN_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open_a(key: isize, sub: *const u8, out: *mut isize) -> i32 {
        let Some(real) = OPEN_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_w(key: isize, sub: *const u16, out: *mut isize) -> i32 {
        let Some(real) = CREATE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_a(key: isize, sub: *const u8, out: *mut isize) -> i32 {
        let Some(real) = CREATE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_ex_w(key: isize, sub: *const u16, sam: u32, reserved: u32) -> i32 {
        let Some(real) = DELETE_EX_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, false, |k, s| unsafe { real.call(k, s, sam, reserved) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_ex_a(key: isize, sub: *const u8, sam: u32, reserved: u32) -> i32 {
        let Some(real) = DELETE_EX_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, false, |k, s| unsafe { real.call(k, s, sam, reserved) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_w(key: isize, sub: *const u16) -> i32 {
        let Some(real) = DELETE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, false, |k, s| unsafe { real.call(k, s) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_a(key: isize, sub: *const u8) -> i32 {
        let Some(real) = DELETE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, false, |k, s| unsafe { real.call(k, s) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_tree_w(key: isize, sub: *const u16) -> i32 {
        let Some(real) = DELETE_TREE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // No subkey: the key itself, which a routed open made the player's already.
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_tree_a(key: isize, sub: *const u8) -> i32 {
        let Some(real) = DELETE_TREE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_value_w(key: isize, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        let Some(real) = GET_VALUE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        get_value_impl(key, sub, |k, s| unsafe { real.call(k, s, value, flags, kind, data, len) }).0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_value_a(key: isize, sub: *const u8, value: *const u8, flags: u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        let Some(real) = GET_VALUE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        get_value_impl(key, sub, |k, s| unsafe { real.call(k, s, value, flags, kind, data, len) }).0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_key_value_w(key: isize, sub: *const u16, value: *const u16, kind: u32, data: *const u8, len: u32) -> i32 {
        let Some(real) = SET_KEY_VALUE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s, value, kind, data, len) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_key_value_a(key: isize, sub: *const u8, value: *const u8, kind: u32, data: *const u8, len: u32) -> i32 {
        let Some(real) = SET_KEY_VALUE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s, value, kind, data, len) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_key_value_w(key: isize, sub: *const u16, value: *const u16) -> i32 {
        let Some(real) = DELETE_KEY_VALUE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s, value) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_key_value_a(key: isize, sub: *const u8, value: *const u8) -> i32 {
        let Some(real) = DELETE_KEY_VALUE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s, value) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn close(key: isize) -> i32 {
        // Before the handle's value can be reused.
        if key != 0 {
            unfollow(key);
        }
        let Some(real) = CLOSE.get() else {
            return ERROR_GEN_FAILURE;
        };
        unsafe { real.call(key) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A later player's game keys are under PeerParty's key for it, Windows' stay;
    /// player 1's are only noted.
    #[test]
    fn a_later_players_keys_are_its_own() {
        let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
        let base = std::env::temp_dir().join(format!("peerparty-reg-route-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        vfs::tests::install(vfs::tests::test_state(&base, 1, false));
        assert_eq!(
            route(HKCU, r"Software\PeerPartyTest\Game", false),
            Some((
                HKCU,
                r"Software\PeerParty\Saves\test-game-00000000\p2\PeerPartyTest\Game".into()
            ))
        );
        assert_eq!(route(HKCU, r"Software\Microsoft\Windows", true), None);
        assert_eq!(route(HKCU, r"Software", true), None);
        assert_eq!(
            route(0x1234, r"PeerPartyTest\Game", true),
            None,
            "a key not followed"
        );
        follow(0x1234);
        assert_eq!(
            route(0x1234, r"PeerPartyTest\Game", true),
            Some((
                HKCU,
                r"Software\PeerParty\Saves\test-game-00000000\p2\PeerPartyTest\Game".into()
            )),
            "under a handle to Software"
        );
        unfollow(0x1234);
        assert_eq!(STATE.software_len.load(Ordering::Relaxed), 0);
        vfs::tests::install(vfs::tests::test_state(&base, 0, false));
        assert_eq!(route(HKCU, r"Software\PeerPartyTest\Game\Sub", true), None);
        let noted = std::fs::read_to_string(
            base.join(r"data\saves\test-game-00000000\player-1\discovered.txt"),
        )
        .unwrap();
        assert!(
            Discovered::parse_all(&noted)
                .contains(&Discovered::Registry(r"Software\PeerPartyTest\Game".into())),
            "{noted}"
        );
        vfs::tests::uninstall();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// An installer's key, only read, reads through; one player 1's game writes doesn't.
    #[test]
    fn only_keys_the_game_never_writes_read_through() {
        let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
        let base =
            std::env::temp_dir().join(format!("peerparty-reg-through-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let st = vfs::tests::test_state(&base, 1, false);
        std::fs::create_dir_all(&st.first).unwrap();
        std::fs::write(
            st.first.join(layout::DISCOVERED),
            "registry\tSoftware\\PeerPartyTest\\Game\r\n",
        )
        .unwrap();
        vfs::tests::install(st);
        vfs::load_noted();
        assert!(
            read_through(HKCU, r"Software\Python\PythonCore\3.12\PythonPath", 2),
            "an installer's key"
        );
        assert!(
            !read_through(HKCU, r"Software\PeerPartyTest\Game", 2),
            "the game writes it"
        );
        assert!(
            !read_through(HKCU, r"Software\PeerPartyTest\Game\Sub", 2),
            "below a key the game writes"
        );
        assert!(
            !read_through(HKCU, r"Software\Python\PythonCore", 0),
            "the player has it"
        );
        assert!(
            !read_through(HKCU, r"Software\Microsoft\Windows", 2),
            "not a game's"
        );
        vfs::tests::uninstall();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A later player's key gets the build's screen defaults player 1's holds, and only
    /// those: not its saved size or anything else, and not over the player's own.
    #[test]
    fn a_later_player_starts_with_the_builds_screen_defaults() {
        use windows_sys::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_DWORD, REG_OPTION_NON_VOLATILE,
            RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW,
            RegSetValueExW,
        };
        let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let tag = format!("{}{}", std::process::id(), std::mem::size_of::<usize>());
        let real = format!(r"Software\PeerPartySeedTest{tag}\Game");
        let game = format!("test-seed-{tag}");
        let mine = format!(
            r"{}\PeerPartySeedTest{tag}\Game",
            layout::registry_key(&game, 1)
        );
        let set = |key: &str, vals: &[(&str, u32)]| {
            let mut h: HKEY = std::ptr::null_mut();
            assert_eq!(
                unsafe {
                    RegCreateKeyExW(
                        HKEY_CURRENT_USER,
                        w(key).as_ptr(),
                        0,
                        std::ptr::null(),
                        REG_OPTION_NON_VOLATILE,
                        KEY_ALL_ACCESS,
                        std::ptr::null(),
                        &mut h,
                        std::ptr::null_mut(),
                    )
                },
                0
            );
            for (n, v) in vals {
                unsafe {
                    RegSetValueExW(h, w(n).as_ptr(), 0, REG_DWORD, (v as *const u32).cast(), 4)
                };
            }
            unsafe { RegCloseKey(h) };
        };
        let get = |key: &str, n: &str| {
            let (mut v, mut len) = (0u32, 4u32);
            let rc = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    w(key).as_ptr(),
                    w(n).as_ptr(),
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    (&mut v as *mut u32).cast(),
                    &mut len,
                )
            };
            (rc == 0).then_some(v)
        };
        let (width_default, mode_default) = (
            "Screenmanager Resolution Width Default_h680557497",
            "Screenmanager Fullscreen mode Default_h401710285",
        );
        set(
            &real,
            &[
                (width_default, 1280),
                (mode_default, 3),
                ("Screenmanager Resolution Width_h182942802", 3440),
                ("Progress", 7),
            ],
        );
        set(&mine, &[(mode_default, 1)]);
        seed_key(&real, &mine, 1);
        assert_eq!(get(&mine, width_default), Some(1280), "the build's default");
        assert_eq!(get(&mine, mode_default), Some(1), "the player's own stays");
        assert_eq!(
            get(&mine, "Screenmanager Resolution Width_h182942802"),
            None,
            "player 1's saved size isn't copied"
        );
        assert_eq!(get(&mine, "Progress"), None, "nor the game's own values");
        unsafe {
            RegDeleteTreeW(
                HKEY_CURRENT_USER,
                w(&format!(r"Software\PeerPartySeedTest{tag}")).as_ptr(),
            );
            RegDeleteTreeW(
                HKEY_CURRENT_USER,
                w(layout::registry_key(&game, 1).rsplit_once('\\').unwrap().0).as_ptr(),
            );
        }
    }

    /// The real calls: player 2 writes `HKCU\Software\PeerPartyTest\Game`'s value; the
    /// real key is untouched and the value is in player 2's key.
    #[test]
    fn the_registry_calls_go_to_the_players_key() {
        use windows_sys::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, KEY_READ, REG_DWORD, REG_OPTION_NON_VOLATILE,
            RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW,
            RegOpenKeyExW, RegSetValueExW,
        };
        let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
        let base = std::env::temp_dir().join(format!(
            "peerparty-reg-{}-{}",
            std::process::id(),
            std::mem::size_of::<usize>()
        ));
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let mut st = vfs::tests::test_state(&base, 1, false);
        // A game id of this run's own: x64 and x86 tests may run at once.
        st.game = format!(
            "test-game-{:08x}",
            std::process::id() ^ (std::mem::size_of::<usize>() as u32)
        );
        let game = st.game.clone();
        let sub = format!(r"Software\PeerPartyTest{}\Game", std::process::id());
        let mine = format!(
            r"{}\PeerPartyTest{}\Game",
            layout::registry_key(&game, 1),
            std::process::id()
        );
        vfs::tests::install(st);
        let kb = exports_of("kernelbase.dll");
        attach_kernelbase(&kb);
        let mut h: HKEY = std::ptr::null_mut();
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w(&sub).as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut h,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0);
        let v: u32 = 2;
        assert_eq!(
            unsafe {
                RegSetValueExW(
                    h,
                    w("Progress").as_ptr(),
                    0,
                    REG_DWORD,
                    (&v as *const u32).cast(),
                    4,
                )
            },
            0
        );
        unsafe { RegCloseKey(h) };
        vfs::tests::uninstall();
        // Seen as player 1 (nothing routed): the real key isn't there, player 2's holds it.
        let mut real: HKEY = std::ptr::null_mut();
        assert_ne!(
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w(&sub).as_ptr(), 0, KEY_READ, &mut real) },
            0,
            "the real key untouched"
        );
        let (mut got, mut len) = (0u32, 4u32);
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w(&mine).as_ptr(),
                w("Progress").as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut got as *mut u32).cast(),
                &mut len,
            )
        };
        assert_eq!((rc, got), (0, 2));
        unsafe {
            RegDeleteTreeW(
                HKEY_CURRENT_USER,
                w(layout::registry_key(&game, 1).rsplit_once('\\').unwrap().0).as_ptr(),
            )
        };
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn get_value_does_not_read_through_when_player_owns_the_key() {
        use windows_sys::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_DWORD, REG_OPTION_NON_VOLATILE,
            RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW,
            RegSetValueExW,
        };
        let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
        let tag = format!("{}-{}", std::process::id(), std::mem::size_of::<usize>());
        let base = std::env::temp_dir().join(format!("peerparty-reg-gv-{tag}"));
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let mut st = vfs::tests::test_state(&base, 1, false);
        st.game = format!(
            "test-gv-{:08x}",
            std::process::id() ^ (std::mem::size_of::<usize>() as u32)
        );
        let game = st.game.clone();
        let vendor_root = format!(r"Software\PeerPartyGetValueTest{tag}");
        let owned_sub = format!(r"{vendor_root}\Owned");
        let missing_sub = format!(r"{vendor_root}\Installer");
        let set_dword = |sub: &str, name: &str, val: u32| {
            let mut h: HKEY = std::ptr::null_mut();
            let rc = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    w(sub).as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_ALL_ACCESS,
                    std::ptr::null(),
                    &mut h,
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(rc, 0);
            let rc = unsafe {
                RegSetValueExW(
                    h,
                    w(name).as_ptr(),
                    0,
                    REG_DWORD,
                    (&val as *const u32).cast(),
                    4,
                )
            };
            assert_eq!(rc, 0);
            unsafe { RegCloseKey(h) };
        };

        // Seed player 1's real keys before enabling player 2's VFS.
        set_dword(&owned_sub, "Player1Only", 99);
        set_dword(&missing_sub, "InstallFlag", 42);

        vfs::tests::install(st);
        let kb = exports_of("kernelbase.dll");
        attach_kernelbase(&kb);

        // Player 2 creates its own `Owned` key with a different value, leaving `Player1Only` absent.
        set_dword(&owned_sub, "Player2Val", 7);

        let mut got = 0u32;
        let mut len = 4u32;
        let rc_owned = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w(&owned_sub).as_ptr(),
                w("Player1Only").as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut got as *mut u32).cast(),
                &mut len,
            )
        };
        assert_eq!(
            rc_owned, 2,
            "missing value in player 2's own key must not leak player 1's value"
        );

        // A key player 2 does not own at all (not written by player 1 under watch) still reads through.
        let mut inst = 0u32;
        let mut inst_len = 4u32;
        let rc_missing = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w(&missing_sub).as_ptr(),
                w("InstallFlag").as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut inst as *mut u32).cast(),
                &mut inst_len,
            )
        };
        assert_eq!((rc_missing, inst), (0, 42));

        // Verify `get_value_w_with` (used by screen_prefs::get_w in split-screen panes)
        // preserves identical routing and read-through behavior.
        let real = GET_VALUE_W.get().expect("RegGetValueW hooked");
        let mut p2_val = 0u32;
        let mut p2_len = 4u32;
        let p2_name = w("Player2Val");
        let (rc_p2, eff_k, eff_s) = get_value_w_with(HKCU, w(&owned_sub).as_ptr(), |k, s| unsafe {
            real.call(
                k,
                s,
                p2_name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut p2_val as *mut u32).cast(),
                &mut p2_len,
            )
        });
        assert_eq!((rc_p2, p2_val, eff_k), (0, 7, HKCU));
        assert!(eff_s.is_some(), "owned key must stay routed");

        let mut p1_val = 0u32;
        let mut p1_len = 4u32;
        let p1_name = w("Player1Only");
        let (rc_p1, _, eff_s_owned) =
            get_value_w_with(HKCU, w(&owned_sub).as_ptr(), |k, s| unsafe {
                real.call(
                    k,
                    s,
                    p1_name.as_ptr(),
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    (&mut p1_val as *mut u32).cast(),
                    &mut p1_len,
                )
            });
        assert_eq!(rc_p1, 2);
        assert!(eff_s_owned.is_some());

        let mut fb_val = 0u32;
        let mut fb_len = 4u32;
        let fb_name = w("InstallFlag");
        let (rc_fb, eff_k_fb, eff_s_fb) =
            get_value_w_with(HKCU, w(&missing_sub).as_ptr(), |k, s| unsafe {
                real.call(
                    k,
                    s,
                    fb_name.as_ptr(),
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    (&mut fb_val as *mut u32).cast(),
                    &mut fb_len,
                )
            });
        assert_eq!((rc_fb, fb_val, eff_k_fb), (0, 42, HKCU));
        assert!(
            eff_s_fb.is_none(),
            "read-through fallback must report the real subkey"
        );

        vfs::tests::uninstall();
        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, w(&vendor_root).as_ptr());
            RegDeleteTreeW(
                HKEY_CURRENT_USER,
                w(layout::registry_key(&game, 1).rsplit_once('\\').unwrap().0).as_ptr(),
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ansi_encode_handles_empty_string() {
        assert_eq!(<u8 as RegChar>::encode(""), Some(vec![0]));
    }
}
