//! In-memory recovery when `HKCU\Software\Valve\Steam\ActiveProcess` is stale.
//!
//! Valve's `steam_api` loads `steamclient{,64}.dll` from the path recorded under
//! `HKCU\Software\Valve\Steam\ActiveProcess`. If an earlier process overwrote that key
//! with a client DLL from another folder and exited without restoring it, a Steam game
//! started afterwards loads that leftover DLL instead of the running Steam client's:
//! outbound network calls can be blocked or redirected, and Steam API calls can behave
//! inconsistently or crash on shutdown.
//!
//! When `steam_api` initializes and `ActiveProcess` names a dead process and a DLL
//! outside both the current game's directory tree and the running Steam client's folder,
//! PeerParty answers `RegQueryValueExW`/`RegQueryValueExA` for `ActiveProcess`'s `pid`,
//! `SteamClientDll` and `SteamClientDll64` in memory with the running Steam client's
//! values. The host registry is never modified, and when `ActiveProcess` is healthy or
//! Steam is not running, nothing is hooked.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::sys::detour::DetourSlot;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_SUCCESS, STILL_ACTIVE,
};
use windows_sys::Win32::Globalization::{CP_ACP, WideCharToMultiByte};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleW, GetProcAddress,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_SZ, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use crate::log;
use crate::sys::pe::Export;
use crate::sys::read;

const ACTIVE_PROCESS_SUBKEY: &str = "Software\\Valve\\Steam\\ActiveProcess";
const ACTIVE_PROCESS_SUFFIX: &str = "\\software\\valve\\steam\\activeprocess";

#[cfg(target_pointer_width = "64")]
const ARCH_VALUE: &str = "SteamClientDll64";
#[cfg(not(target_pointer_width = "64"))]
const ARCH_VALUE: &str = "SteamClientDll";

#[cfg(target_pointer_width = "64")]
const ARCH_DLL: &str = "steamclient64.dll";
#[cfg(not(target_pointer_width = "64"))]
const ARCH_DLL: &str = "steamclient.dll";

struct ActiveOverride {
    pid: u32,
    dll32_w: Vec<u16>,
    dll64_w: Vec<u16>,
    dll32_a: Vec<u8>,
    dll64_a: Vec<u8>,
}

type QueryValueExW =
    unsafe extern "system" fn(isize, *const u16, *const u32, *mut u32, *mut u8, *mut u32) -> i32;
type QueryValueExA =
    unsafe extern "system" fn(isize, *const u8, *const u32, *mut u32, *mut u8, *mut u32) -> i32;
type NtQueryKeyFn = unsafe extern "system" fn(isize, u32, *mut u8, u32, *mut u32) -> i32;

/// Consolidated detours and override config for Steam `ActiveProcess` registry repair.
///
/// Lock discipline: completely lock-free (`OnceLock` / `DetourSlot` slots initialized once) so registry
/// queries never contend on a mutex.
struct ActiveHooks {
    override_cfg: OnceLock<Option<ActiveOverride>>,
    query_w: DetourSlot<QueryValueExW>,
    query_a: DetourSlot<QueryValueExA>,
    nt_query_key: OnceLock<Option<NtQueryKeyFn>>,
}

impl ActiveHooks {
    const fn new() -> Self {
        Self {
            override_cfg: OnceLock::new(),
            query_w: DetourSlot::new(),
            query_a: DetourSlot::new(),
            nt_query_key: OnceLock::new(),
        }
    }
}

static HOOKS: ActiveHooks = ActiveHooks::new();

