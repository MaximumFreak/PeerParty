//! Path-width abstraction, intent classification, and error helpers for `saves::hooks`.

use crate::saves::state::BUSY;
use crate::saves::touch::{ansi, touch, touch_a};
use crate::saves::vfs::{self, Intent, Route};
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::read;

/// `ERROR_NO_UNICODE_TRANSLATION`, returned when a redirected path cannot be represented
/// in the caller's ANSI code page.
pub(super) const ERROR_NO_UNICODE_TRANSLATION: u32 = 1113;

/// Rebinds `$name` to the routed path, kept alive in `$keep`; `Done` returns `$done`,
/// and `Unencodable` returns `$unencodable`.
macro_rules! own {
    ($f:expr, $name:ident, $intent:expr, $keep:ident, $done:expr, $unencodable:expr) => {
        let $keep = ($f)($name, $intent);
        let $name = match &$keep {
            Own::Same => $name,
            Own::To(v) => v.as_ptr(),
            Own::Done => return $done,
            Own::Unencodable => return $unencodable,
        };
    };
}
pub(super) use own;

/// Hooks `name` from kernelbase's exports, else kernel32's own (an export kernel32
/// forwards to kernelbase is kernelbase's).
pub(super) fn arm<T>(
    kb: &[Export],
    k32: &[Export],
    name: &str,
    slot: &DetourSlot<T>,
    detour: T,
) -> usize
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
    // SAFETY: `e.addr` is a code export resolved from `kernelbase.dll` or `kernel32.dll` matching signature `T`.
    let target: T = unsafe { T::from_ptr(e.addr) };
    usize::from(
        slot.try_arm(target, detour, "saves", name, true) == crate::sys::detour::Armed::Hooked,
    )
}

pub(super) fn one_path_impl<C: PathChar, R>(
    name: *const C,
    touch_first: bool,
    intent: Intent,
    on_done: impl FnOnce() -> R,
    on_unencodable: R,
    call: impl FnOnce(*const C) -> R,
) -> R {
    if touch_first {
        C::touch(name);
    }
    own!(
        C::own,
        name,
        intent,
        keep,
        on_done(),
        fail(ERROR_NO_UNICODE_TRANSLATION, on_unencodable)
    );
    call(name)
}

pub(super) fn two_path_impl<C: PathChar, R>(
    first: *const C,
    second: *const C,
    touch_path: Option<*const C>,
    intents: (Intent, Intent),
    on_done: impl FnOnce() -> R,
    on_unencodable: R,
    call: impl FnOnce(*const C, *const C) -> R,
) -> R {
    if let Some(p) = touch_path {
        C::touch(p);
    }
    own!(
        C::own,
        first,
        intents.0,
        keep_1,
        on_done(),
        fail(ERROR_NO_UNICODE_TRANSLATION, on_unencodable)
    );
    own!(
        C::own,
        second,
        intents.1,
        keep_2,
        on_done(),
        fail(ERROR_NO_UNICODE_TRANSLATION, on_unencodable)
    );
    call(first, second)
}

/// A path the game passed, as the call should get it: `Same` to pass the game's own,
/// `To` for the new path (NUL-terminated), `Done` to answer the call without making it,
/// or `Unencodable` when a redirected path cannot be represented in the call's width.
pub(super) enum Own<T> {
    Same,
    To(Vec<T>),
    Done,
    Unencodable,
}

fn route_str(path: Option<String>, intent: Intent) -> Route {
    path.map_or(Route::Same, |p| vfs::route(&p, intent))
}

