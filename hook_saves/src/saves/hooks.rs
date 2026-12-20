//! kernelbase's file entry points (kernel32's forward there; one kernel32 has of its own
//! is hooked there): how .NET, Unity and native games open, probe, list, copy, move and
//! delete their saves. Each looks at the path for an id-keyed save to copy in first
//! (`touch`), and in a later player's copy sends it to the player's own folder
//! (vfs.rs `route`). Handle-based renames (`SetFileInformationByHandle`) get their
//! target sent the same way, so a save written to a temporary file and renamed onto the
//! real name stays the player's. In a split-screen copy, CreateFile also sends a game's
//! screen settings file (Unreal's, an engine's options.txt) to PeerParty's copy of
//! it (screen_ini.rs).
//!
//! They're only armed when needed (saves/mod.rs).

use std::sync::atomic::{AtomicBool, Ordering};

use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

use super::vfs::{self, Intent, Route};
use super::{BUSY, ansi, touch, touch_a};
use crate::log;
use crate::sys::pe::Export;
use crate::sys::read;

/// A path the game passed, as the call should get it: None to pass the game's own, else
/// the new path (NUL-terminated), or `Done` to answer the call without making it.
enum Own<T> {
    Same,
    To(Vec<T>),
    Done,
}

fn route_str(path: Option<String>, intent: Intent) -> Route {
    path.map_or(Route::Same, |p| vfs::route(&p, intent))
}