thread_local! {
    static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Checks once (before `steam_api` initializes) whether `ActiveProcess` points to a dead
/// process and a foreign folder's client DLL while Steam itself is running; if so, hooks
/// `RegQueryValueExW`/`A` in this process to answer with the running Steam client.
pub fn ensure() {
    if !crate::net::enabled() || crate::net::skip("steam") {
        return;
    }
    let _ = HOOKS.override_cfg.get_or_init(detect_and_arm);
}

fn detect_and_arm() -> Option<ActiveOverride> {
    let (stale_pid, stale_dll) = read_active_process()?;
    if stale_dll.is_empty() {
        return None;
    }
    if stale_pid != 0 && process_alive(stale_pid) {
        return None;
    }
    let stale_path = PathBuf::from(&stale_dll);
    if stale_path
        .parent()
        .is_some_and(|d| d.join("steam.exe").is_file())
    {
        return None;
    }
    let (steam_pid, steam_dir) = find_running_steam()?;
    let exe_path = std::env::current_exe().ok();
    let api_path = steam_api_path();
    if !is_stale_foreign_path(
        &stale_path,
        exe_path.as_deref(),
        api_path.as_deref(),
        &steam_dir,
    ) {
        return None;
    }
    let dll32 = steam_dir
        .join("steamclient.dll")
        .to_string_lossy()
        .into_owned();
    let dll64 = steam_dir
        .join("steamclient64.dll")
        .to_string_lossy()
        .into_owned();
    let real_arch = if cfg!(target_pointer_width = "64") {
        &dll64
    } else {
        &dll32
    };
    let ov = ActiveOverride {
        pid: steam_pid,
        dll32_w: wide_nul(&dll32),
        dll64_w: wide_nul(&dll64),
        dll32_a: ansi_nul(&dll32),
        dll64_a: ansi_nul(&dll64),
    };
    let n = arm_query_hooks();
    if n == 0 {
        log!(
            "steam: HKCU\\{ACTIVE_PROCESS_SUBKEY} points to a dead process (pid {stale_pid}) and {stale_dll}, but registry query hooks couldn't be installed"
        );
        return None;
    }
    log!(
        "steam: HKCU\\{ACTIVE_PROCESS_SUBKEY} points to a dead process (pid {stale_pid}) and another folder's {stale_dll}; answering this game in memory with the running Steam client (pid {steam_pid}, {real_arch})"
    );
    Some(ov)
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn ansi_nul(s: &str) -> Vec<u8> {
    let w: Vec<u16> = s.encode_utf16().collect();
    if w.is_empty() {
        return vec![0];
    }
    // SAFETY: `w` is a valid UTF-16 slice and `cchMultiByte == 0` queries the required buffer size.
    let n = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            0,
            w.as_ptr(),
            w.len() as i32,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if n <= 0 {
        return s.as_bytes().iter().copied().chain(Some(0)).collect();
    }
    let mut out = vec![0u8; n as usize + 1];
    // SAFETY: `out` has capacity `n + 1`, matching the size returned by the query call above.
    let written = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            0,
            w.as_ptr(),
            w.len() as i32,
            out.as_mut_ptr(),
            n,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if written <= 0 {
        return s.as_bytes().iter().copied().chain(Some(0)).collect();
    }
    out
}

fn read_active_process() -> Option<(u32, String)> {
    let sub = wide_nul(ACTIVE_PROCESS_SUBKEY);
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: `sub` is NUL-terminated UTF-16 and `h` is a valid local out-parameter.
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut h) } != 0
        || h.is_null()
    {
        return None;
    }
    let pid = read_reg_dword(h, "pid").unwrap_or(0);
    let dll = read_reg_string(h, ARCH_VALUE)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let other = if cfg!(target_pointer_width = "64") {
                "SteamClientDll"
            } else {
                "SteamClientDll64"
            };
            read_reg_string(h, other)
        })
        .unwrap_or_default();
    // SAFETY: `h` is a valid open registry handle returned by `RegOpenKeyExW`.
    unsafe { RegCloseKey(h) };
    Some((pid, dll))
}

fn read_reg_dword(h: HKEY, name: &str) -> Option<u32> {
    let w = wide_nul(name);
    let (mut kind, mut val, mut len) = (0u32, 0u32, 4u32);
    // SAFETY: `h` is open, `w` is NUL-terminated, and `val` has 4 bytes matching `len`.
    let rc = unsafe {
        RegQueryValueExW(
            h,
            w.as_ptr(),
            std::ptr::null(),
            &mut kind,
            (&mut val as *mut u32).cast(),
            &mut len,
        )
    };
    (rc == 0 && kind == REG_DWORD && len == 4).then_some(val)
}

