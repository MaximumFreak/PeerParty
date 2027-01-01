//! Shared types, constants, window registry, and low-level Win32 helpers for
//! `compositor::win`.
//!
//! Leaf module: `cursor`, `dwm`, `input`, `maintain`, and `mod` depend downward on
//! `state` so no sibling imports form a cycle.

use peerparty_core::sync::Mutex;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use peerparty_display::lifecycle::AtomicShellLifecycle;
use peerparty_display::win_dwm;

use crate::compositor::{MonitorBounds, PaneFit, PaneRect};
use crate::gpu::{Gpu, RingBlock, SharedSurface};

/// Borderless fullscreen style for the compositor window: zero non-client border.
pub const COMPOSITOR_STYLE: u32 =
    WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;

/// Chrome flags stripped from contained split-screen game windows.
pub(super) const GAME_CHROME: u32 = WS_CAPTION
    | WS_THICKFRAME
    | WS_BORDER
    | WS_DLGFRAME
    | WS_MAXIMIZEBOX
    | WS_MINIMIZEBOX
    | WS_SYSMENU;

/// Ends process `pid` with exit code 1 (ended, not finished).
pub(crate) fn terminate(pid: u32) {
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    if pid == 0 {
        return;
    }
    // SAFETY: `OpenProcess` returns null on failure; the handle is closed immediately after `TerminateProcess`.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 1);
            windows_sys::Win32::Foundation::CloseHandle(h);
        }
    }
}

pub(crate) fn post_close(hwnd: u64) {
    if hwnd != 0 {
        // SAFETY: `hwnd` is non-zero; `PostMessageW` safely rejects invalid window handles.
        unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
    }
}

/// Tells a contained game window that it is active/focused without stealing Win32
/// foreground from the compositor window.
pub(crate) fn notify_active(hwnd: u64) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    // SAFETY: `h` is non-zero; `PostMessageW` safely rejects invalid window handles.
    unsafe {
        PostMessageW(h, WM_ACTIVATEAPP, 1, 0);
        PostMessageW(h, WM_ACTIVATE, 1, 0);
        PostMessageW(h, WM_SETFOCUS, 0, 0);
    }
}

pub(super) fn client_size(hwnd: HWND) -> (u32, u32) {
    win_dwm::client_size_opt(hwnd).unwrap_or((0, 0))
}

/// Moves Windows foreground focus to `target` after a dialog dismissed. When focus is
/// still held by one of our own hidden game windows (`own_game`), briefly attaches
/// thread input so Windows grants the foreground switch reliably.
pub(super) fn restore_dialog_focus(target: HWND, fg: HWND, own_game: bool) {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    if target.is_null() {
        return;
    }
    // SAFETY: `target` is checked non-null and `fg` is checked non-null before querying its thread;
    // `AttachThreadInput` is paired with a matching detach call on success.
    unsafe {
        if SetForegroundWindow(target) != 0 {
            return;
        }
        if own_game && !fg.is_null() {
            let fg_tid = GetWindowThreadProcessId(fg, std::ptr::null_mut());
            let my_tid = GetCurrentThreadId();
            if fg_tid != 0 && fg_tid != my_tid && AttachThreadInput(my_tid, fg_tid, 1) != 0 {
                SetForegroundWindow(target);
                AttachThreadInput(my_tid, fg_tid, 0);
            }
        }
    }
}

/// A key or mouse button down in a game window, until it's let go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    Key(usize),
    /// A mouse button, by the message that lets it go (and which X button).
    Button(u32, u16),
}

#[derive(Clone, Copy)]
pub(crate) enum ForwardedInput {
    Mouse {
        monitor: usize,
        msg: u32,
        w: WPARAM,
        cx: i32,
        cy: i32,
        is_wheel: bool,
        is_button_down: bool,
    },
    Key {
        msg: u32,
        w: WPARAM,
        l: LPARAM,
        /// True for `WM_KEYUP` / `WM_SYSKEYUP` whose VK matches a session chord while
        /// `Ctrl+Alt` is held: deliver if the key was already pressed in a game window
        /// (preventing stuck keys), but do not forward a stray unmatched release when
        /// the chord press itself was suppressed.
        only_if_held: bool,
    },
    /// The session's window lost the keyboard (Alt+Tab, a menu, a dialog): what's
    /// down in the games is let go, as its releases go elsewhere now.
    ReleaseAll,
}

