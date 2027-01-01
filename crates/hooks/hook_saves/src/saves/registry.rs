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

use std::sync::atomic::Ordering;

use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;
use peerparty_protocol::saves::{self as layout, Discovered};

use super::vfs;
use crate::log;
use crate::sys::pe::Export;

mod seed;
mod state;
use seed::read_through;
pub use seed::seed_build_defaults;
#[cfg(test)]
use seed::seed_key;
use state::{BUSY, HKCU, STATE};

#[cfg(test)]
mod tests;

/// Access that writes: set value, create subkey (KEY_WRITE, KEY_ALL_ACCESS), delete.
const WRITE_ACCESS: u32 = 0x2 | 0x4 | 0x1_0000 | 0x0200_0000 | 0x1000_0000 | 0x4000_0000;
/// `ERROR_ACCESS_DENIED`, returned when a non-slot-0 copy tries to mutate `HKCU` or
/// `HKCU\Software` directly with a null/empty subkey.
const ERROR_ACCESS_DENIED: i32 = 5;
/// `ERROR_GEN_FAILURE`, returned if a detour fires before its trampoline is stored.
const ERROR_GEN_FAILURE: i32 = 31;
/// `ERROR_NO_UNICODE_TRANSLATION`, returned when a redirected registry subkey cannot be
/// represented in the caller's ANSI code page.
const ERROR_NO_UNICODE_TRANSLATION: i32 = 1113;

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