fn read_reg_string(h: HKEY, name: &str) -> Option<String> {
    let w = wide_nul(name);
    let (mut kind, mut len) = (0u32, 0u32);
    // SAFETY: `h` is open, `w` is NUL-terminated, and a null data pointer queries the required size.
    if unsafe {
        RegQueryValueExW(
            h,
            w.as_ptr(),
            std::ptr::null(),
            &mut kind,
            std::ptr::null_mut(),
            &mut len,
        )
    } != 0
        || kind != REG_SZ
        || !(2..=4096).contains(&len)
    {
        return None;
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2)];
    // SAFETY: `buf` is allocated to at least `len` bytes.
    let rc = unsafe {
        RegQueryValueExW(
            h,
            w.as_ptr(),
            std::ptr::null(),
            &mut kind,
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(buf.get(..end).unwrap_or(&buf)))
}

fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: `OpenProcess` takes only integer parameters.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut code = 0u32;
    // SAFETY: `h` is a valid process handle and `code` is a valid stack-local `u32`.
    let alive = unsafe { GetExitCodeProcess(h, &mut code) != 0 } && code == STILL_ACTIVE as u32;
    // SAFETY: `h` is a valid handle returned by `OpenProcess`.
    unsafe { CloseHandle(h) };
    alive
}

fn find_running_steam() -> Option<(u32, PathBuf)> {
    // SAFETY: `CreateToolhelp32Snapshot` takes only integer parameters.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap as isize == -1 {
        return None;
    }
    // SAFETY: `PROCESSENTRY32W` is a plain C struct valid when zero-initialized.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut found = None;
    // SAFETY: `snap` is a valid snapshot handle and `entry.dwSize` is initialized.
    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let slice = entry.szExeFile.get(..end).unwrap_or(&entry.szExeFile);
            let is_steam = slice.len() == b"steam.exe".len()
                && slice
                    .iter()
                    .zip(b"steam.exe")
                    .all(|(&w, &b)| w < 128 && (w as u8).eq_ignore_ascii_case(&b));
            if is_steam
                && let Some(dir) = process_dir(entry.th32ProcessID)
                && dir.join(ARCH_DLL).is_file()
            {
                found = Some((entry.th32ProcessID, dir));
                break;
            }
            // SAFETY: `snap` is a valid snapshot handle and `entry` is initialized.
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    // SAFETY: `snap` is a valid handle returned by `CreateToolhelp32Snapshot`.
    unsafe { CloseHandle(snap) };
    found
}

fn process_dir(pid: u32) -> Option<PathBuf> {
    // SAFETY: `OpenProcess` takes only integer parameters.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `h` is a valid process handle and `buf`/`len` describe its writable buffer.
    let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 };
    // SAFETY: `h` is a valid handle returned by `OpenProcess`.
    unsafe { CloseHandle(h) };
    if !ok || len == 0 {
        return None;
    }
    let path = PathBuf::from(String::from_utf16_lossy(buf.get(..len as usize)?));
    path.parent().map(Path::to_path_buf)
}

fn steam_api_path() -> Option<PathBuf> {
    for dll in ["steam_api64.dll", "steam_api.dll"] {
        let w = wide_nul(dll);
        // SAFETY: `w` is a NUL-terminated UTF-16 module name.
        let m = unsafe { GetModuleHandleW(w.as_ptr()) };
        if !m.is_null() {
            let mut buf = [0u16; 1024];
            // SAFETY: `m` is a valid module handle and `buf` holds `buf.len()` `u16` elements.
            let len = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if len > 0 {
                let slice = buf.get(..len.min(buf.len())).unwrap_or(&buf);
                return Some(PathBuf::from(String::from_utf16_lossy(slice)));
            }
        }
    }
    None
}

fn norm_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let s = s.strip_prefix("\\\\?\\").unwrap_or(&s);
    s.trim_end_matches('\\').to_string()
}