/// Encodes `p` as NUL-terminated ANSI (`CP_ACP`); when `reject_lossy` is true, returns
/// `None` if any character cannot be represented in the active code page.
pub(crate) fn encode_ansi(p: &str, reject_lossy: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Globalization::{
        CP_SYMBOL, CP_UTF7, CP_UTF8, GetACP, WideCharToMultiByte,
    };
    const CP_GB18030: u32 = 54936;
    if p.is_empty() {
        return Some(vec![0]);
    }
    static ACP: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    // SAFETY: `GetACP` takes no pointers and has no preconditions.
    let acp = *ACP.get_or_init(|| unsafe { GetACP() });
    // ASCII maps 1:1 (including NUL with explicit length) in every standard Windows code
    // page except UTF-7 (shifted base64) and symbol.
    if p.is_ascii() && !matches!(acp, CP_UTF7 | CP_SYMBOL) {
        let mut out = Vec::with_capacity(p.len() + 1);
        out.extend_from_slice(p.as_bytes());
        out.push(0);
        return Some(out);
    }
    let mut stack = [0u16; 260];
    let mut heap = Vec::new();
    let w: &[u16] = if p.len() <= stack.len() {
        let mut n = 0;
        for (dst, cu) in stack.iter_mut().zip(p.encode_utf16()) {
            *dst = cu;
            n += 1;
        }
        stack.get(..n).unwrap_or(&stack)
    } else {
        heap.reserve(p.len());
        heap.extend(p.encode_utf16());
        &heap
    };
    let mut lossy = 0i32;
    // Windows rejects non-null `lpUsedDefaultChar` with ERROR_INVALID_PARAMETER for
    // UTF-7, UTF-8, symbol, and GB18030 code pages.
    let use_lossy = reject_lossy && !matches!(acp, CP_UTF7 | CP_UTF8 | CP_SYMBOL | CP_GB18030);
    let lossy_ptr = if use_lossy {
        &mut lossy as *mut i32
    } else {
        std::ptr::null_mut()
    };
    let mut stack_out = [0u8; 512];
    // SAFETY: `w` is a live UTF-16 slice and `stack_out` has room for 511 bytes plus trailing NUL.
    let first = unsafe {
        WideCharToMultiByte(
            acp,
            0,
            w.as_ptr(),
            w.len() as i32,
            stack_out.as_mut_ptr(),
            (stack_out.len() - 1) as i32,
            std::ptr::null(),
            lossy_ptr,
        )
    };
    if first > 0 {
        if reject_lossy && lossy != 0 {
            return None;
        }
        let len = first as usize;
        let bytes = stack_out.get(..len)?;
        let mut out = Vec::with_capacity(len + 1);
        out.extend_from_slice(bytes);
        out.push(0);
        return Some(out);
    }
    // SAFETY: `GetLastError` reads the thread-local Win32 error code and has no preconditions.
    if unsafe { windows_sys::Win32::Foundation::GetLastError() }
        != windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER
    {
        return None;
    }
    // SAFETY: Sizing query only; `w` is a live UTF-16 slice and output buffer is null with size 0.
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
    lossy = 0;
    let lossy_ptr = if use_lossy {
        &mut lossy as *mut i32
    } else {
        std::ptr::null_mut()
    };
    // SAFETY: `w` is a live UTF-16 slice and `out` has capacity for `n` bytes plus NUL.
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
pub(super) trait PathChar: Copy + std::panic::RefUnwindSafe {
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
        let r = std::panic::catch_unwind(|| {
            // SAFETY: `name` is the non-null UTF-16 path passed to the hooked Win32 API.
            unsafe { vfs::route_w(name, intent) }
        })
        .unwrap_or(Route::Same);
        BUSY.with(|b| b.set(false));
        match r {
            Route::Same => Own::Same,
            Route::To(p) => {
                let mut v = Vec::with_capacity(p.len() + 1);
                v.extend(p.encode_utf16());
                v.push(0);
                Own::To(v)
            }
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
            || !crate::saves::screen_ini::active(intent)
        {
            return Own::Same;
        }
        BUSY.with(|b| b.set(true));
        let r = std::panic::catch_unwind(|| {
            // SAFETY: `name` is the non-null UTF-16 path passed to the hooked Win32 API.
            if !unsafe { might_be_screen_ini_w(name) } {
                return None;
            }
            read::wstr(name as usize).and_then(|p| crate::saves::screen_ini::route(&p, intent))
        })
        .unwrap_or(None);
        BUSY.with(|b| b.set(false));
        r.map_or(Own::Same, |p| {
            let mut v = Vec::with_capacity(p.len() + 1);
            v.extend(p.encode_utf16());
            v.push(0);
            Own::To(v)
        })
    }

    fn touch(name: *const Self) {
        touch(name);
    }

    fn read_str(name: *const Self) -> Option<String> {
        read::wstr(name as usize)
    }

    fn refuse_open(name: *const Self) -> bool {
        // SAFETY: `name` is the UTF-16 device path passed to `CreateFile*`.
        unsafe { crate::input::refuse_open_w(name) }
    }

    fn opened(name: *const Self, handle: isize) {
        // SAFETY: `name` is the UTF-16 device path passed to `CreateFile*` and `handle` is its result.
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
            Route::To(p) => encode_ansi(&p, true).map_or(Own::Unencodable, Own::To),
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
            || !crate::saves::screen_ini::active(intent)
        {
            return Own::Same;
        }
        BUSY.with(|b| b.set(true));
        let r = std::panic::catch_unwind(|| {
            ansi(name).and_then(|p| crate::saves::screen_ini::route(&p, intent))
        })
        .unwrap_or(None);
        BUSY.with(|b| b.set(false));
        let Some(p) = r else {
            return Own::Same;
        };
        encode_ansi(&p, true).map_or(Own::Unencodable, Own::To)
    }

    fn touch(name: *const Self) {
        touch_a(name);
    }

    fn read_str(name: *const Self) -> Option<String> {
        ansi(name)
    }

    fn refuse_open(name: *const Self) -> bool {
        // SAFETY: `name` is the ANSI device path passed to `CreateFile*`.
        unsafe { crate::input::refuse_open_a(name) }
    }

    fn opened(name: *const Self, handle: isize) {
        // SAFETY: `name` is the ANSI device path passed to `CreateFile*` and `handle` is its result.
        unsafe { crate::input::opened_a(name, handle) };
    }
}

/// Fast UTF-16 extension pre-filter for `ini`: rejects binary assets (`.pak`, `.uasset`,
/// `.dds`, `.dll`, etc.) without allocating a UTF-8 `String`.
/// Returns `true` for extensionless files, paths longer than 512 code units, or any
/// extension in `screen_learn::TEXT_EXTS`.
///
/// # Safety
/// `name` may be any pointer; low/null pointers are rejected before reading and reads are
/// bounded by `readable_end`.
pub(super) unsafe fn might_be_screen_ini_w(name: *const u16) -> bool {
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
        // SAFETY: `len < max_units` stays within the readable region reported by `readable_end`.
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
    let Some(ext_slice) = ext.get_mut(..ext_len) else {
        return false;
    };
    for (i, slot) in ext_slice.iter_mut().enumerate() {
        // SAFETY: `dot + 1 + i < len < max_units` stays within the readable region.
        let ch = unsafe { name.add(dot + 1 + i).read_unaligned() };
        if ch > 0x7f {
            return false;
        }
        *slot = (ch as u8).to_ascii_lowercase();
    }
    crate::saves::screen_learn::TEXT_EXTS
        .iter()
        .any(|e| e.as_bytes() == &*ext_slice)
}

/// A move's source the call moved away (vfs.rs `gone`).
pub(super) fn gone_path<C: PathChar>(name: *const C) {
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
pub(super) fn harvest_path<C: PathChar>(name: *const C, finalized: bool) {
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

pub(super) const FILE_SHARE_READ: u32 = 0x0000_0001;

#[cfg(test)]
thread_local! {
    /// Multi-instance override for tests on this thread, over `HookConfig::global()`.
    pub(super) static TEST_MULTI_INSTANCE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Widens `share` with `FILE_SHARE_READ` for pure read-only opens when multi-instance
/// or split-screen mode is active, so concurrent instances opening the same existing
/// file with `share == 0` do not fail with `ERROR_SHARING_VIOLATION`.
pub(super) fn effective_share(share: u32, intent: Intent, multi_instance: bool) -> u32 {
    if multi_instance && intent == Intent::Read {
        share | FILE_SHARE_READ
    } else {
        share
    }
}

/// Returns the share mode to pass to `CreateFile*`, widening pure read-only opens
/// outside PeerParty's own `BUSY` sections when multi-instance mode is active.
pub(super) fn read_share_mode(share: u32, intent: Intent) -> u32 {
    if intent != Intent::Read || BUSY.with(|b| b.get()) {
        return share;
    }
    #[cfg(test)]
    if let Some(on) = TEST_MULTI_INSTANCE.with(std::cell::Cell::get) {
        return effective_share(share, intent, on);
    }
    let c = crate::config::HookConfig::global();
    effective_share(
        share,
        intent,
        c.split.multi_instance || c.split.player_slot.is_some(),
    )
}

pub(super) const TRUE: i32 = 1;
/// `MOVEFILE_COPY_ALLOWED`: a player's own folder may be on another drive than the path
/// the game named.
pub(super) const COPY_ALLOWED: u32 = 0x2;
/// `MOVEFILE_DELAY_UNTIL_REBOOT`: mutually exclusive with `MOVEFILE_COPY_ALLOWED`
/// (Windows fails `MoveFileEx` with `ERROR_INVALID_PARAMETER` if both are set).
pub(super) const DELAY_UNTIL_REBOOT: u32 = 0x4;

/// Adds `MOVEFILE_COPY_ALLOWED` when a move was redirected across volumes, unless
/// `MOVEFILE_DELAY_UNTIL_REBOOT` is requested.
pub(super) fn move_flags(flags: u32, redirected: bool) -> u32 {
    if redirected && flags & DELAY_UNTIL_REBOOT == 0 {
        flags | COPY_ALLOWED
    } else {
        flags
    }
}

/// Whether either path of a move was sent elsewhere: then copying across drives is let.
pub(super) fn moved<T>(a: &Own<T>, b: &Own<T>) -> bool {
    matches!(a, Own::To(_)) || matches!(b, Own::To(_))
}

/// A split-screen copy can't open another player's game controller (input/device.rs).
pub(super) fn not_there() -> isize {
    // SAFETY: `SetLastError` only updates this thread's last-error slot.
    unsafe {
        windows_sys::Win32::Foundation::SetLastError(
            windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND,
        );
    };
    -1
}

/// A call answered done without making it (`Route::Done`).
pub(super) fn done() -> i32 {
    // SAFETY: `SetLastError` only updates this thread's last-error slot.
    unsafe { windows_sys::Win32::Foundation::SetLastError(0) };
    TRUE
}

/// A call answered with failure without making it: sets `LastError` so callers never see a
/// stale error code from a previous API call.
pub(super) fn fail<R>(err: u32, ret: R) -> R {
    // SAFETY: `SetLastError` only updates this thread's last-error slot.
    unsafe { windows_sys::Win32::Foundation::SetLastError(err) };
    ret
}

/// Missing trampoline fallback for handle-returning detours (`INVALID_HANDLE_VALUE`).
pub(super) fn missing_trampoline_handle() -> isize {
    fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, -1)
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