/// The message that lets `held` go, for a game window it went down in with `lp`.
pub(super) fn release_of(held: Held, lp: LPARAM) -> (u32, WPARAM, LPARAM) {
    match held {
        // A key's release: the previous state and transition bits set.
        Held::Key(vk) => (
            WM_KEYUP,
            vk,
            lp | 0xC000_0000u32 as i32 as LPARAM | peerparty_protocol::session::FORWARDED_KEY,
        ),
        Held::Button(msg, x) => (msg, (x as WPARAM) << 16, lp),
    }
}

pub(super) const NO_CLICK: u64 = u64::MAX;

/// A click's position packed into `CLICK`, and back.
pub(in crate::compositor) fn pack(x: i32, y: i32) -> u64 {
    u64::from(x as u32) | u64::from(y as u32) << 32
}

pub(in crate::compositor) fn unpack(v: u64) -> Option<(i32, i32)> {
    (v != NO_CLICK).then_some((v as u32 as i32, (v >> 32) as u32 as i32))
}

pub(super) fn input_queue() -> &'static Mutex<Vec<ForwardedInput>> {
    static Q: OnceLock<Mutex<Vec<ForwardedInput>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

/// The focused game hid its cursor (`ShowCursor < 0`, `SetCursor(NULL)`, or
/// recentering): hidden over the focused pane's drawn frames (other panes still get
/// the normal arrow unless confined).
pub(super) static HIDE_POINTER: AtomicBool = AtomicBool::new(false);
/// The real mouse is currently confined (`ClipCursor`) to the focused pane.
pub(super) static CONFINED_POINTER: AtomicBool = AtomicBool::new(false);
/// When the mouse last moved or clicked over any session window (`mono_ms`; 0: never).
pub(super) static LAST_MOUSE_MS: AtomicU64 = AtomicU64::new(0);
/// How long the mouse sits still before auto-hiding in controller/idle mode.
pub(super) const IDLE_HIDE_MS: u64 = 1500;
/// Moves left out as not moving, since the pointer last showed or hid.
pub(super) static STILL_MOVES: AtomicU64 = AtomicU64::new(0);

/// Idle/movement pointer visibility transition recorded since the last poll.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PointerChange {
    None = 0,
    Hid = 1,
    Showed = 2,
}

impl PointerChange {
    pub(super) fn from_u8(v: u8) -> PointerChange {
        match v {
            1 => PointerChange::Hid,
            2 => PointerChange::Showed,
            _ => PointerChange::None,
        }
    }
}

/// The pointer hid or showed for the mouse sitting idle or moving, since the last look.
pub(super) static POINTER_CHANGED: AtomicU8 = AtomicU8::new(PointerChange::None as u8);

pub(super) fn set_pointer_change(change: PointerChange) {
    POINTER_CHANGED.store(change as u8, Ordering::Relaxed);
}

/// Whether a mouse move to client `(x, y)` moved it.
pub(in crate::compositor) fn moved(last: &AtomicU64, x: i32, y: i32) -> bool {
    last.swap(pack(x, y), Ordering::Relaxed) != pack(x, y)
}