fn same_or_nested(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    a.strip_prefix(b).is_some_and(|rest| rest.starts_with('\\'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('\\'))
}

/// Whether `stale_dll` lies outside both `steam_dir` and the current game's directory tree.
fn is_stale_foreign_path(
    stale_dll: &Path,
    exe_path: Option<&Path>,
    api_path: Option<&Path>,
    steam_dir: &Path,
) -> bool {
    let Some(stale_dir) = stale_dll.parent().map(norm_path).filter(|s| !s.is_empty()) else {
        return false;
    };
    let steam_norm = norm_path(steam_dir);
    if stale_dir == steam_norm {
        return false;
    }
    if let Some(dir) = exe_path.and_then(Path::parent).map(norm_path)
        && same_or_nested(&stale_dir, &dir)
    {
        return false;
    }
    if let Some(dir) = api_path.and_then(Path::parent).map(norm_path)
        && same_or_nested(&stale_dir, &dir)
    {
        return false;
    }
    true
}

fn exports_of(dll: &str) -> Vec<Export> {
    let w = wide_nul(dll);
    // SAFETY: `w` is a NUL-terminated UTF-16 module name.
    let base = unsafe { GetModuleHandleW(w.as_ptr()) };
    if base.is_null() {
        return Vec::new();
    }
    // SAFETY: `base` is a loaded module handle returned by `GetModuleHandleW`.
    unsafe { crate::sys::pe::exports(base.cast()) }
        .map(|t| t.code)
        .unwrap_or_default()
}

fn arm_query_hooks() -> usize {
    let kb = exports_of("kernelbase.dll");
    let adv = exports_of("advapi32.dll");
    let lists: &[&[Export]] = &[&kb, &adv];
    crate::sys::detour::batch(|| {
        arm_one(
            lists,
            "RegQueryValueExW",
            &HOOKS.query_w,
            detour_query_w as QueryValueExW,
        ) + arm_one(
            lists,
            "RegQueryValueExA",
            &HOOKS.query_a,
            detour_query_a as QueryValueExA,
        )
    })
}

fn arm_one<T>(lists: &[&[Export]], name: &str, slot: &DetourSlot<T>, detour: T) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if slot.is_armed() {
        return 0;
    }
    let Some(e) = lists.iter().flat_map(|l| l.iter()).find(|e| e.name == name) else {
        return 0;
    };
    // SAFETY: `e.addr` is the exported function address resolved from the PE export table.
    let target: T = unsafe { T::from_ptr(e.addr) };
    usize::from(
        slot.try_arm(target, detour, "steam-active", name, true)
            == crate::sys::detour::Armed::Hooked,
    )
}

fn nt_query_key() -> Option<NtQueryKeyFn> {
    *HOOKS.nt_query_key.get_or_init(|| {
        let w = wide_nul("ntdll.dll");
        // SAFETY: `w` is a NUL-terminated UTF-16 module name.
        let ntdll = unsafe { GetModuleHandleW(w.as_ptr()) };
        if ntdll.is_null() {
            return None;
        }
        // SAFETY: `ntdll` is a valid module handle and the symbol name is NUL-terminated.
        let f = unsafe { GetProcAddress(ntdll, c"NtQueryKey".as_ptr().cast()) }?;
        // SAFETY: `NtQueryKey` matches the `NtQueryKeyFn` system ABI signature.
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQueryKeyFn>(f)
        })
    })
}