fn registry_prefix(rest: &str) -> String {
    let mut it = rest.split('\\').filter(|c| !c.is_empty());
    match (it.next(), it.next()) {
        (Some(a), Some(b)) => format!("Software\\{a}\\{b}"),
        (Some(a), None) => format!("Software\\{a}"),
        (None, _) => "Software\\".to_owned(),
    }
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
            vfs::note(&st, Discovered::Registry(registry_prefix(rest)));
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

fn key_exists_with(open: impl FnOnce(&mut isize) -> i32) -> bool {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PATH_NOT_FOUND: i32 = 3;
    let _err = LastErrorGuard::new();
    let mut h: isize = 0;
    let rc = open(&mut h);
    if rc == 0 {
        if let Some(close) = CLOSE.get() {
            // SAFETY: `h` was just opened above and is closed once here.
            unsafe { close.call(h) };
        } else {
            // SAFETY: `h` was just opened above and is closed once here.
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
        key_exists_with(|h| {
            if let Some(real) = OPEN_EX_W.get() {
                // SAFETY: Trampoline is armed for `RegOpenKeyExW`; `sub` and `h` are valid.
                unsafe { real.call(key, sub, 0, KEY_QUERY_VALUE, h) }
            } else {
                use windows_sys::Win32::System::Registry::{HKEY, RegOpenKeyExW};
                let mut hk: HKEY = std::ptr::null_mut();
                // SAFETY: `sub` is the caller's NUL-terminated UTF-16 subkey and `hk` is writable.
                let rc =
                    unsafe { RegOpenKeyExW(key as HKEY, sub, 0, KEY_QUERY_VALUE, &mut hk) } as i32;
                *h = hk as isize;
                rc
            }
        })
    }
}

impl RegChar for u8 {
    fn read(p: *const Self) -> Option<String> {
        if p.is_null() { None } else { super::ansi(p) }
    }
    fn encode(s: &str) -> Option<Vec<Self>> {
        super::hooks::encode_ansi(s, true)
    }
    fn key_exists(key: isize, sub: *const Self) -> bool {
        const KEY_QUERY_VALUE: u32 = 0x0001;
        key_exists_with(|h| {
            if let Some(real) = OPEN_EX_A.get() {
                // SAFETY: Trampoline is armed for `RegOpenKeyExA`; `sub` and `h` are valid.
                unsafe { real.call(key, sub, 0, KEY_QUERY_VALUE, h) }
            } else {
                use windows_sys::Win32::System::Registry::{HKEY, RegOpenKeyExA};
                let mut hk: HKEY = std::ptr::null_mut();
                // SAFETY: `sub` is the caller's NUL-terminated ANSI subkey and `hk` is writable.
                let rc =
                    unsafe { RegOpenKeyExA(key as HKEY, sub, 0, KEY_QUERY_VALUE, &mut hk) } as i32;
                *h = hk as isize;
                rc
            }
        })
    }
}

/// The routed subkey outcome for a registry call.
enum OwnReg<C> {
    Same,
    To(isize, Vec<C>),
    Unencodable,
}

/// The routed subkey for a wide or ANSI call: (key, NUL-terminated subkey), `Same`, or
/// `Unencodable` if routing matched but the target cannot be encoded in `C`.
fn own_reg<C: RegChar>(key: isize, sub: *const C, write: bool) -> OwnReg<C> {
    if BUSY.with(|b| b.get()) || (key != HKCU && !followed(key)) {
        return OwnReg::Same;
    }
    let Some(st) = vfs::state() else {
        return OwnReg::Same;
    };
    if st.slot == 0 && !write {
        return OwnReg::Same;
    }
    BUSY.with(|b| b.set(true));
    let r = std::panic::catch_unwind(|| route(key, &C::read(sub).unwrap_or_default(), write))
        .ok()
        .flatten();
    BUSY.with(|b| b.set(false));
    let Some((k, s)) = r else {
        return OwnReg::Same;
    };
    C::encode(&s).map_or(OwnReg::Unencodable, |v| OwnReg::To(k, v))
}

/// Rebinds `$key` and `$sub` to the player's own (kept alive in `$keep`), or returns
/// `$unencodable` when a redirected subkey cannot be encoded in the call's width.
macro_rules! own {
    ($key:ident, $sub:ident, $write:expr, $keep:ident, $unencodable:expr) => {
        let $keep = own_reg($key, $sub, $write);
        let ($key, $sub) = match &$keep {
            OwnReg::To(k, v) => (*k, v.as_ptr()),
            OwnReg::Same => ($key, $sub),
            OwnReg::Unencodable => return $unencodable,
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
        // SAFETY: `rc == 0` indicates the registry open succeeded and wrote a handle to non-null `out`.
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
    // SAFETY: `e.addr` is an exported entry point from kernelbase/advapi32 matching `T`.
    let target: T = unsafe { T::from_ptr(e.addr) };
    usize::from(
        slot.try_arm(target, detour, "saves", name, true) == crate::sys::detour::Armed::Hooked,
    )
}

fn exports_of(dll: &str) -> Vec<Export> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let name: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `name` is a live NUL-terminated UTF-16 DLL name.
    let base = unsafe { GetModuleHandleW(name.as_ptr()) };
    if base.is_null() {
        return Vec::new();
    }
    // SAFETY: `base` is a loaded module handle returned by `GetModuleHandleW`.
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

fn open_ex_impl<C: RegChar>(
    key: isize,
    sub: *const C,
    sam: u32,
    out: *mut isize,
    call: impl Fn(isize, *const C) -> i32,
) -> i32 {
    let (k0, s0) = (key, sub);
    let write = sam & WRITE_ACCESS != 0;
    own!(key, sub, write, keep, ERROR_NO_UNICODE_TRANSLATION);
    let mut rc = call(key, sub);
    if matches!(keep, OwnReg::To(..))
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
    own!(key, sub, true, keep, ERROR_NO_UNICODE_TRANSLATION);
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
    if skip_null && (sub.is_null() || C::read(sub).is_none_or(|s| s.is_empty())) {
        if (key == HKCU || followed(key)) && vfs::state().is_some_and(|st| st.slot != 0) {
            return ERROR_ACCESS_DENIED;
        }
        return call(key, sub);
    }
    own!(key, sub, true, keep, ERROR_NO_UNICODE_TRANSLATION);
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
    own!(
        key,
        sub,
        false,
        keep,
        (ERROR_NO_UNICODE_TRANSLATION, k0, None)
    );
    let rc = call(key, sub);
    // RegGetValue returns ERROR_FILE_NOT_FOUND for both a missing subkey and a missing
    // value inside an existing subkey. Only read through when the player does not own
    // the subkey itself, so an absent or deleted value never leaks player 1's value.
    if matches!(keep, OwnReg::To(..)) && rc == ERROR_FILE_NOT_FOUND {
        let fallback = {
            let _err = LastErrorGuard::new();
            !C::key_exists(key, sub) && read_through(k0, &C::read(s0).unwrap_or_default(), rc)
        };
        if fallback {
            return (call(k0, s0), k0, None);
        }
    }
    let routed = match keep {
        OwnReg::To(_, s) => Some(s),
        OwnReg::Same | OwnReg::Unencodable => None,
    };
    (rc, key, routed)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open_ex_w(key: isize, sub: *const u16, options: u32, sam: u32, out: *mut isize) -> i32 {
        let Some(real) = OPEN_EX_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegOpenKeyExW` trampoline.
        open_ex_impl(key, sub, sam, out, |k, s| unsafe { real.call(k, s, options, sam, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open_ex_a(key: isize, sub: *const u8, options: u32, sam: u32, out: *mut isize) -> i32 {
        let Some(real) = OPEN_EX_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegOpenKeyExA` trampoline.
        open_ex_impl(key, sub, sam, out, |k, s| unsafe { real.call(k, s, options, sam, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_ex_w(key: isize, sub: *const u16, reserved: u32, class: *mut u16, options: u32, sam: u32, sa: usize, out: *mut isize, disposition: *mut u32) -> i32 {
        let Some(real) = CREATE_EX_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegCreateKeyExW` trampoline.
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, reserved, class, options, sam, sa, out, disposition) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_ex_a(key: isize, sub: *const u8, reserved: u32, class: *mut u8, options: u32, sam: u32, sa: usize, out: *mut isize, disposition: *mut u32) -> i32 {
        let Some(real) = CREATE_EX_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegCreateKeyExA` trampoline.
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, reserved, class, options, sam, sa, out, disposition) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open_w(key: isize, sub: *const u16, out: *mut isize) -> i32 {
        let Some(real) = OPEN_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegOpenKeyW` trampoline.
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open_a(key: isize, sub: *const u8, out: *mut isize) -> i32 {
        let Some(real) = OPEN_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegOpenKeyA` trampoline.
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_w(key: isize, sub: *const u16, out: *mut isize) -> i32 {
        let Some(real) = CREATE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegCreateKeyW` trampoline.
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_a(key: isize, sub: *const u8, out: *mut isize) -> i32 {
        let Some(real) = CREATE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegCreateKeyA` trampoline.
        open_write_impl(key, sub, out, |k, s| unsafe { real.call(k, s, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_ex_w(key: isize, sub: *const u16, sam: u32, reserved: u32) -> i32 {
        let Some(real) = DELETE_EX_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegDeleteKeyExW` trampoline.
        subkey_write_impl(key, sub, false, |k, s| unsafe { real.call(k, s, sam, reserved) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_ex_a(key: isize, sub: *const u8, sam: u32, reserved: u32) -> i32 {
        let Some(real) = DELETE_EX_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegDeleteKeyExA` trampoline.
        subkey_write_impl(key, sub, false, |k, s| unsafe { real.call(k, s, sam, reserved) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_w(key: isize, sub: *const u16) -> i32 {
        let Some(real) = DELETE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegDeleteKeyW` trampoline.
        subkey_write_impl(key, sub, false, |k, s| unsafe { real.call(k, s) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_a(key: isize, sub: *const u8) -> i32 {
        let Some(real) = DELETE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegDeleteKeyA` trampoline.
        subkey_write_impl(key, sub, false, |k, s| unsafe { real.call(k, s) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_tree_w(key: isize, sub: *const u16) -> i32 {
        let Some(real) = DELETE_TREE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // No subkey: the key itself, which a routed open made the player's already
        // (unless it is `HKCU` or a followed `HKCU\Software` handle, which `subkey_write_impl` guards).
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegDeleteTreeW` trampoline.
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_tree_a(key: isize, sub: *const u8) -> i32 {
        let Some(real) = DELETE_TREE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegDeleteTreeA` trampoline.
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_value_w(key: isize, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        let Some(real) = GET_VALUE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegGetValueW` trampoline.
        get_value_impl(key, sub, |k, s| unsafe { real.call(k, s, value, flags, kind, data, len) }).0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_value_a(key: isize, sub: *const u8, value: *const u8, flags: u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        let Some(real) = GET_VALUE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegGetValueA` trampoline.
        get_value_impl(key, sub, |k, s| unsafe { real.call(k, s, value, flags, kind, data, len) }).0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_key_value_w(key: isize, sub: *const u16, value: *const u16, kind: u32, data: *const u8, len: u32) -> i32 {
        let Some(real) = SET_KEY_VALUE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegSetKeyValueW` trampoline.
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s, value, kind, data, len) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_key_value_a(key: isize, sub: *const u8, value: *const u8, kind: u32, data: *const u8, len: u32) -> i32 {
        let Some(real) = SET_KEY_VALUE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegSetKeyValueA` trampoline.
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s, value, kind, data, len) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_key_value_w(key: isize, sub: *const u16, value: *const u16) -> i32 {
        let Some(real) = DELETE_KEY_VALUE_W.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegDeleteKeyValueW` trampoline.
        subkey_write_impl(key, sub, true, |k, s| unsafe { real.call(k, s, value) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_key_value_a(key: isize, sub: *const u8, value: *const u8) -> i32 {
        let Some(real) = DELETE_KEY_VALUE_A.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards original arguments (with routed `k`/`s`) to the armed `RegDeleteKeyValueA` trampoline.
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
        // SAFETY: Forwards `key` to the armed `RegCloseKey` trampoline.
        unsafe { real.call(key) }
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::registry_prefix;

    #[test]
    fn registry_prefix_handles_zero_one_and_many_components() {
        assert_eq!(registry_prefix(""), "Software\\");
        assert_eq!(registry_prefix("\\\\\\"), "Software\\");
        assert_eq!(registry_prefix("Vendor"), "Software\\Vendor");
        assert_eq!(registry_prefix("\\Vendor\\"), "Software\\Vendor");
        assert_eq!(registry_prefix("Vendor\\App"), "Software\\Vendor\\App");
        assert_eq!(
            registry_prefix("Vendor\\App\\Sub\\Leaf"),
            "Software\\Vendor\\App"
        );
        assert_eq!(
            registry_prefix("\\Vendor\\\\App\\Sub"),
            "Software\\Vendor\\App"
        );
    }
}