/// Encodes `p` as NUL-terminated ANSI (`CP_ACP`); when `reject_lossy` is true, returns
/// `None` if any character cannot be represented in the active code page.
fn encode_ansi(p: &str, reject_lossy: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Globalization::{
        CP_SYMBOL, CP_UTF7, CP_UTF8, GetACP, WideCharToMultiByte,
    };
    const CP_GB18030: u32 = 54936;
    let w: Vec<u16> = p.encode_utf16().collect();
    let acp = unsafe { GetACP() };
    let n = unsafe {
        WideCharToMultiByte(
            acp,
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
        return None;
    }
    let mut out = vec![0u8; n as usize + 1];
    let mut lossy = 0i32;
    // Windows rejects non-null `lpUsedDefaultChar` with ERROR_INVALID_PARAMETER for
    // UTF-7, UTF-8, symbol, and GB18030 code pages.
    let lossy_ptr = if reject_lossy && !matches!(acp, CP_UTF7 | CP_UTF8 | CP_SYMBOL | CP_GB18030) {
        &mut lossy as *mut i32
    } else {
        std::ptr::null_mut()
    };
    let written = unsafe {
        WideCharToMultiByte(
            acp,
            0,
            w.as_ptr(),
            w.len() as i32,
            out.as_mut_ptr(),
            n,
            std::ptr::null(),
            lossy_ptr,
        )
    };
    if written <= 0 || (reject_lossy && lossy != 0) {
        None
    } else {
        Some(out)
    }
}

/// Character-width abstraction for Win32 `W` (`u16`) and `A` (`u8`) file path detours.
trait PathChar: Copy + std::panic::RefUnwindSafe {
    fn own(name: *const Self, intent: Intent) -> Own<Self>;
    fn ini(name: *const Self, intent: Intent) -> Own<Self>;
    fn touch(name: *const Self);
    fn read_str(name: *const Self) -> Option<String>;
    fn refuse_open(name: *const Self) -> bool;
    fn opened(name: *const Self, handle: isize);
    fn check_listing(_name: *const Self) {}
}

impl PathChar for u16 {
    fn own(name: *const Self, intent: Intent) -> Own<Self> {
        if name.is_null() || !vfs::active() || BUSY.with(|b| b.get()) {
            return Own::Same;
        }
        BUSY.with(|b| b.set(true));
        let r = std::panic::catch_unwind(|| unsafe { vfs::route_w(name, intent) })
            .unwrap_or(Route::Same);
        BUSY.with(|b| b.set(false));
        match r {
            Route::Same => Own::Same,
            Route::To(p) => Own::To(p.encode_utf16().chain(Some(0)).collect()),
            Route::Done => Own::Done,
        }
    }

    fn ini(name: *const Self, intent: Intent) -> Own<Self> {
        if name.is_null()
            || !matches!(
                intent,
                Intent::Read | Intent::Write | Intent::WriteExisting | Intent::Create
            )
            || BUSY.with(|b| b.get())
            || crate::window::virtual_size().is_none()
            || !super::screen_ini::active(intent)
        {
            return Own::Same;
        }
        BUSY.with(|b| b.set(true));
        let r = std::panic::catch_unwind(|| {
            if !unsafe { might_be_screen_ini_w(name) } {
                return None;
            }
            read::wstr(name as usize).and_then(|p| super::screen_ini::route(&p, intent))
        })
        .unwrap_or(None);
        BUSY.with(|b| b.set(false));
        r.map_or(Own::Same, |p| {
            Own::To(p.encode_utf16().chain(Some(0)).collect())
        })
    }

    fn touch(name: *const Self) {
        touch(name);
    }

    fn read_str(name: *const Self) -> Option<String> {
        read::wstr(name as usize)
    }

    fn refuse_open(name: *const Self) -> bool {
        unsafe { crate::input::refuse_open_w(name) }
    }

    fn opened(name: *const Self, handle: isize) {
        unsafe { crate::input::opened_w(name, handle) };
    }

    fn check_listing(name: *const Self) {
        if vfs::state().is_some_and(|s| s.slot != 0)
            && let Some(p) = read::wstr(name as usize)
        {
            in_game_dir_listing(&p);
        }
    }
}

impl PathChar for u8 {
    fn own(name: *const Self, intent: Intent) -> Own<Self> {
        if name.is_null() || !vfs::active() || BUSY.with(|b| b.get()) {
            return Own::Same;
        }
        BUSY.with(|b| b.set(true));
        let r = std::panic::catch_unwind(|| route_str(ansi(name), intent)).unwrap_or(Route::Same);
        BUSY.with(|b| b.set(false));
        match r {
            Route::Same => Own::Same,
            Route::Done => Own::Done,
            Route::To(p) => encode_ansi(&p, false).map_or(Own::Same, Own::To),
        }
    }

    fn ini(name: *const Self, intent: Intent) -> Own<Self> {
        if name.is_null()
            || !matches!(
                intent,
                Intent::Read | Intent::Write | Intent::WriteExisting | Intent::Create
            )
            || BUSY.with(|b| b.get())
            || crate::window::virtual_size().is_none()
            || !super::screen_ini::active(intent)
        {
            return Own::Same;
        }
        BUSY.with(|b| b.set(true));
        let r = std::panic::catch_unwind(|| {
            ansi(name).and_then(|p| super::screen_ini::route(&p, intent))
        })
        .unwrap_or(None);
        BUSY.with(|b| b.set(false));
        r.and_then(|p| encode_ansi(&p, true))
            .map_or(Own::Same, Own::To)
    }

    fn touch(name: *const Self) {
        touch_a(name);
    }

    fn read_str(name: *const Self) -> Option<String> {
        ansi(name)
    }

    fn refuse_open(name: *const Self) -> bool {
        unsafe { crate::input::refuse_open_a(name) }
    }

    fn opened(name: *const Self, handle: isize) {
        unsafe { crate::input::opened_a(name, handle) };
    }
}

/// Fast UTF-16 extension pre-filter for `ini`: rejects binary assets (`.pak`, `.uasset`,
/// `.dds`, `.dll`, etc.) without allocating a UTF-8 `String`.
/// Returns `true` for extensionless files, paths longer than 512 code units, or any
/// extension in `screen_learn::TEXT_EXTS`.
unsafe fn might_be_screen_ini_w(name: *const u16) -> bool {
    // Reject null and Windows null-guard low pointers without a kernel VirtualQuery.
    if (name as usize) < 0x10000 {
        return false;
    }
    let Some(end) = crate::sys::win::readable_end(name as usize) else {
        return false;
    };
    let max_units = ((end - name as usize) / 2).min(512);
    let mut len = 0usize;
    let mut last_sep: Option<usize> = None;
    let mut last_dot: Option<usize> = None;
    while len < max_units {
        let ch = unsafe { name.add(len).read_unaligned() };
        if ch == 0 {
            break;
        }
        if ch == b'\\' as u16 || ch == b'/' as u16 {
            last_sep = Some(len);
            last_dot = None;
        } else if ch == b'.' as u16 {
            last_dot = Some(len);
        }
        len += 1;
    }
    if len == 512 {
        return true;
    }
    if len == max_units {
        return false;
    }
    let name_start = last_sep.map_or(0, |i| i + 1);
    if name_start >= len {
        return false;
    }
    let Some(dot) = last_dot else {
        return true;
    };
    let ext_len = len - (dot + 1);
    if ext_len == 0 || ext_len > 16 {
        return false;
    }
    let mut ext = [0u8; 16];
    for (i, slot) in ext[..ext_len].iter_mut().enumerate() {
        let ch = unsafe { name.add(dot + 1 + i).read_unaligned() };
        if ch > 0x7f {
            return false;
        }
        *slot = (ch as u8).to_ascii_lowercase();
    }
    super::screen_learn::TEXT_EXTS
        .iter()
        .any(|e| e.as_bytes() == &ext[..ext_len])
}

/// A move's source the call moved away (vfs.rs `gone`).
fn gone_path<C: PathChar>(name: *const C) {
    if name.is_null() || !vfs::active() || BUSY.with(|b| b.get()) {
        return;
    }
    BUSY.with(|b| b.set(true));
    let _ = std::panic::catch_unwind(|| C::read_str(name).map(|p| vfs::gone(&p)));
    BUSY.with(|b| b.set(false));
}

/// Official-mode Demonware cache snapshot: when the game writes or renames a file into
/// its `LPC\` folder against official servers, copy finalized files into PeerParty's
/// local publisher-file cache. Zero cost when Demonware isn't in `official` mode.
fn harvest_path<C: PathChar>(name: *const C, finalized: bool) {
    if name.is_null() || !crate::demonware::storage::harvest_wanted() || BUSY.with(|b| b.get()) {
        return;
    }
    BUSY.with(|b| b.set(true));
    let _ = std::panic::catch_unwind(|| {
        if let Some(p) = C::read_str(name) {
            crate::demonware::storage::note_lpc_write(&p, finalized);
        }
    });
    BUSY.with(|b| b.set(false));
}

/// Rebinds `$name` to the routed path, kept alive in `$keep`; `Done` returns `$done`.
macro_rules! own {
    ($f:expr, $name:ident, $intent:expr, $keep:ident, $done:expr) => {
        let $keep = ($f)($name, $intent);
        let $name = match &$keep {
            Own::Same => $name,
            Own::To(v) => v.as_ptr(),
            Own::Done => return $done,
        };
    };
}

/// Whether CreateFile's access and disposition write, make or only read.
pub fn open_intent(access: u32, disposition: u32, flags: u32) -> Intent {
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    const WRITES: u32 = 0x2 | 0x4 | 0x10 | 0x100 | 0x1_0000 | 0x4_0000 | 0x8_0000; // data, append, EA, attributes, delete, DAC, owner
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    match disposition {
        // CREATE_ALWAYS (2) unconditionally replaces the file; CREATE_NEW (1) and
        // OPEN_ALWAYS (4) can create a missing file; TRUNCATE_EXISTING (5) and
        // OPEN_EXISTING (3) with write access only modify an existing file.
        2 => Intent::Create,
        1 | 4 => Intent::Write,
        5 => Intent::WriteExisting,
        _ if access & (GENERIC_WRITE | GENERIC_ALL | MAXIMUM_ALLOWED | WRITES) != 0
            || flags & DELETE_ON_CLOSE != 0 =>
        {
            Intent::WriteExisting
        }
        _ => Intent::Read,
    }
}

const TRUE: i32 = 1;
/// `MOVEFILE_COPY_ALLOWED`: a player's own folder may be on another drive than the path
/// the game named.
const COPY_ALLOWED: u32 = 0x2;
/// `MOVEFILE_DELAY_UNTIL_REBOOT`: mutually exclusive with `MOVEFILE_COPY_ALLOWED`
/// (Windows fails `MoveFileEx` with `ERROR_INVALID_PARAMETER` if both are set).
const DELAY_UNTIL_REBOOT: u32 = 0x4;

/// Adds `MOVEFILE_COPY_ALLOWED` when a move was redirected across volumes, unless
/// `MOVEFILE_DELAY_UNTIL_REBOOT` is requested.
fn move_flags(flags: u32, redirected: bool) -> u32 {
    if redirected && flags & DELAY_UNTIL_REBOOT == 0 {
        flags | COPY_ALLOWED
    } else {
        flags
    }
}

type CreateFileW = unsafe extern "system" fn(*const u16, u32, u32, usize, u32, u32, isize) -> isize;
type CreateFileA = unsafe extern "system" fn(*const u8, u32, u32, usize, u32, u32, isize) -> isize;
type CreateFile2 = unsafe extern "system" fn(*const u16, u32, u32, u32, usize) -> isize;
type GetFileAttributesW = unsafe extern "system" fn(*const u16) -> u32;
type GetFileAttributesA = unsafe extern "system" fn(*const u8) -> u32;
type GetFileAttributesExW = unsafe extern "system" fn(*const u16, i32, usize) -> i32;
type GetFileAttributesExA = unsafe extern "system" fn(*const u8, i32, usize) -> i32;
type FindFirstFileExW = unsafe extern "system" fn(*const u16, i32, usize, i32, usize, u32) -> isize;
type FindFirstFileExA = unsafe extern "system" fn(*const u8, i32, usize, i32, usize, u32) -> isize;
type FindFirstFileW = unsafe extern "system" fn(*const u16, usize) -> isize;
type FindFirstFileA = unsafe extern "system" fn(*const u8, usize) -> isize;
type CreateDirectoryW = unsafe extern "system" fn(*const u16, usize) -> i32;
type CreateDirectoryA = unsafe extern "system" fn(*const u8, usize) -> i32;
type CreateDirectoryExW = unsafe extern "system" fn(*const u16, *const u16, usize) -> i32;
type CreateDirectoryExA = unsafe extern "system" fn(*const u8, *const u8, usize) -> i32;
type OnePathW = unsafe extern "system" fn(*const u16) -> i32;
type OnePathA = unsafe extern "system" fn(*const u8) -> i32;
type SetAttrsW = unsafe extern "system" fn(*const u16, u32) -> i32;
type SetAttrsA = unsafe extern "system" fn(*const u8, u32) -> i32;
type MoveW = unsafe extern "system" fn(*const u16, *const u16) -> i32;
type MoveA = unsafe extern "system" fn(*const u8, *const u8) -> i32;
type MoveExW = unsafe extern "system" fn(*const u16, *const u16, u32) -> i32;
type MoveExA = unsafe extern "system" fn(*const u8, *const u8, u32) -> i32;
type MoveProgressW = unsafe extern "system" fn(*const u16, *const u16, usize, usize, u32) -> i32;
type MoveProgressA = unsafe extern "system" fn(*const u8, *const u8, usize, usize, u32) -> i32;
type ReplaceW =
    unsafe extern "system" fn(*const u16, *const u16, *const u16, u32, usize, usize) -> i32;
type ReplaceA =
    unsafe extern "system" fn(*const u8, *const u8, *const u8, u32, usize, usize) -> i32;
type CopyW = unsafe extern "system" fn(*const u16, *const u16, i32) -> i32;
type CopyA = unsafe extern "system" fn(*const u8, *const u8, i32) -> i32;
type CopyExW = unsafe extern "system" fn(*const u16, *const u16, usize, usize, usize, u32) -> i32;
type CopyExA = unsafe extern "system" fn(*const u8, *const u8, usize, usize, usize, u32) -> i32;
type Copy2 = unsafe extern "system" fn(*const u16, *const u16, usize) -> i32;
type HardLinkW = unsafe extern "system" fn(*const u16, *const u16, usize) -> i32;
type HardLinkA = unsafe extern "system" fn(*const u8, *const u8, usize) -> i32;
type SetInfo = unsafe extern "system" fn(isize, i32, *mut u8, u32) -> i32;
type ProfileStringW =
    unsafe extern "system" fn(*const u16, *const u16, *const u16, *mut u16, u32, *const u16) -> u32;
type ProfileStringA =
    unsafe extern "system" fn(*const u8, *const u8, *const u8, *mut u8, u32, *const u8) -> u32;
type ProfileIntW = unsafe extern "system" fn(*const u16, *const u16, i32, *const u16) -> u32;
type ProfileIntA = unsafe extern "system" fn(*const u8, *const u8, i32, *const u8) -> u32;
type WriteProfileW =
    unsafe extern "system" fn(*const u16, *const u16, *const u16, *const u16) -> i32;
type WriteProfileA = unsafe extern "system" fn(*const u8, *const u8, *const u8, *const u8) -> i32;
type ProfileSectionW = unsafe extern "system" fn(*const u16, *mut u16, u32, *const u16) -> u32;
type ProfileSectionA = unsafe extern "system" fn(*const u8, *mut u8, u32, *const u8) -> u32;

macro_rules! detours {
    ($($name:ident : $ty:ty;)*) => {
        $(static $name: DetourSlot<$ty> = DetourSlot::new();)*
    };
}

detours! {
    CREATE_FILE: CreateFileW;
    CREATE_FILE_A: CreateFileA;
    CREATE_FILE2: CreateFile2;
    ATTRS: GetFileAttributesW;
    ATTRS_A: GetFileAttributesA;
    ATTRS_EX: GetFileAttributesExW;
    ATTRS_EX_A: GetFileAttributesExA;
    FIND: FindFirstFileExW;
    FIND_A: FindFirstFileExA;
    FIND_PLAIN: FindFirstFileW;
    FIND_PLAIN_A: FindFirstFileA;
    MKDIR: CreateDirectoryW;
    MKDIR_A: CreateDirectoryA;
    MKDIR_EX: CreateDirectoryExW;
    MKDIR_EX_A: CreateDirectoryExA;
    DELETE: OnePathW;
    DELETE_A: OnePathA;
    RMDIR: OnePathW;
    RMDIR_A: OnePathA;
    SET_ATTRS: SetAttrsW;
    SET_ATTRS_A: SetAttrsA;
    MOVE: MoveW;
    MOVE_A: MoveA;
    MOVE_EX: MoveExW;
    MOVE_EX_A: MoveExA;
    MOVE_PROGRESS: MoveProgressW;
    MOVE_PROGRESS_A: MoveProgressA;
    REPLACE: ReplaceW;
    REPLACE_A: ReplaceA;
    COPY: CopyW;
    COPY_A: CopyA;
    COPY_EX: CopyExW;
    COPY_EX_A: CopyExA;
    COPY2: Copy2;
    HARD_LINK: HardLinkW;
    HARD_LINK_A: HardLinkA;
    SET_INFO: SetInfo;
    PROFILE_STR: ProfileStringW;
    PROFILE_STR_A: ProfileStringA;
    PROFILE_INT: ProfileIntW;
    PROFILE_INT_A: ProfileIntA;
    WRITE_PROFILE: WriteProfileW;
    WRITE_PROFILE_A: WriteProfileA;
    PROFILE_SECTION: ProfileSectionW;
    PROFILE_SECTION_A: ProfileSectionA;
}

static ARMED: AtomicBool = AtomicBool::new(false);

/// Hooks `name` from kernelbase's exports, else kernel32's own (an export kernel32
/// forwards to kernelbase is kernelbase's).
fn arm<T>(kb: &[Export], k32: &[Export], name: &str, slot: &DetourSlot<T>, detour: T) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if slot.is_armed() {
        return 0;
    }
    let Some(e) = kb.iter().chain(k32).find(|e| e.name == name) else {
        return 0;
    };
    // `arm_now` hooks these while the game runs (its threads may be in them): the
    // others are paused while each prologue is written (not at the hook's own start,
    // before the game has threads: `sys::hook::frozen`).
    let target: T = unsafe { T::from_ptr(e.addr) };
    usize::from(
        slot.try_arm(target, detour, "saves", name, true) == crate::sys::detour::Armed::Hooked,
    )
}