fn is_active_process_key(nt_path: &str) -> bool {
    let trimmed = nt_path.trim_end_matches('\\').as_bytes();
    let suffix = ACTIVE_PROCESS_SUFFIX.as_bytes();
    trimmed
        .len()
        .checked_sub(suffix.len())
        .and_then(|start| trimmed.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

const KEY_NAME_INFORMATION: u32 = 3;
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;

fn parse_key_name_info(buf: &[u8]) -> Option<String> {
    let (len_bytes, rest) = buf.split_first_chunk::<4>()?;
    let name_bytes = u32::from_le_bytes(*len_bytes) as usize;
    let slice = rest.get(..name_bytes.min(rest.len()))?;
    if slice.is_empty() {
        return None;
    }
    let units: Vec<u16> = slice
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn query_key_name_with(mut query: impl FnMut(*mut u8, u32, &mut u32) -> i32) -> Option<String> {
    let mut stack = [0u8; 512];
    let mut ret_len = 0u32;
    let st = query(stack.as_mut_ptr(), stack.len() as u32, &mut ret_len);
    if st == 0 {
        return (ret_len >= 4)
            .then(|| parse_key_name_info(&stack))
            .flatten();
    }
    if !matches!(st, STATUS_BUFFER_OVERFLOW | STATUS_BUFFER_TOO_SMALL) || ret_len < 4 {
        return None;
    }
    let needed = (ret_len as usize).min(64 * 1024);
    let mut heap = vec![0u8; needed];
    let mut heap_ret = 0u32;
    let st2 = query(heap.as_mut_ptr(), heap.len() as u32, &mut heap_ret);
    if st2 != 0 || heap_ret < 4 {
        return None;
    }
    parse_key_name_info(&heap)
}

fn key_is_active_process(key: isize) -> bool {
    let Some(query) = nt_query_key() else {
        return false;
    };
    query_key_name_with(|ptr, cap, ret_len| {
        // SAFETY: `query` is `NtQueryKey`; `ptr` is valid for `cap` bytes and `ret_len` is writable.
        unsafe { query(key, KEY_NAME_INFORMATION, ptr, cap, ret_len) }
    })
    .is_some_and(|path| is_active_process_key(&path))
}

#[derive(Clone, Copy)]
enum Field {
    Pid,
    Dll32,
    Dll64,
}

fn field_of(name: &str) -> Option<Field> {
    if name.eq_ignore_ascii_case("pid") {
        Some(Field::Pid)
    } else if name.eq_ignore_ascii_case("SteamClientDll") {
        Some(Field::Dll32)
    } else if name.eq_ignore_ascii_case("SteamClientDll64") {
        Some(Field::Dll64)
    } else {
        None
    }
}

/// Writes `bytes` and `kind` following the `RegQueryValueEx` out-parameter contract.
///
/// # Safety
/// Non-null `lp_type` and `lpcb_data` must be writable `u32` pointers; if `lp_data` is
/// non-null it must be writable for at least `*lpcb_data` bytes.
unsafe fn write_reg_bytes(
    kind: u32,
    bytes: &[u8],
    lp_type: *mut u32,
    lp_data: *mut u8,
    lpcb_data: *mut u32,
) -> i32 {
    if !lp_type.is_null() {
        // SAFETY: Caller guarantees non-null `lp_type` is writable.
        unsafe { *lp_type = kind };
    }
    let need = bytes.len() as u32;
    if lp_data.is_null() {
        if !lpcb_data.is_null() {
            // SAFETY: Caller guarantees non-null `lpcb_data` is writable.
            unsafe { *lpcb_data = need };
        }
        return ERROR_SUCCESS as i32;
    }
    if lpcb_data.is_null() {
        return ERROR_INVALID_PARAMETER as i32;
    }
    // SAFETY: Non-null `lpcb_data` is readable and writable per caller contract.
    let cap = unsafe { *lpcb_data } as usize;
    // SAFETY: Non-null `lpcb_data` is writable per caller contract.
    unsafe { *lpcb_data = need };
    if cap < bytes.len() {
        return ERROR_MORE_DATA as i32;
    }
    // SAFETY: `cap >= bytes.len()`, so `lp_data` is writable for `bytes.len()` bytes and does not overlap `bytes`.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), lp_data, bytes.len()) };
    ERROR_SUCCESS as i32
}

struct BusyGuard;

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(false));
    }
}