pub(super) fn mono_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Whether client point `(x, y)` is on the frames drawn in `dest` (not in the bars
/// beside them, or an empty grid cell).
pub(super) fn on_frames(dest: PaneRect, x: i32, y: i32) -> bool {
    x >= dest.x
        && y >= dest.y
        && i64::from(x) < i64::from(dest.x) + i64::from(dest.width)
        && i64::from(y) < i64::from(dest.y) + i64::from(dest.height)
}

/// Whether the real pointer is currently over `hwnd`'s focused pane frames (or confined).
pub(super) fn pointer_over_focused(hwnd: HWND, wd: Option<&WindowData>) -> bool {
    let Some(d) = wd else { return false };
    let (x, y, w, h) = (
        d.focused_dest[0].load(Ordering::Relaxed),
        d.focused_dest[1].load(Ordering::Relaxed),
        d.focused_dest[2].load(Ordering::Relaxed),
        d.focused_dest[3].load(Ordering::Relaxed),
    );
    if w <= 0 || h <= 0 {
        return false;
    }
    if CONFINED_POINTER.load(Ordering::Relaxed) {
        return true;
    }
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `&mut pt` is a valid writable `POINT` and `hwnd` is a live compositor window handle.
    unsafe {
        GetCursorPos(&mut pt);
        ScreenToClient(hwnd, &mut pt);
    }
    on_frames(
        PaneRect {
            x,
            y,
            width: w as u32,
            height: h as u32,
        },
        pt.x,
        pt.y,
    )
}

/// Runs `f` with this thread's DPI awareness the game window `h`'s own, so window
/// coordinates come out as the game counts them: a game that isn't DPI aware works
/// in scaled pixels, and a mouse message or cursor position in real ones would land
/// off where the player pointed.
pub(super) fn in_dpi_of<T>(h: HWND, f: impl FnOnce() -> T) -> T {
    use windows_sys::Win32::UI::HiDpi::{
        AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext,
        SetThreadDpiAwarenessContext,
    };
    // SAFETY: `h` is a valid HWND; `GetWindowDpiAwarenessContext` returns null on failure.
    let ctx = unsafe { GetWindowDpiAwarenessContext(h) };
    if ctx.is_null() {
        return f();
    }
    // SAFETY: `GetThreadDpiAwarenessContext` takes no arguments and returns this thread's context.
    let cur = unsafe { GetThreadDpiAwarenessContext() };
    // SAFETY: Both `ctx` and `cur` are non-null DPI awareness contexts when `AreDpiAwarenessContextsEqual` runs.
    if ctx == cur || (!cur.is_null() && unsafe { AreDpiAwarenessContextsEqual(ctx, cur) } != 0) {
        return f();
    }
    // SAFETY: `ctx` is a valid non-null DPI awareness context returned for `h`.
    let was = unsafe { SetThreadDpiAwarenessContext(ctx) };
    let out = f();
    if !was.is_null() {
        // SAFETY: Restores the previous non-null thread DPI awareness context.
        unsafe { SetThreadDpiAwarenessContext(was) };
    }
    out
}

/// Per-window state attached to each compositor HWND via `GWLP_USERDATA` (or borrowed
/// in `shell_win::ShellState` for the persistent primary window), eliminating
/// single-window globals so multiple monitor outputs coexist cleanly.
pub struct WindowData {
    pub(super) monitor: usize,
    pub(super) resized: AtomicBool,
    pub(super) display_changed: AtomicBool,
    pub(super) close_requested: AtomicBool,
    pub(super) click: AtomicU64,
    pub(super) cursor_dirty: AtomicBool,
    pub(super) focused_dest: [AtomicI32; 4],
    pub(super) last_move: AtomicU64,
    pub(super) stage_active: AtomicBool,
    pub(super) shell_cursor: AtomicU8,
    /// Whether an active overlay or shell owns the pointer and hides the native cursor.
    pub overlay_owns_pointer: AtomicBool,
    pub(super) idle_hide_pointer: AtomicBool,
    /// Shared lifecycle state machine for this compositor window.
    pub lifecycle: AtomicShellLifecycle,
    pub(super) labels: Mutex<Vec<(usize, PaneRect, String)>>,
}

impl WindowData {
    /// Creates fresh per-window state for `monitor`.
    pub fn new(monitor: usize) -> WindowData {
        WindowData {
            monitor,
            resized: AtomicBool::new(false),
            display_changed: AtomicBool::new(false),
            close_requested: AtomicBool::new(false),
            click: AtomicU64::new(NO_CLICK),
            cursor_dirty: AtomicBool::new(false),
            focused_dest: [const { AtomicI32::new(0) }; 4],
            last_move: AtomicU64::new(NO_CLICK),
            stage_active: AtomicBool::new(false),
            shell_cursor: AtomicU8::new(0),
            overlay_owns_pointer: AtomicBool::new(false),
            idle_hide_pointer: AtomicBool::new(false),
            lifecycle: AtomicShellLifecycle::new_session(),
            labels: Mutex::new(Vec::new()),
        }
    }
}

pub(super) fn window_data<'a>(h: HWND) -> Option<&'a WindowData> {
    // SAFETY: `GetWindowLongPtrW` reads the per-window pointer slot stored by `HostWindow`.
    let p = unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) } as *const WindowData;
    // SAFETY: When non-null, `GWLP_USERDATA` points to a live `WindowData` owned by the window
    // until `HostWindow::drop` clears the slot and frees it.
    (!p.is_null()).then(|| unsafe { &*p })
}

/// Registry of active PeerParty compositor `(hwnd, monitor)` pairs so switching focus
/// between Monitor 1 and Monitor 2's compositor windows never emits `ReleaseAll`, and
/// wheel routing can resolve any compositor HWND's monitor without reading `GWLP_USERDATA`
/// (which holds `*const ShellState` on the persistent `shell_win` HWND).
pub(super) fn compositor_hwnds() -> &'static Mutex<Vec<(usize, usize)>> {
    static HWNDS: OnceLock<Mutex<Vec<(usize, usize)>>> = OnceLock::new();
    HWNDS.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn is_peer_compositor(hwnd: usize) -> bool {
    hwnd != 0 && compositor_hwnds().lock().iter().any(|&(h, _)| h == hwnd)
}