/// kernel32's exports (its own code, forwarders left out by `pe::exports`).
fn kernel32_exports() -> Vec<Export> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let name: Vec<u16> = "kernel32.dll".encode_utf16().chain(Some(0)).collect();
    let base = unsafe { GetModuleHandleW(name.as_ptr()) };
    if base.is_null() {
        return Vec::new();
    }
    unsafe { crate::sys::pe::exports(base.cast()) }
        .map(|t| t.code)
        .unwrap_or_default()
}

/// Arms the file hooks (once).
pub fn attach_kernelbase(kb: &[Export]) -> usize {
    if ARMED.swap(true, Ordering::SeqCst) {
        return 0;
    }
    let k32 = kernel32_exports();
    let k = &k32[..];
    arm(kb, k, "CreateFileW", &CREATE_FILE, detour_create_file as CreateFileW)
        + arm(kb, k, "CreateFileA", &CREATE_FILE_A, detour_create_file_a as CreateFileA)
        + arm(kb, k, "CreateFile2", &CREATE_FILE2, detour_create_file2 as CreateFile2)
        + arm(kb, k, "GetFileAttributesW", &ATTRS, detour_attrs as GetFileAttributesW)
        + arm(kb, k, "GetFileAttributesA", &ATTRS_A, detour_attrs_a as GetFileAttributesA)
        + arm(kb, k, "GetFileAttributesExW", &ATTRS_EX, detour_attrs_ex as GetFileAttributesExW)
        + arm(kb, k, "GetFileAttributesExA", &ATTRS_EX_A, detour_attrs_ex_a as GetFileAttributesExA)
        + arm(kb, k, "FindFirstFileExW", &FIND, detour_find as FindFirstFileExW)
        + arm(kb, k, "FindFirstFileExA", &FIND_A, detour_find_a as FindFirstFileExA)
        // kernelbase's FindFirstFileW doesn't go through its FindFirstFileExW.
        + arm(kb, k, "FindFirstFileW", &FIND_PLAIN, detour_find_plain as FindFirstFileW)
        + arm(kb, k, "FindFirstFileA", &FIND_PLAIN_A, detour_find_plain_a as FindFirstFileA)
        + arm(kb, k, "CreateDirectoryW", &MKDIR, detour_mkdir as CreateDirectoryW)
        + arm(kb, k, "CreateDirectoryA", &MKDIR_A, detour_mkdir_a as CreateDirectoryA)
        + arm(kb, k, "CreateDirectoryExW", &MKDIR_EX, detour_mkdir_ex as CreateDirectoryExW)
        + arm(kb, k, "CreateDirectoryExA", &MKDIR_EX_A, detour_mkdir_ex_a as CreateDirectoryExA)
        + arm(kb, k, "DeleteFileW", &DELETE, detour_delete as OnePathW)
        + arm(kb, k, "DeleteFileA", &DELETE_A, detour_delete_a as OnePathA)
        + arm(kb, k, "RemoveDirectoryW", &RMDIR, detour_rmdir as OnePathW)
        + arm(kb, k, "RemoveDirectoryA", &RMDIR_A, detour_rmdir_a as OnePathA)
        + arm(kb, k, "SetFileAttributesW", &SET_ATTRS, detour_set_attrs as SetAttrsW)
        + arm(kb, k, "SetFileAttributesA", &SET_ATTRS_A, detour_set_attrs_a as SetAttrsA)
        + arm(kb, k, "MoveFileW", &MOVE, detour_move as MoveW)
        + arm(kb, k, "MoveFileA", &MOVE_A, detour_move_a as MoveA)
        + arm(kb, k, "MoveFileExW", &MOVE_EX, detour_move_ex as MoveExW)
        + arm(kb, k, "MoveFileExA", &MOVE_EX_A, detour_move_ex_a as MoveExA)
        + arm(kb, k, "MoveFileWithProgressW", &MOVE_PROGRESS, detour_move_progress as MoveProgressW)
        + arm(kb, k, "MoveFileWithProgressA", &MOVE_PROGRESS_A, detour_move_progress_a as MoveProgressA)
        + arm(kb, k, "ReplaceFileW", &REPLACE, detour_replace as ReplaceW)
        + arm(kb, k, "ReplaceFileA", &REPLACE_A, detour_replace_a as ReplaceA)
        + arm(kb, k, "CopyFileW", &COPY, detour_copy as CopyW)
        + arm(kb, k, "CopyFileA", &COPY_A, detour_copy_a as CopyA)
        + arm(kb, k, "CopyFileExW", &COPY_EX, detour_copy_ex as CopyExW)
        + arm(kb, k, "CopyFileExA", &COPY_EX_A, detour_copy_ex_a as CopyExA)
        + arm(kb, k, "CopyFile2", &COPY2, detour_copy2 as Copy2)
        + arm(kb, k, "CreateHardLinkW", &HARD_LINK, detour_hard_link as HardLinkW)
        + arm(kb, k, "CreateHardLinkA", &HARD_LINK_A, detour_hard_link_a as HardLinkA)
        + arm(kb, k, "SetFileInformationByHandle", &SET_INFO, detour_set_info as SetInfo)
        + arm(kb, k, "GetPrivateProfileStringW", &PROFILE_STR, detour_profile_str as ProfileStringW)
        + arm(kb, k, "GetPrivateProfileStringA", &PROFILE_STR_A, detour_profile_str_a as ProfileStringA)
        + arm(kb, k, "GetPrivateProfileIntW", &PROFILE_INT, detour_profile_int as ProfileIntW)
        + arm(kb, k, "GetPrivateProfileIntA", &PROFILE_INT_A, detour_profile_int_a as ProfileIntA)
        + arm(kb, k, "WritePrivateProfileStringW", &WRITE_PROFILE, detour_write_profile as WriteProfileW)
        + arm(kb, k, "WritePrivateProfileStringA", &WRITE_PROFILE_A, detour_write_profile_a as WriteProfileA)
        + arm(kb, k, "GetPrivateProfileSectionW", &PROFILE_SECTION, detour_profile_section as ProfileSectionW)
        + arm(kb, k, "GetPrivateProfileSectionA", &PROFILE_SECTION_A, detour_profile_section_a as ProfileSectionA)
}

