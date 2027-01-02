//! Caller classification (graphics driver vs system vs game), pane mode-list cache,
//! and DEVMODE patching helpers shared by `display` and `display::monitors`.

use super::super::*;

/// The screen size the user32 screen calls answer (`virtual_size`), unless a graphics
/// driver asks: it gets the real one. A driver told the pane's size finds the game's
/// borderless window covering "the whole monitor" and takes the display for it as
/// fullscreen, drawing straight to the screen (zoomed, over every window including the
/// session's and the Start menu, and unseen by screen captures).
pub fn screen_for_caller() -> Option<(u32, u32)> {
    let size = virtual_size()?;
    (crate::config::screen_on("screen_size") && !from_graphics_driver()).then_some(size)
}

/// The size the display mode lists (DXGI's, Direct3D 9's, user32's) are made of in a
/// pane: as `screen_for_caller`, for `modes`.
pub fn modes_for_caller() -> Option<(u32, u32)> {
    let size = virtual_size()?;
    (crate::config::screen_on("modes") && !from_graphics_driver()).then_some(size)
}

/// What a module calling the screen calls is: Windows' own and PeerParty's are looked
/// past, to the module that called them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::window) enum Caller {
    Passed,
    Driver,
    Other,
}

pub(super) type ModeListEntry = ((bool, u32, String), Vec<u32>);

/// Consolidated runtime state for display-driver caller detection and pane mode lists.
///
/// Lock discipline: `callers` and `mode_lists` are independent leaf mutexes; never hold
/// either across Win32 display-enumeration detours.
pub(super) struct DisplayState {
    /// Modules looked at by `from_graphics_driver`, by base.
    pub(super) callers: peerparty_core::sync::RwLock<Vec<(usize, Caller)>>,
    /// The real numbered modes kept for `pane_mode`, per display (and A or W): the
    /// monitor's modes at its current resolution and colour depth, by their real numbers.
    pub(super) mode_lists: traced::Mutex<std::collections::VecDeque<ModeListEntry>>,
    /// Monitor handle `mode_lists` was built for; invalidated whenever a copy moves across monitors.
    pub(super) mode_lists_monitor: std::sync::atomic::AtomicIsize,
    pub(super) told_modes: AtomicBool,
}

impl DisplayState {
    const fn new() -> Self {
        Self {
            callers: peerparty_core::sync::RwLock::new(Vec::new()),
            mode_lists: traced::Mutex::new(
                "window.display.mode_lists",
                std::collections::VecDeque::new(),
            ),
            mode_lists_monitor: std::sync::atomic::AtomicIsize::new(0),
            told_modes: AtomicBool::new(false),
        }
    }
}

pub(super) static DISPLAY: DisplayState = DisplayState::new();

/// Whether the call being answered comes from a graphics driver's module (one installed
/// in Windows' driver store, such as the OpenGL driver a game loads through
/// opengl32.dll), past PeerParty's and Windows' own modules on the stack.
#[inline(never)]
pub(super) fn from_graphics_driver() -> bool {
    let _err = LastErrorGuard::new();
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW,
    };
    let mut frames = [std::ptr::null_mut(); 12];
    // SAFETY: `frames` is a valid writable stack buffer matching `frames.len()`.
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
        // SAFETY: `addr` is queried with `FROM_ADDRESS | UNCHANGED_REFCOUNT` into valid local `m`.
        (unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) } != 0)
            .then_some(m as usize)
    };
    static OUR_MODULE: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();
    let (our_base, our_end) = *OUR_MODULE.get_or_init(|| {
        let Some(base) = owner(from_graphics_driver as *const () as usize) else {
            return (0, 0);
        };
        // Read SizeOfImage from the PE optional header (offset 0x50 from PE signature).
        // SAFETY: `base` is the mapped base address of this loaded DLL with valid PE headers.
        let size = unsafe {
            let e_lfanew = std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
            std::ptr::read_unaligned((base + e_lfanew + 0x50) as *const u32) as usize
        };
        (base, base.saturating_add(size))
    });
    for &f in frames.get(..n).unwrap_or(&frames) {
        let addr = f as usize;
        if our_base != 0 && addr >= our_base && addr < our_end {
            continue;
        }
        // Code outside any module (a game's generated code, another program's patch).
        let Some(m) = owner(addr) else {
            return false;
        };
        let kind = if our_base != 0 && m == our_base {
            Caller::Passed
        } else {
            caller_kind(m)
        };
        match kind {
            Caller::Passed => continue,
            Caller::Driver => return true,
            Caller::Other => return false,
        }
    }
    false
}