pub(super) fn compositor_monitor(hwnd: usize) -> Option<usize> {
    (hwnd != 0)
        .then(|| {
            compositor_hwnds()
                .lock()
                .iter()
                .find_map(|&(h, m)| (h == hwnd).then_some(m))
        })
        .flatten()
}

pub(super) fn primary_compositor_hwnd() -> Option<usize> {
    compositor_hwnds()
        .lock()
        .first()
        .map(|&(h, _)| h)
        .filter(|&h| h != 0)
}

pub(super) fn extract_icon(exe: &Path, size: i32) -> HICON {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut icon: HICON = std::ptr::null_mut();
    let mut id = 0u32;
    // SAFETY: `path` is NUL-terminated UTF-16 and `&mut icon`/`&mut id` are valid out-pointers.
    let n = unsafe { PrivateExtractIconsW(path.as_ptr(), 0, size, size, &mut icon, &mut id, 1, 0) };
    if n == 0 || n == u32::MAX {
        std::ptr::null_mut()
    } else {
        icon
    }
}

/// A copy shown in a pane: its window, thumbnail, layout pane, monitor bounds, and fitted rect.
pub(super) struct Shown {
    pub(super) source: u64,
    pub(super) thumbnail: win_dwm::Thumbnail,
    pub(super) layout_pane: PaneRect,
    pub(super) bounds: MonitorBounds,
    pub(super) display_pane: PaneRect,
    pub(super) dest: PaneRect,
    pub(super) uv: [f32; 4],
    pub(super) fit: PaneFit,
    pub(super) z: u8,
    pub(super) rotation: u8,
    pub(super) aspect: peerparty_protocol::session::VirtualAspect,
    pub(super) src_size: (u32, u32),
    pub(super) adopted_at: Instant,
    pub(super) grace_retried: bool,
    /// The window draws its frames itself: its thumbnail is hidden.
    pub(super) drawn: bool,
    /// Whether this pane is currently allowed to show a DWM fallback thumbnail.
    pub(super) dwm_allowed: bool,
    /// Its window's style and extended style before it was put in its pane, given
    /// back when the session's window goes while it's still there.
    pub(super) style: (u32, u32),
}

pub(super) type PaneSurfaceEntry = (Option<Arc<RingBlock>>, Option<Arc<SharedSurface>>, bool);