/// Whether the hooks are in.
pub fn armed() -> bool {
    ARMED.load(Ordering::SeqCst)
}

/// A split-screen copy can't open another player's game controller (input/device.rs).
fn not_there() -> isize {
    unsafe {
        windows_sys::Win32::Foundation::SetLastError(
            windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND,
        )
    };
    -1
}

/// A call answered done without making it (`Route::Done`).
fn done() -> i32 {
    unsafe { windows_sys::Win32::Foundation::SetLastError(0) };
    TRUE
}

/// A call answered with failure without making it: sets `LastError` so callers never see a
/// stale error code from a previous API call.
fn fail<R>(err: u32, ret: R) -> R {
    unsafe { windows_sys::Win32::Foundation::SetLastError(err) };
    ret
}

/// Missing trampoline fallback for handle-returning detours (`INVALID_HANDLE_VALUE`).
fn missing_trampoline_handle() -> isize {
    fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, -1)
}

fn create_file_impl<C: PathChar>(
    name: *const C,
    intent: Intent,
    call: impl FnOnce(*const C) -> isize,
) -> isize {
    if C::refuse_open(name) {
        return not_there();
    }
    C::touch(name);
    let asked = name;
    own!(C::own, name, intent, keep, not_there());
    own!(C::ini, name, intent, keep_ini, not_there());
    let h = call(name);
    {
        let _err = LastErrorGuard::new();
        if h != -1 && intent != Intent::Read {
            harvest_path(asked, false);
        }
        C::opened(asked, h);
    }
    h
}

fn find_impl<C: PathChar>(name: *const C, call: impl FnOnce(*const C) -> isize) -> isize {
    C::touch(name);
    let asked = name;
    own!(C::own, name, Intent::Read, keep, not_there());
    if matches!(keep, Own::Same) {
        C::check_listing(asked);
    }
    call(name)
}

fn one_path_impl<C: PathChar, R>(
    name: *const C,
    touch_first: bool,
    intent: Intent,
    on_done: impl FnOnce() -> R,
    call: impl FnOnce(*const C) -> R,
) -> R {
    if touch_first {
        C::touch(name);
    }
    own!(C::own, name, intent, keep, on_done());
    call(name)
}

fn two_path_impl<C: PathChar, R>(
    first: *const C,
    second: *const C,
    touch_path: Option<*const C>,
    first_intent: Intent,
    second_intent: Intent,
    on_done: impl FnOnce() -> R,
    call: impl FnOnce(*const C, *const C) -> R,
) -> R {
    if let Some(p) = touch_path {
        C::touch(p);
    }
    own!(C::own, first, first_intent, keep_1, on_done());
    own!(C::own, second, second_intent, keep_2, on_done());
    call(first, second)
}