pub(in crate::window) fn classify_caller_path(path: &str, sys32: &str, syswow64: &str) -> Caller {
    if path.contains(r"\driverstore\") {
        Caller::Driver
    } else if path.starts_with(sys32) || path.starts_with(syswow64) {
        Caller::Passed
    } else {
        Caller::Other
    }
}

pub(in crate::window) fn caller_kind(m: usize) -> Caller {
    if let Some(&(_, k)) = DISPLAY.callers.read().iter().find(|(b, _)| *b == m) {
        return k;
    }
    let mut buf = [0u16; 520];
    // SAFETY: `buf` is a writable UTF-16 buffer of length `buf.len()`, and `m` is an `HMODULE`.
    let len = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
            m as _,
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    } as usize;
    if len == 0 {
        return Caller::Other;
    }
    let path = String::from_utf16_lossy(buf.get(..len).unwrap_or(&buf)).to_ascii_lowercase();
    static SYSTEM_PREFIXES: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    let (sys32, syswow64) = SYSTEM_PREFIXES.get_or_init(|| {
        let system = std::env::var("SystemRoot")
            .unwrap_or_else(|_| r"C:\Windows".into())
            .to_ascii_lowercase();
        (
            format!(r"{system}\system32\"),
            format!(r"{system}\syswow64\"),
        )
    });
    let kind = classify_caller_path(&path, sys32, syswow64);
    if kind == Caller::Driver {
        let name = path.rsplit('\\').next().unwrap_or(&path);
        log!(
            "window: {name} (a graphics driver) asks for the screen's size: it's told the real one, not the pane's (told the pane's, it takes the display for the game's window as fullscreen)"
        );
    }
    let mut c = DISPLAY.callers.write();
    if c.len() < 256 && !c.iter().any(|(b, _)| *b == m) {
        c.push((m, kind));
    }
    kind
}

/// Offset of `dmPosition` (`POINTL`: `x: i32`, `y: i32`) in `DEVMODEW` (76) and `DEVMODEA` (44).
pub(in crate::window) const DEVMODEW_POSITION: usize = 76;
pub(in crate::window) const DEVMODEA_POSITION: usize = 44;

pub(in crate::window) fn patch_devmode(
    mode: u32,
    dm: *mut u8,
    off_size: usize,
    off_w: usize,
    off_h: usize,
) {
    if dm.is_null()
        || (mode != ENUM_CURRENT_SETTINGS && mode != ENUM_REGISTRY_SETTINGS && mode != 0)
    {
        return;
    }
    // SAFETY: `dm` is non-null and Win32 `DEVMODE*` starts with `dmSize` at `off_size`.
    let dm_size = unsafe { (dm.add(off_size) as *const u16).read_unaligned() } as usize;
    let needed = off_w.max(off_h) + std::mem::size_of::<u32>();
    if dm_size < needed {
        return;
    }
    let Some((w, h)) = screen_for_caller() else {
        return;
    };
    // SAFETY: `dm_size >= needed` ensures `off_w`, `off_h`, and (when checked) `off_pos` are in bounds.
    unsafe {
        (dm.add(off_w) as *mut u32).write_unaligned(w);
        (dm.add(off_h) as *mut u32).write_unaligned(h);
        // Zero `dmPosition` on ENUM_CURRENT_SETTINGS so copies on secondary monitors (e.g.
        // x = 1920) see virtual origin (0, 0) matching GetMonitorInfo's rcMonitor.
        if mode == ENUM_CURRENT_SETTINGS {
            let off_pos = if off_size == DEVMODEW_SIZE {
                DEVMODEW_POSITION
            } else {
                DEVMODEA_POSITION
            };
            if dm_size >= off_pos + 8 {
                (dm.add(off_pos) as *mut i32).write_unaligned(0);
                (dm.add(off_pos + 4) as *mut i32).write_unaligned(0);
            }
        }
    }
}

/// `DEVMODEW` and `DEVMODEA`'s sizes, without driver data.
pub(super) const DEVMODEW_FULL: u16 = 220;
pub(super) const DEVMODEA_FULL: u16 = 156;

/// Pure helper: looks up `(list.get(mode), list.len())` for `(wide, flags, dev)` in `lists`
/// without cloning the cached `Vec<u32>`.
pub(in crate::window) fn lookup_mode_list(
    lists: &std::collections::VecDeque<ModeListEntry>,
    wide: bool,
    flags: u32,
    dev: &str,
    mode: u32,
) -> Option<(Option<u32>, usize)> {
    lists
        .iter()
        .find(|((w, f, d), _)| *w == wide && *f == flags && d == dev)
        .map(|(_, l)| (l.get(mode as usize).copied(), l.len()))
}