/// Win32 compositor output window owning pane containment, DWM thumbnails, and GPU presentation.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent compositor window mode flags and dirty bits"
)]
pub struct HostWindow {
    /// Native Win32 handle for this compositor output window.
    pub hwnd: HWND,
    /// True when `hwnd` and `gpu` are borrowed from `shell_win`'s single persistent
    /// window rather than owned/created by `create_for_monitor`.
    pub(super) borrowed: bool,
    /// True for secondary `WS_EX_TOOLWINDOW` monitor outputs (`m > 0`).
    pub(super) is_secondary: bool,
    /// Mirror of Monitor 0's minimized state propagated into secondary outputs.
    pub(super) parent_minimized: bool,
    /// Heap-allocated per-window state stored in `GWLP_USERDATA` (or in `ShellState`
    /// when `borrowed == true`) and freed in `Drop`.
    pub(super) wdata: *mut WindowData,
    pub(super) shown: Vec<Option<Shown>>,
    /// Draws the copies' frames from their shared textures (gpu.rs).
    pub gpu: Option<Gpu>,
    /// Explicit DWM thumbnail mode (`PEERPARTY_COMPOSITOR=dwm`).
    pub(super) dwm_mode: bool,
    /// Per copy: `SharedSurface::duplicate` failed so DWM fallback is allowed.
    pub(super) surface_failed: Vec<bool>,
    /// Per copy: its ring block and textures, once its hook reported them.
    pub(super) surfaces: Vec<PaneSurfaceEntry>,
    /// Per copy: shared input mapping for GPU multi-mouse virtual cursor rendering.
    pub(super) pane_inputs: Vec<Option<Arc<peerparty_input::input_hub::InputMapping>>>,
    /// Per copy: corner toast bitmap drawn inside its pane in Layer 1.
    pub(super) pane_toasts: Vec<Option<Arc<crate::gpu::PaneToast>>>,
    pub(super) pane_huds: Vec<Option<Arc<crate::gpu::PaneToast>>>,
    pub(super) hidden_for_minimize: bool,
    pub(super) icon_big: HICON,
    pub(super) icon_small: HICON,
    /// Where the mouse last was over each copy's pane, on screen as that game counts
    /// it (`cursor_for`).
    pub(super) cursor_screen: Vec<Option<(i32, i32)>>,
    /// Last coalesced `WM_MOUSEMOVE` sequence posted to each copy, and when.
    pub(super) last_move_posted: Vec<u32>,
    pub(super) last_move_at: Vec<Instant>,
    /// The real cursor is kept inside this copy's pane (`confine`).
    pub(super) confined: Option<usize>,
    /// Each copy's display pane, fit, z, rotation, and virtual aspect, as `show`/`preview_pane`
    /// last saw them (whether or not its window is known yet).
    pub(super) display: Vec<(
        PaneRect,
        PaneFit,
        u8,
        u8,
        peerparty_protocol::session::VirtualAspect,
    )>,
    /// Keys and buttons down in a game window, where (and how) they went.
    pub(super) pressed: Vec<(Held, isize, LPARAM)>,
    /// What changed in each copy's pane, for its log (`take_notes`).
    pub notes: Vec<(usize, String)>,
    /// Whether CAS sharpening is enabled for upscaled panes.
    pub(super) upscale: bool,
    /// When the copies' dialog boxes were last looked for (`place_dialogs`).
    pub(super) dialogs_checked: Option<Instant>,
    /// The dialog boxes put over their panes, already said in the copies' logs.
    pub(super) dialogs: Vec<usize>,
    /// How often the session's window went under a dialog box (the first few logged).
    pub(super) dialogs_sunk: u32,
    /// A copy's window in front that isn't its pane's (`keep_session_next`), the copy,
    /// and when it was last seen there.
    pub(super) copy_front: Option<(usize, usize, Instant)>,
    /// When the session's window last went under a copy's window in front.
    pub(super) docked_at: Option<Instant>,
    /// How often it went under one, and took the foreground back (the first few logged).
    pub(super) docked: u32,
    pub(super) reclaimed: u32,
    /// Current stage zoom transform applied to DWM fallback thumbnails as well as GPU panes.
    pub(super) stage_transform: Option<crate::gpu::StageTransform>,
    /// True when local pane geometry, surfaces, inputs, toasts, HUDs, or upscale changed
    /// since the last `push_panes()`.
    pub(super) panes_dirty: bool,
    /// True when inputs affecting DirectComposition transparency (`labels`, `drawn`,
    /// `dwm_allowed`, `thumbnail`, `surface_failed`, or surface presence) changed since
    /// the last `sync_transparency()`.
    pub(super) transparency_dirty: bool,
    /// Last `Gpu::state_rev()` observed by `push_panes()`.
    pub(super) last_gpu_state_rev: u64,
    /// Signature of the last inputs to `label_panes()`, to skip per-tick allocations when unchanged.
    pub(super) last_label_sig: u64,
    /// Last foreground HWND observed by `maintain()`, used to trigger immediate Z-order checks.
    pub(super) last_fg: usize,
    /// Last time `maintain()` ran a periodic Z-order check (`is_above`) on game windows.
    pub(super) zorder_checked_at: Option<Instant>,
    /// Reusable scratch buffers for `place_dialogs()` and `push_panes()` avoiding per-poll allocations.
    pub(super) active_pids_scratch: Vec<u32>,
    pub(super) alive_dialogs_scratch: Vec<(usize, usize)>,
    pub(super) changed_updates_scratch: Vec<(usize, PaneRect, (u32, u32))>,
    /// Last applied `ClipCursor` screen rect and timestamp to skip redundant syscalls.
    pub(super) last_clip: Option<(windows_sys::Win32::Foundation::RECT, Instant)>,
    /// Last `(shape, shape_gen)` and `CURSOR_KEY_EPOCH` observed by `update_pointer()`.
    pub(super) last_cursor_key: (u64, u32),
    pub(super) last_cursor_epoch: u64,
}

impl HostWindow {
    pub(super) fn data(&self) -> &WindowData {
        // SAFETY: `self.wdata` is allocated in `attach_persistent`/`create_for_monitor` and only
        // freed in `HostWindow::drop` after clearing `GWLP_USERDATA` or restoring `shell_win`.
        unsafe { &*self.wdata }
    }
}