fn move_impl<C: PathChar>(
    from: *const C,
    to: *const C,
    call: impl FnOnce(*const C, *const C, bool) -> i32,
) -> i32 {
    let asked = from;
    let to_asked = to;
    own!(C::own, from, Intent::MoveFrom, keep_f, done());
    own!(C::own, to, Intent::Create, keep_t, done());
    let ok = call(from, to, moved(&keep_f, &keep_t));
    if ok != 0 {
        let _err = LastErrorGuard::new();
        gone_path(asked);
        harvest_path(to_asked, true);
    }
    ok
}

fn replace_impl<C: PathChar>(
    replaced: *const C,
    replacement: *const C,
    backup: *const C,
    call: impl FnOnce(*const C, *const C, *const C) -> i32,
) -> i32 {
    let asked = replacement;
    let to_asked = replaced;
    let denied = || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0);
    own!(C::own, replaced, Intent::WriteExisting, keep_r, denied());
    own!(C::own, replacement, Intent::MoveFrom, keep_n, denied());
    own!(C::own, backup, Intent::Create, keep_b, denied());
    let ok = call(replaced, replacement, backup);
    if ok != 0 {
        let _err = LastErrorGuard::new();
        gone_path(asked);
        harvest_path(to_asked, true);
    }
    ok
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_file(name: *const u16, access: u32, share: u32, sa: usize, disposition: u32, flags: u32, template: isize) -> isize = -1; {
        let Some(real) = CREATE_FILE.get() else {
            return missing_trampoline_handle();
        };
        create_file_impl(name, open_intent(access, disposition, flags), |n| unsafe {
            real.call(n, access, share, sa, disposition, flags, template)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_file_a(name: *const u8, access: u32, share: u32, sa: usize, disposition: u32, flags: u32, template: isize) -> isize = -1; {
        let Some(real) = CREATE_FILE_A.get() else {
            return missing_trampoline_handle();
        };
        create_file_impl(name, open_intent(access, disposition, flags), |n| unsafe {
            real.call(n, access, share, sa, disposition, flags, template)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_file2(name: *const u16, access: u32, share: u32, disposition: u32, params: usize) -> isize = -1; {
        let Some(real) = CREATE_FILE2.get() else {
            return missing_trampoline_handle();
        };
        // CREATEFILE2_EXTENDED_PARAMETERS: dwSize, dwFileAttributes, dwFileFlags.
        let flags = if params != 0 && crate::sys::win::readable(params, 12) { unsafe { *((params + 8) as *const u32) } } else { 0 };
        create_file_impl(name, open_intent(access, disposition, flags), |n| unsafe {
            real.call(n, access, share, disposition, params)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_attrs(name: *const u16) -> u32 {
        let Some(real) = ATTRS.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, u32::MAX);
        };
        one_path_impl(name, true, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND, u32::MAX), |n| unsafe { real.call(n) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_attrs_a(name: *const u8) -> u32 {
        let Some(real) = ATTRS_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, u32::MAX);
        };
        one_path_impl(name, true, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND, u32::MAX), |n| unsafe { real.call(n) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_attrs_ex(name: *const u16, level: i32, info: usize) -> i32 {
        let Some(real) = ATTRS_EX.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        one_path_impl(name, true, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND, 0), |n| unsafe { real.call(n, level, info) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_attrs_ex_a(name: *const u8, level: i32, info: usize) -> i32 {
        let Some(real) = ATTRS_EX_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        one_path_impl(name, true, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND, 0), |n| unsafe { real.call(n, level, info) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find(name: *const u16, level: i32, data: usize, op: i32, filter: usize, flags: u32) -> isize = -1; {
        let Some(real) = FIND.get() else {
            return missing_trampoline_handle();
        };
        find_impl(name, |n| unsafe { real.call(n, level, data, op, filter, flags) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_a(name: *const u8, level: i32, data: usize, op: i32, filter: usize, flags: u32) -> isize = -1; {
        let Some(real) = FIND_A.get() else {
            return missing_trampoline_handle();
        };
        find_impl(name, |n| unsafe { real.call(n, level, data, op, filter, flags) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_plain(name: *const u16, data: usize) -> isize = -1; {
        let Some(real) = FIND_PLAIN.get() else {
            return missing_trampoline_handle();
        };
        find_impl(name, |n| unsafe { real.call(n, data) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_plain_a(name: *const u8, data: usize) -> isize = -1; {
        let Some(real) = FIND_PLAIN_A.get() else {
            return missing_trampoline_handle();
        };
        find_impl(name, |n| unsafe { real.call(n, data) })
    }
}

/// A later player lists a folder in the game's folder: its own files there aren't in it.
fn in_game_dir_listing(pattern: &str) {
    let Some(st) = vfs::state() else { return };
    if BUSY.with(|b| b.get()) {
        return;
    }
    BUSY.with(|b| b.set(true));
    let _ = std::panic::catch_unwind(|| {
        if let Some(full) = vfs::full_path(pattern)
            && matches!(
                st.compiled.classify_cow(&full),
                Some((peerparty_protocol::saves::Zone::GameDir, _))
            )
        {
            vfs::listing_gap(&full);
        }
    });
    BUSY.with(|b| b.set(false));
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mkdir(name: *const u16, sa: usize) -> i32 {
        let Some(real) = MKDIR.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        one_path_impl(name, true, Intent::Mkdir, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |n| unsafe { real.call(n, sa) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mkdir_a(name: *const u8, sa: usize) -> i32 {
        let Some(real) = MKDIR_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        one_path_impl(name, true, Intent::Mkdir, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |n| unsafe { real.call(n, sa) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mkdir_ex(template: *const u16, name: *const u16, sa: usize) -> i32 {
        let Some(real) = MKDIR_EX.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(template, name, Some(name), Intent::Read, Intent::Mkdir, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |t, n| unsafe {
            real.call(t, n, sa)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mkdir_ex_a(template: *const u8, name: *const u8, sa: usize) -> i32 {
        let Some(real) = MKDIR_EX_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(template, name, Some(name), Intent::Read, Intent::Mkdir, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |t, n| unsafe {
            real.call(t, n, sa)
        })
    }
}

// Calls that only change files: the player's own path (no `touch`: that copies an
// id-keyed save in before the game reads it).

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_delete(name: *const u16) -> i32 {
        let Some(real) = DELETE.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::Delete, done, |n| unsafe { real.call(n) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_delete_a(name: *const u8) -> i32 {
        let Some(real) = DELETE_A.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::Delete, done, |n| unsafe { real.call(n) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_rmdir(name: *const u16) -> i32 {
        let Some(real) = RMDIR.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::RemoveDir, done, |n| unsafe { real.call(n) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_rmdir_a(name: *const u8) -> i32 {
        let Some(real) = RMDIR_A.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::RemoveDir, done, |n| unsafe { real.call(n) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_set_attrs(name: *const u16, attrs: u32) -> i32 {
        let Some(real) = SET_ATTRS.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::WriteExisting, done, |n| unsafe { real.call(n, attrs) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_set_attrs_a(name: *const u8, attrs: u32) -> i32 {
        let Some(real) = SET_ATTRS_A.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::WriteExisting, done, |n| unsafe { real.call(n, attrs) })
    }
}

/// Whether either path of a move was sent elsewhere: then copying across drives is let.
fn moved<T>(a: &Own<T>, b: &Own<T>) -> bool {
    matches!(a, Own::To(_)) || matches!(b, Own::To(_))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move(from: *const u16, to: *const u16) -> i32 {
        let Some(real) = MOVE.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| {
            if m {
                // MoveFileW is MoveFileExW with COPY_ALLOWED already.
                unsafe { MOVE_EX.get().map_or_else(|| real.call(f, t), |x| x.call(f, t, COPY_ALLOWED)) }
            } else {
                unsafe { real.call(f, t) }
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_a(from: *const u8, to: *const u8) -> i32 {
        let Some(real) = MOVE_A.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| {
            if m {
                unsafe { MOVE_EX_A.get().map_or_else(|| real.call(f, t), |x| x.call(f, t, COPY_ALLOWED)) }
            } else {
                unsafe { real.call(f, t) }
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_ex(from: *const u16, to: *const u16, flags: u32) -> i32 {
        let Some(real) = MOVE_EX.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| unsafe {
            real.call(f, t, move_flags(flags, m))
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_ex_a(from: *const u8, to: *const u8, flags: u32) -> i32 {
        let Some(real) = MOVE_EX_A.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| unsafe {
            real.call(f, t, move_flags(flags, m))
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_progress(from: *const u16, to: *const u16, progress: usize, data: usize, flags: u32) -> i32 {
        let Some(real) = MOVE_PROGRESS.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| unsafe {
            real.call(f, t, progress, data, move_flags(flags, m))
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_progress_a(from: *const u8, to: *const u8, progress: usize, data: usize, flags: u32) -> i32 {
        let Some(real) = MOVE_PROGRESS_A.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| unsafe {
            real.call(f, t, progress, data, move_flags(flags, m))
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_replace(replaced: *const u16, replacement: *const u16, backup: *const u16, flags: u32, a: usize, b: usize) -> i32 {
        let Some(real) = REPLACE.get() else {
            return 0;
        };
        replace_impl(replaced, replacement, backup, |r, n, bk| unsafe {
            real.call(r, n, bk, flags, a, b)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_replace_a(replaced: *const u8, replacement: *const u8, backup: *const u8, flags: u32, a: usize, b: usize) -> i32 {
        let Some(real) = REPLACE_A.get() else {
            return 0;
        };
        replace_impl(replaced, replacement, backup, |r, n, bk| unsafe {
            real.call(r, n, bk, flags, a, b)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_copy(from: *const u16, to: *const u16, fail_if_exists: i32) -> i32 {
        let Some(real) = COPY.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(from, to, Some(from), Intent::Read, Intent::Create, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |f, t| unsafe {
            real.call(f, t, fail_if_exists)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_copy_a(from: *const u8, to: *const u8, fail_if_exists: i32) -> i32 {
        let Some(real) = COPY_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(from, to, Some(from), Intent::Read, Intent::Create, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |f, t| unsafe {
            real.call(f, t, fail_if_exists)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_copy_ex(from: *const u16, to: *const u16, progress: usize, data: usize, cancel: usize, flags: u32) -> i32 {
        let Some(real) = COPY_EX.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(from, to, Some(from), Intent::Read, Intent::Create, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |f, t| unsafe {
            real.call(f, t, progress, data, cancel, flags)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_copy_ex_a(from: *const u8, to: *const u8, progress: usize, data: usize, cancel: usize, flags: u32) -> i32 {
        let Some(real) = COPY_EX_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(from, to, Some(from), Intent::Read, Intent::Create, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |f, t| unsafe {
            real.call(f, t, progress, data, cancel, flags)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    /// `CopyFile2`: how .NET's `File.Copy` copies (an HRESULT back).
    unsafe extern "system" fn detour_copy2(from: *const u16, to: *const u16, params: usize) -> i32 {
        const E_FAIL: i32 = 0x8000_4005_u32 as i32;
        let Some(real) = COPY2.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, E_FAIL);
        };
        two_path_impl(from, to, Some(from), Intent::Read, Intent::Create, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, E_FAIL), |f, t| unsafe {
            real.call(f, t, params)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_hard_link(new: *const u16, existing: *const u16, sa: usize) -> i32 {
        let Some(real) = HARD_LINK.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(new, existing, None, Intent::Create, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |n, e| unsafe {
            real.call(n, e, sa)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_hard_link_a(new: *const u8, existing: *const u8, sa: usize) -> i32 {
        let Some(real) = HARD_LINK_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(new, existing, None, Intent::Create, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), |n, e| unsafe {
            real.call(n, e, sa)
        })
    }
}

/// `FILE_RENAME_INFO` / `FILE_LINK_INFORMATION`'s target, when it is a full path (not
/// one relative to a folder handle): where its name starts and its length in bytes.
fn rename_target(info: *const u8, size: u32) -> Option<(usize, usize, String)> {
    let ptr = std::mem::size_of::<usize>();
    // Flags (4 bytes, padded to a pointer), RootDirectory, FileNameLength, FileName.
    let root_at = ptr.max(4);
    let len_at = root_at + ptr;
    let name_at = len_at + 4;
    if info.is_null()
        || (size as usize) < name_at
        || !crate::sys::win::readable(info as usize, name_at)
    {
        return None;
    }
    let root = unsafe { std::ptr::read_unaligned(info.add(root_at) as *const usize) };
    let len = unsafe { std::ptr::read_unaligned(info.add(len_at) as *const u32) } as usize;
    let end = name_at.checked_add(len)?;
    if root != 0 || len == 0 || !len.is_multiple_of(2) || len > 0x10000 || end > size as usize {
        return None;
    }
    if !crate::sys::win::readable(info as usize, end) {
        return None;
    }
    let raw = unsafe { std::slice::from_raw_parts(info.add(name_at), len) };
    let w: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let name = String::from_utf16_lossy(&w);
    // `\??\C:\...` (NT) and `\\?\C:\...` (Win32 extended-length) both spell a full path.
    let plain = name
        .strip_prefix(r"\??\")
        .or_else(|| name.strip_prefix(r"\\?\"))
        .unwrap_or(&name)
        .to_string();
    let bytes = plain.as_bytes();
    let full = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    full.then_some((name_at, len, plain))
}

crate::sys::ffi::ffi_fn! {
    /// A handle's rename or hard link onto a path: the player's own path for the target, so
    /// a save written to a temporary file and renamed in stays in its folder.
    unsafe extern "system" fn detour_set_info(handle: isize, class: i32, info: *mut u8, size: u32) -> i32 {
        const RENAME: i32 = 3;
        const LINK: i32 = 11;
        const RENAME_EX: i32 = 22;
        const LINK_EX: i32 = 23;
        let Some(set_info) = SET_INFO.get() else {
            return 0;
        };
        let real = || unsafe { set_info.call(handle, class, info, size) };
        let harvest = crate::demonware::storage::harvest_wanted();
        if !matches!(class, RENAME | LINK | RENAME_EX | LINK_EX) || (!vfs::active() && !harvest) || BUSY.with(|b| b.get()) {
            return real();
        }
        let Some((name_at, _len, target)) = rename_target(info, size) else { return real() };
        let r = if vfs::active() {
            BUSY.with(|b| b.set(true));
            let r = std::panic::catch_unwind(|| vfs::route(&target, Intent::Create)).unwrap_or(Route::Same);
            BUSY.with(|b| b.set(false));
            r
        } else {
            Route::Same
        };
        let ok = match r {
            Route::To(new) => {
                let w: Vec<u16> = new.encode_utf16().collect();
                let mut buf = vec![0u8; name_at + w.len() * 2 + 2];
                unsafe { std::ptr::copy_nonoverlapping(info, buf.as_mut_ptr(), name_at) };
                let len_at = name_at - 4;
                buf[len_at..name_at].copy_from_slice(&((w.len() * 2) as u32).to_le_bytes());
                for (i, c) in w.iter().enumerate() {
                    buf[name_at + i * 2..name_at + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
                }
                crate::log_throttled!(8, |_| log!("saves: a handle's rename onto {target} goes to {new}"));
                unsafe { set_info.call(handle, class, buf.as_mut_ptr(), buf.len() as u32) }
            }
            _ => real(),
        };
        if ok != 0 && harvest {
            let _err = LastErrorGuard::new();
            BUSY.with(|b| b.set(true));
            let _ = std::panic::catch_unwind(|| crate::demonware::storage::note_lpc_write(&target, true));
            BUSY.with(|b| b.set(false));
        }
        ok
    }
}

// `.ini` files read and written through Windows' profile calls.

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_str(app: *const u16, key: *const u16, default: *const u16, out: *mut u16, size: u32, file: *const u16) -> u32 {
        let Some(real) = PROFILE_STR.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Read, || 0, |f| unsafe { real.call(app, key, default, out, size, f) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_str_a(app: *const u8, key: *const u8, default: *const u8, out: *mut u8, size: u32, file: *const u8) -> u32 {
        let Some(real) = PROFILE_STR_A.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Read, || 0, |f| unsafe { real.call(app, key, default, out, size, f) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_int(app: *const u16, key: *const u16, default: i32, file: *const u16) -> u32 {
        let Some(real) = PROFILE_INT.get() else {
            return default as u32;
        };
        one_path_impl(file, false, Intent::Read, || default as u32, |f| unsafe { real.call(app, key, default, f) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_int_a(app: *const u8, key: *const u8, default: i32, file: *const u8) -> u32 {
        let Some(real) = PROFILE_INT_A.get() else {
            return default as u32;
        };
        one_path_impl(file, false, Intent::Read, || default as u32, |f| unsafe { real.call(app, key, default, f) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_write_profile(app: *const u16, key: *const u16, value: *const u16, file: *const u16) -> i32 {
        let Some(real) = WRITE_PROFILE.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Write, || 0, |f| unsafe { real.call(app, key, value, f) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_write_profile_a(app: *const u8, key: *const u8, value: *const u8, file: *const u8) -> i32 {
        let Some(real) = WRITE_PROFILE_A.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Write, || 0, |f| unsafe { real.call(app, key, value, f) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_section(app: *const u16, out: *mut u16, size: u32, file: *const u16) -> u32 {
        let Some(real) = PROFILE_SECTION.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Read, || 0, |f| unsafe { real.call(app, out, size, f) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_section_a(app: *const u8, out: *mut u8, size: u32, file: *const u8) -> u32 {
        let Some(real) = PROFILE_SECTION_A.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Read, || 0, |f| unsafe { real.call(app, out, size, f) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `f` as player 1 sees the disk: this thread's file calls aren't routed.
    fn unrouted<T>(f: impl FnOnce() -> T) -> T {
        BUSY.with(|b| b.set(true));
        let r = f();
        BUSY.with(|b| b.set(false));
        r
    }

    #[test]
    fn open_intents_follow_access_and_disposition() {
        const READ: u32 = 0x8000_0000;
        const WRITE: u32 = 0x4000_0000;
        assert_eq!(open_intent(READ, 3, 0), Intent::Read);
        assert_eq!(
            open_intent(READ, 4, 0),
            Intent::Write,
            "OPEN_ALWAYS makes the file"
        );
        assert_eq!(open_intent(READ | WRITE, 3, 0), Intent::WriteExisting);
        assert_eq!(open_intent(0x4, 3, 0), Intent::WriteExisting, "append");
        assert_eq!(
            open_intent(0x1_0000, 3, 0),
            Intent::WriteExisting,
            "delete access"
        );
        assert_eq!(
            open_intent(READ, 3, 0x0400_0000),
            Intent::WriteExisting,
            "delete on close"
        );
        assert_eq!(open_intent(WRITE, 2, 0), Intent::Create, "CREATE_ALWAYS");
        for d in [1, 4] {
            assert_eq!(
                open_intent(WRITE, d, 0),
                Intent::Write,
                "disposition {d} can create a missing file"
            );
        }
        assert_eq!(
            open_intent(WRITE, 5, 0),
            Intent::WriteExisting,
            "TRUNCATE_EXISTING requires existing file"
        );
        assert_eq!(open_intent(0x80, 3, 0), Intent::Read, "attributes only");
    }

    #[test]
    fn a_rename_infos_full_target_is_found() {
        let name: Vec<u16> = r"\??\C:\x\save.dat".encode_utf16().collect();
        let ptr = std::mem::size_of::<usize>();
        let name_at = 2 * ptr + 4;
        let mut buf = vec![0u8; name_at + name.len() * 2];
        buf[ptr + ptr..ptr + ptr + 4].copy_from_slice(&((name.len() * 2) as u32).to_le_bytes());
        for (i, c) in name.iter().enumerate() {
            buf[name_at + i * 2..name_at + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
        }
        let (at, len, target) = rename_target(buf.as_ptr(), buf.len() as u32).unwrap();
        assert_eq!(
            (at, len, target.as_str()),
            (name_at, name.len() * 2, r"C:\x\save.dat")
        );
        // Relative to a folder handle: left alone.
        buf[ptr..2 * ptr].copy_from_slice(&1usize.to_le_bytes()[..ptr]);
        assert!(rename_target(buf.as_ptr(), buf.len() as u32).is_none());
        assert!(rename_target(buf.as_ptr(), 4).is_none(), "too short");
    }

    /// The real calls: a later player's CopyFile2 (.NET's `File.Copy`), CreateFileW, a
    /// handle rename and a listing go to its own folder; player 1's files stay.
    #[test]
    fn the_file_calls_go_to_the_players_folder() {
        use windows_sys::Win32::Storage::FileSystem::{
            CopyFile2, CreateFileW, FILE_RENAME_INFO, FindClose, FindFirstFileW,
            SetFileInformationByHandle, WIN32_FIND_DATAW,
        };
        let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
        let base = std::env::temp_dir().join(format!("peerparty-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join(r"real\LocalLow\PeerPartyTest\Game");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("data_full_-99.data"), "player 1").unwrap();
        let kb = {
            use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
            let n: Vec<u16> = "kernelbase.dll".encode_utf16().chain(Some(0)).collect();
            unsafe { crate::sys::pe::exports(GetModuleHandleW(n.as_ptr()).cast()) }
                .unwrap()
                .code
        };
        attach_kernelbase(&kb);
        let w = |p: &std::path::Path| {
            p.to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect::<Vec<u16>>()
        };
        vfs::tests::install(vfs::tests::test_state(&base, 1, false));
        let mine =
            base.join(r"data\saves\test-game-00000000\player-2\fs\LocalLow\PeerPartyTest\Game");
        // Player 2 has none: a copy of the backup onto it fails as player 1's isn't read.
        let (src, dst) = (
            w(&real.join("data_full_-99.data")),
            w(&real.join("data_full_-99.data.bak")),
        );
        let hr = unsafe { CopyFile2(src.as_ptr(), dst.as_ptr(), std::ptr::null()) };
        assert!(hr < 0, "player 1's file isn't player 2's");
        assert!(
            !unrouted(|| real.join("data_full_-99.data.bak").exists()),
            "a failed copy made nothing beside player 1's"
        );
        // Its own save, written through CreateFileW, then copied with CopyFile2.
        let h = unsafe {
            CreateFileW(
                src.as_ptr(),
                0x4000_0000,
                0,
                std::ptr::null(),
                2,
                0x80,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(h as isize, -1);
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
        assert!(
            unrouted(|| mine.join("data_full_-99.data").exists()),
            "made in player 2's folder"
        );
        assert!(
            !unrouted(|| real.join("data_full_-99.data.bak").exists()),
            "CreateFileW made nothing beside player 1's"
        );
        let hr = unsafe { CopyFile2(src.as_ptr(), dst.as_ptr(), std::ptr::null()) };
        assert!(hr >= 0, "{hr:x}");
        assert!(unrouted(|| mine.join("data_full_-99.data.bak").exists()));
        assert!(
            !unrouted(|| real.join("data_full_-99.data.bak").exists()),
            "nothing beside player 1's"
        );
        assert_eq!(
            unrouted(|| std::fs::read_to_string(real.join("data_full_-99.data")).unwrap()),
            "player 1"
        );
        // A temporary file renamed onto the save through its handle stays in its folder.
        let tmp = base.join("shared-tmp.dat");
        unrouted(|| std::fs::write(&tmp, "player 2 new").unwrap());
        let ht = unsafe {
            CreateFileW(
                w(&tmp).as_ptr(),
                0x8000_0000 | 0x1_0000,
                7,
                std::ptr::null(),
                3,
                0x80,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ht as isize, -1);
        let target: Vec<u16> = real
            .join("data_full_0.data")
            .to_string_lossy()
            .encode_utf16()
            .collect();
        let head = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        let mut info = vec![0u8; head + target.len() * 2 + 2];
        let fi = info.as_mut_ptr() as *mut FILE_RENAME_INFO;
        unsafe {
            (*fi).FileNameLength = (target.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(
                target.as_ptr(),
                std::ptr::addr_of_mut!((*fi).FileName) as *mut u16,
                target.len(),
            );
        }
        let ok =
            unsafe { SetFileInformationByHandle(ht, 3, info.as_ptr().cast(), info.len() as u32) };
        unsafe { windows_sys::Win32::Foundation::CloseHandle(ht) };
        assert_ne!(ok, 0, "rename");
        assert_eq!(
            unrouted(|| std::fs::read_to_string(mine.join("data_full_0.data")).unwrap()),
            "player 2 new"
        );
        assert!(!unrouted(|| real.join("data_full_0.data").exists()));
        // A listing of the game's folder of saves is player 2's.
        let mut fd: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let pat = w(&real.join("*.data"));
        let hf = unsafe { FindFirstFileW(pat.as_ptr(), &mut fd) };
        assert_ne!(hf as isize, -1);
        let mut names = vec![String::from_utf16_lossy(
            &fd.cFileName[..fd.cFileName.iter().position(|c| *c == 0).unwrap()],
        )];
        while unsafe { windows_sys::Win32::Storage::FileSystem::FindNextFileW(hf, &mut fd) } != 0 {
            names.push(String::from_utf16_lossy(
                &fd.cFileName[..fd.cFileName.iter().position(|c| *c == 0).unwrap()],
            ));
        }
        unsafe { FindClose(hf) };
        names.sort();
        assert_eq!(names, ["data_full_-99.data", "data_full_0.data"]);
        vfs::tests::uninstall();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rename_target_handles_extended_and_forward_slash_paths() {
        fn build_info(root: usize, path: &str) -> Vec<u8> {
            let ptr = std::mem::size_of::<usize>();
            let root_at = ptr.max(4);
            let len_at = root_at + ptr;
            let name_at = len_at + 4;
            let wide: Vec<u16> = path.encode_utf16().collect();
            let mut buf = vec![0u8; name_at + wide.len() * 2 + 2];
            buf[root_at..root_at + ptr].copy_from_slice(&root.to_ne_bytes());
            buf[len_at..name_at].copy_from_slice(&((wide.len() * 2) as u32).to_le_bytes());
            for (i, c) in wide.iter().enumerate() {
                buf[name_at + i * 2..name_at + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
            }
            buf
        }

        for (raw, want) in [
            (r"C:\Users\p\save.dat", r"C:\Users\p\save.dat"),
            (r"\??\C:\Users\p\save.dat", r"C:\Users\p\save.dat"),
            (r"\\?\C:\Users\p\save.dat", r"C:\Users\p\save.dat"),
            ("C:/Users/p/save.dat", "C:/Users/p/save.dat"),
        ] {
            let buf = build_info(0, raw);
            let (_, _, got) = rename_target(buf.as_ptr(), buf.len() as u32)
                .unwrap_or_else(|| panic!("expected match for {raw}"));
            assert_eq!(got, want);
        }

        // Relative paths and non-zero RootDirectory handles must not be rewritten.
        let rel = build_info(0, "save.dat");
        assert!(rename_target(rel.as_ptr(), rel.len() as u32).is_none());
        let with_root = build_info(0x1234, r"C:\Users\p\save.dat");
        assert!(rename_target(with_root.as_ptr(), with_root.len() as u32).is_none());
    }

    #[test]
    fn might_be_screen_ini_w_handles_low_pointers_and_extensions() {
        assert!(!unsafe { might_be_screen_ini_w(std::ptr::null()) });
        assert!(!unsafe { might_be_screen_ini_w(0x100 as *const u16) });
        assert!(!unsafe { might_be_screen_ini_w(0xFFFF as *const u16) });

        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        for yes in [
            r"C:\Game\Saved\Config\Windows\GameUserSettings.ini",
            r"C:\Game\Settings\options.TXT",
            r"C:\Game\config.json",
            r"C:\Game\settings",
        ] {
            let w = wide(yes);
            assert!(unsafe { might_be_screen_ini_w(w.as_ptr()) }, "{yes}");
        }
        for no in [
            r"C:\Game\Content\Paks\pakchunk0.pak",
            r"C:\Game\Binaries\game.dll",
            r"C:\Game\Textures\hero.dds",
            r"C:\Game\Folder\",
        ] {
            let w = wide(no);
            assert!(!unsafe { might_be_screen_ini_w(w.as_ptr()) }, "{no}");
        }
        // Long paths (>= 512 code units) pass through conservatively.
        let long = wide(&format!(r"C:\{}\file.pak", "a".repeat(520)));
        assert!(unsafe { might_be_screen_ini_w(long.as_ptr()) });
    }

    #[test]
    fn move_flags_omits_copy_allowed_when_delay_until_reboot() {
        const REPLACE_EXISTING: u32 = 0x1;
        assert_eq!(move_flags(REPLACE_EXISTING, false), REPLACE_EXISTING);
        assert_eq!(
            move_flags(REPLACE_EXISTING, true),
            REPLACE_EXISTING | COPY_ALLOWED
        );
        assert_eq!(move_flags(DELAY_UNTIL_REBOOT, true), DELAY_UNTIL_REBOOT);
        assert_eq!(
            move_flags(REPLACE_EXISTING | DELAY_UNTIL_REBOOT, true),
            REPLACE_EXISTING | DELAY_UNTIL_REBOOT
        );
    }
}