fn active_process_override(
    key: isize,
    read_name: impl FnOnce() -> Option<String>,
) -> Option<(&'static ActiveOverride, Field)> {
    if BUSY.with(|b| b.get()) {
        return None;
    }
    let ov = HOOKS.override_cfg.get()?.as_ref()?;
    let field = field_of(&read_name()?)?;
    BUSY.with(|b| b.set(true));
    let _guard = BusyGuard;
    key_is_active_process(key).then_some((ov, field))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_query_w(key: isize, name: *const u16, reserved: *const u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        if !name.is_null()
            && let Some((ov, field)) = active_process_override(key, || read::wstr(name as usize))
        {
            return match field {
                // SAFETY: Out-pointers come directly from the caller's `RegQueryValueExW` invocation.
                Field::Pid => unsafe { write_reg_bytes(REG_DWORD, &ov.pid.to_le_bytes(), kind, data, len) },
                Field::Dll32 => {
                    // SAFETY: `ov.dll32_w` is a live `Vec<u16>`, so viewing its backing store as `len * 2` bytes is valid.
                    let bytes = unsafe { std::slice::from_raw_parts(ov.dll32_w.as_ptr().cast::<u8>(), ov.dll32_w.len() * 2) };
                    // SAFETY: Out-pointers come directly from the caller's `RegQueryValueExW` invocation.
                    unsafe { write_reg_bytes(REG_SZ, bytes, kind, data, len) }
                }
                Field::Dll64 => {
                    // SAFETY: `ov.dll64_w` is a live `Vec<u16>`, so viewing its backing store as `len * 2` bytes is valid.
                    let bytes = unsafe { std::slice::from_raw_parts(ov.dll64_w.as_ptr().cast::<u8>(), ov.dll64_w.len() * 2) };
                    // SAFETY: Out-pointers come directly from the caller's `RegQueryValueExW` invocation.
                    unsafe { write_reg_bytes(REG_SZ, bytes, kind, data, len) }
                }
            };
        }
        HOOKS
            .query_w
            // SAFETY: Forwards the caller's `RegQueryValueExW` arguments directly to the original function.
            .call_or(1, |detour| unsafe { detour.call(key, name, reserved, kind, data, len) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_query_a(key: isize, name: *const u8, reserved: *const u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        if !name.is_null()
            && let Some((ov, field)) = active_process_override(key, || read::cstr(name as usize))
        {
            return match field {
                // SAFETY: Out-pointers come directly from the caller's `RegQueryValueExA` invocation.
                Field::Pid => unsafe { write_reg_bytes(REG_DWORD, &ov.pid.to_le_bytes(), kind, data, len) },
                // SAFETY: Out-pointers come directly from the caller's `RegQueryValueExA` invocation.
                Field::Dll32 => unsafe { write_reg_bytes(REG_SZ, &ov.dll32_a, kind, data, len) },
                // SAFETY: Out-pointers come directly from the caller's `RegQueryValueExA` invocation.
                Field::Dll64 => unsafe { write_reg_bytes(REG_SZ, &ov.dll64_a, kind, data, len) },
            };
        }
        HOOKS
            .query_a
            // SAFETY: Forwards the caller's `RegQueryValueExA` arguments directly to the original function.
            .call_or(1, |detour| unsafe { detour.call(key, name, reserved, kind, data, len) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_path_detection_keeps_steam_and_same_game_paths() {
        let steam = Path::new(r"C:\Program Files (x86)\Steam");
        let exe = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\GameA\GameA.exe");
        let api = Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\GameA\GameA_Data\Plugins\x86_64\steam_api64.dll",
        );

        assert!(
            is_stale_foreign_path(
                Path::new(r"C:\Games\OtherGame\steamclient64.dll"),
                Some(exe),
                Some(api),
                steam
            ),
            "client DLL in another game's folder is foreign"
        );
        assert!(
            !is_stale_foreign_path(
                Path::new(r"C:\Program Files (x86)\Steam\steamclient64.dll"),
                Some(exe),
                Some(api),
                steam
            ),
            "Steam's own client DLL is never foreign"
        );
        assert!(
            !is_stale_foreign_path(
                Path::new(r"C:\Games\OtherGame\steamclient64.dll"),
                Some(Path::new(r"C:\Games\OtherGame\Bin\app.exe")),
                None,
                steam
            ),
            "client DLL in a parent directory of this game is not foreign"
        );
        assert!(
            !is_stale_foreign_path(
                Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\GameA\steamclient64.dll"),
                Some(exe),
                Some(api),
                steam
            ),
            "client DLL in this game's own directory is not foreign"
        );
    }

    #[test]
    fn active_process_key_suffix_matches_nt_paths() {
        assert!(is_active_process_key(
            r"\REGISTRY\USER\S-1-5-21-123\Software\Valve\Steam\ActiveProcess"
        ));
        assert!(is_active_process_key(
            r"\registry\user\s-1-5-21-123\software\valve\steam\activeprocess\"
        ));
        assert!(!is_active_process_key(
            r"\REGISTRY\USER\S-1-5-21-123\Software\Valve\Steam"
        ));
        assert!(!is_active_process_key(
            r"\REGISTRY\USER\S-1-5-21-123\Software\Other\ActiveProcess"
        ));
    }

    #[test]
    fn write_reg_bytes_follows_regqueryvalueex_contract() {
        let mut kind = 0u32;
        let mut len = 0u32;
        let bytes = 8200u32.to_le_bytes();
        // Size query (null buffer).
        assert_eq!(
            // SAFETY: Stack locals are writable and `lp_data` is null for a size query.
            unsafe {
                write_reg_bytes(REG_DWORD, &bytes, &mut kind, std::ptr::null_mut(), &mut len)
            },
            0
        );
        assert_eq!((kind, len), (REG_DWORD, 4));
        // Too-small buffer -> ERROR_MORE_DATA and updates required length.
        let mut small = [0u8; 2];
        len = 2;
        assert_eq!(
            // SAFETY: `small` is writable for `len = 2` bytes and out-pointers are valid locals.
            unsafe { write_reg_bytes(REG_DWORD, &bytes, &mut kind, small.as_mut_ptr(), &mut len) },
            ERROR_MORE_DATA as i32
        );
        assert_eq!(len, 4);
        // Exact-fit buffer -> ERROR_SUCCESS and copies bytes.
        let mut out = [0u8; 4];
        len = 4;
        assert_eq!(
            // SAFETY: `out` is writable for `len = 4` bytes and out-pointers are valid locals.
            unsafe { write_reg_bytes(REG_DWORD, &bytes, &mut kind, out.as_mut_ptr(), &mut len) },
            0
        );
        assert_eq!(u32::from_le_bytes(out), 8200);
        assert_eq!(len, 4);
    }

    #[test]
    fn query_key_name_retries_with_heap_buffer_on_overflow() {
        let prefix = "A".repeat(300);
        let full = format!(r"\REGISTRY\USER\{prefix}\Software\Valve\Steam\ActiveProcess");
        let utf16: Vec<u8> = full.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let total = 4 + utf16.len();
        let mut calls = 0usize;
        let got = query_key_name_with(|ptr, cap, ret_len| {
            calls += 1;
            *ret_len = total as u32;
            if (cap as usize) < total {
                return STATUS_BUFFER_TOO_SMALL;
            }
            let len_bytes = (utf16.len() as u32).to_le_bytes();
            // SAFETY: `ptr` is writable for `cap >= total` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(len_bytes.as_ptr(), ptr, 4);
                std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr.add(4), utf16.len());
            }
            0
        });
        assert_eq!(calls, 2);
        assert_eq!(got.as_deref(), Some(full.as_str()));
        assert!(got.as_deref().is_some_and(is_active_process_key));
    }

    #[test]
    fn is_active_process_key_matches_suffix_case_insensitively() {
        assert!(is_active_process_key(
            r"\REGISTRY\USER\S-1-5-21\Software\Valve\Steam\ActiveProcess"
        ));
        assert!(is_active_process_key(
            r"\registry\user\s-1\SOFTWARE\VALVE\STEAM\ACTIVEPROCESS\\\"
        ));
        assert!(is_active_process_key(ACTIVE_PROCESS_SUFFIX));
        assert!(!is_active_process_key(
            r"Software\Valve\Steam\ActiveProcess"
        ));
        assert!(!is_active_process_key(
            r"\REGISTRY\USER\S-1\Software\Valve\Steam\ActiveProcess2"
        ));
        assert!(!is_active_process_key(""));
        assert!(!is_active_process_key(r"\\\"));
    }
}
