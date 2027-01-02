//! Extended Xbox / GIP controllers through `Windows.Gaming.Input.Gamepad`.
//!
//! XInput caps out at 4 slots (`0..3`). `Windows.Gaming.Input` enumerates every connected
//! Xbox / GIP controller (8+ simultaneously) and reads its buttons, triggers, and sticks.
//! In split-screen sessions where each copy runs in its own process and only reads XInput
//! slot 0 through PeerParty's hook, controllers #5+ route cleanly as virtual XInput pads.
//!
//! Loaded dynamically from System32 (`combase.dll`, `LOAD_LIBRARY_SEARCH_SYSTEM32`) so
//! `peerparty.exe` takes no DLL from its own folder. Polled on a dedicated MTA thread
//! stopped cleanly when dropped.

use peerparty_base::sync::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;

use crate::pad_types::{
    BACK, DOWN, EAST, LB, LEFT, LSTICK, NORTH, RB, RIGHT, RSTICK, SOUTH, START, State, UP, WEST,
};

/// Maximum number of WGI gamepads read at once (matches `MAX_PANES`).
pub const MAX_WGI_PADS: usize = 16;

/// One controller reported by `Windows.Gaming.Input.Gamepad`.
#[derive(Clone, Debug, PartialEq)]
pub struct WgiPad {
    /// Stable 64-bit device identifier (FNV-1a of `NonRoamableId`, else vendor/product/ordinal).
    pub id: u64,
    /// USB Vendor ID (0 if unavailable).
    pub vid: u16,
    /// USB Product ID (0 if unavailable).
    pub pid: u16,
    /// Display name from `IRawGameController2::DisplayName` (empty if unavailable).
    pub product: Arc<str>,
    /// Latest polled button, trigger, and stick state.
    pub state: State,
}

/// Converts a 64-byte `Windows.Gaming.Input.GamepadReading` into `pad::State`.
/// Layout: `u64 Timestamp` (0), `u32 Buttons` (8), 4B pad (12), `f64 LeftTrigger` (16),
/// `f64 RightTrigger` (24), `f64 LeftThumbstickX` (32), `f64 LeftThumbstickY` (40),
/// `f64 RightThumbstickX` (48), `f64 RightThumbstickY` (56).
pub fn parse_reading(buf: &[u8; 64]) -> State {
    let wgi = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let f = |at: usize, lo: f32, hi: f32| {
        let bytes: [u8; 8] = buf
            .get(at..at + 8)
            .and_then(|s| s.try_into().ok())
            .unwrap_or([0; 8]);
        let v = f64::from_le_bytes(bytes) as f32;
        if v.is_nan() { 0.0 } else { v.clamp(lo, hi) }
    };
    State {
        buttons: logical_buttons(wgi),
        lt: f(16, 0.0, 1.0),
        rt: f(24, 0.0, 1.0),
        lx: f(32, -1.0, 1.0),
        ly: f(40, -1.0, 1.0),
        rx: f(48, -1.0, 1.0),
        ry: f(56, -1.0, 1.0),
    }
}

/// Converts `Windows.Gaming.Input.GamepadButtons` into `pad.rs`'s logical button bits.
pub fn logical_buttons(wgi: u32) -> u32 {
    const MAP: [(u32, u32); 14] = [
        (0x0001, START),  // Menu
        (0x0002, BACK),   // View
        (0x0004, SOUTH),  // A
        (0x0008, EAST),   // B
        (0x0010, WEST),   // X
        (0x0020, NORTH),  // Y
        (0x0040, UP),     // DPadUp
        (0x0080, DOWN),   // DPadDown
        (0x0100, LEFT),   // DPadLeft
        (0x0200, RIGHT),  // DPadRight
        (0x0400, LB),     // LeftShoulder
        (0x0800, RB),     // RightShoulder
        (0x1000, LSTICK), // LeftThumbstick
        (0x2000, RSTICK), // RightThumbstick
    ];
    MAP.iter()
        .filter(|(w, _)| wgi & w != 0)
        .fold(0, |acc, (_, l)| acc | l)
}

/// Stable 64-bit FNV-1a hash for a WGI device id string (never 0).
pub fn stable_id(non_roamable_id: &str, vid: u16, pid: u16, ordinal: usize) -> u64 {
    peerparty_protocol::input_shm::wgi_stable_id(non_roamable_id, vid, pid, ordinal)
}

/// Background reader for `Windows.Gaming.Input.Gamepad`.
pub struct WgiPads {
    list: Arc<Mutex<Arc<Vec<WgiPad>>>>,
    generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    #[cfg(windows)]
    wake: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl WgiPads {
    /// Starts the background `Windows.Gaming.Input` reader thread (no-op off Windows).
    #[cfg(windows)]
    pub fn start() -> WgiPads {
        let list = Arc::new(Mutex::new(Arc::new(Vec::new())));
        let generation = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let (l, g, s, w) = (list.clone(), generation.clone(), stop.clone(), wake.clone());
        let thread = match std::thread::Builder::new()
            .name("peerparty-wgi-pads".into())
            .spawn(move || win::run(l, g, s, w))
        {
            Ok(h) => Some(h),
            Err(e) => {
                peerparty_rt::logging::shell_note(&format!(
                    "wgi_pads: failed to spawn reader thread: {e}"
                ));
                None
            }
        };
        WgiPads {
            list,
            generation,
            stop,
            wake,
            thread,
        }
    }

    /// Starts a no-op reader on non-Windows targets.
    #[cfg(not(windows))]
    pub fn start() -> WgiPads {
        WgiPads {
            list: Arc::new(Mutex::new(Arc::new(Vec::new()))),
            generation: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }

    /// Empty reader with no background thread (used in unit tests).
    #[cfg(test)]
    pub fn empty() -> WgiPads {
        WgiPads {
            list: Arc::new(Mutex::new(Arc::new(Vec::new()))),
            generation: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            #[cfg(windows)]
            wake: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            thread: None,
        }
    }

    /// Injects synthetic WGI gamepads in unit tests.
    #[cfg(test)]
    pub fn set_fake(&self, pads: Vec<WgiPad>) {
        *self.list.lock() = Arc::new(pads);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Latest snapshot of connected WGI gamepads.
    pub fn snapshot(&self) -> Vec<WgiPad> {
        (**self.list.lock()).clone()
    }

    /// Returns a shared snapshot only when the reader thread has published a newer
    /// generation since `*last_gen`, skipping the mutex lock and `Vec` clone on unchanged ticks.
    pub fn snapshot_if_changed(&self, last_gen: &mut u64) -> Option<Arc<Vec<WgiPad>>> {
        let gen_now = self.generation.load(Ordering::Acquire);
        if gen_now == *last_gen {
            return None;
        }
        *last_gen = gen_now;
        Some(Arc::clone(&self.list.lock()))
    }
}

impl Drop for WgiPads {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(windows)]
        {
            let (lock, cv) = &*self.wake;
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stopped = true;
            cv.notify_all();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(windows)]
mod win {
    use peerparty_base::sync::Mutex;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };

    use super::{MAX_WGI_PADS, WgiPad, parse_reading, stable_id};

    const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> [u8; 16] {
        let (a, b, c) = (d1.to_le_bytes(), d2.to_le_bytes(), d3.to_le_bytes());
        [
            a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d4[0], d4[1], d4[2], d4[3], d4[4],
            d4[5], d4[6], d4[7],
        ]
    }

    const IID_GAMEPAD_STATICS: [u8; 16] = guid(
        0x8BBCE529,
        0xD49C,
        0x39E9,
        [0x95, 0x60, 0xE4, 0x7D, 0xDE, 0x96, 0xB7, 0xC8],
    );
    const IID_RAW_STATICS: [u8; 16] = guid(
        0xEB8D0792,
        0xE95A,
        0x4B19,
        [0xAF, 0xC7, 0x0A, 0x59, 0xF8, 0xBF, 0x75, 0x9E],
    );
    const IID_IGAME_CONTROLLER: [u8; 16] = guid(
        0x1BAF6522,
        0x5F64,
        0x42C5,
        [0x82, 0x67, 0xB9, 0xFE, 0x22, 0x15, 0xBF, 0xBD],
    );
    const IID_IRAW_GAME_CONTROLLER2: [u8; 16] = guid(
        0x43C0C035,
        0xBB73,
        0x4756,
        [0xA7, 0x87, 0x3E, 0xD6, 0xBE, 0xA6, 0x17, 0xBD],
    );

    type RoInit = unsafe extern "system" fn(i32) -> i32;
    type RoUninit = unsafe extern "system" fn();
    type WinCreateString = unsafe extern "system" fn(*const u16, u32, *mut usize) -> i32;
    type WinDeleteString = unsafe extern "system" fn(usize) -> i32;
    type WinGetStringRawBuffer = unsafe extern "system" fn(usize, *mut u32) -> *const u16;
    type RoGetFactory = unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32;

    struct ComBase {
        module: HMODULE,
        init: RoInit,
        uninit: RoUninit,
        create_string: WinCreateString,
        delete_string: WinDeleteString,
        raw_buffer: WinGetStringRawBuffer,
        factory: RoGetFactory,
    }

    impl Drop for ComBase {
        fn drop(&mut self) {
            if !self.module.is_null() {
                // SAFETY: `self.module` is a live `combase.dll` handle uniquely owned by `ComBase`.
                unsafe {
                    FreeLibrary(self.module);
                }
            }
        }
    }

    impl ComBase {
        fn load() -> Option<ComBase> {
            let wide: Vec<u16> = "combase.dll".encode_utf16().chain(Some(0)).collect();
            // SAFETY: `wide` is NUL-terminated UTF-16 and restricts lookup to System32.
            let m = unsafe {
                LoadLibraryExW(
                    wide.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if m.is_null() {
                return None;
            }
            let load_syms = || {
                let sym = |name: &std::ffi::CStr| {
                    // SAFETY: `m` is a valid module handle from `LoadLibraryExW` and `name` is NUL-terminated.
                    unsafe { GetProcAddress(m, name.as_ptr().cast()) }
                };
                let init_p = sym(c"RoInitialize")?;
                let uninit_p = sym(c"RoUninitialize")?;
                let create_p = sym(c"WindowsCreateString")?;
                let delete_p = sym(c"WindowsDeleteString")?;
                let raw_buf_p = sym(c"WindowsGetStringRawBuffer")?;
                let factory_p = sym(c"RoGetActivationFactory")?;
                Some((init_p, uninit_p, create_p, delete_p, raw_buf_p, factory_p))
            };
            let Some((init_p, uninit_p, create_p, delete_p, raw_buf_p, factory_p)) = load_syms()
            else {
                // SAFETY: `m` was loaded above and symbol lookup failed, so release the handle.
                unsafe {
                    FreeLibrary(m);
                }
                return None;
            };
            Some(ComBase {
                module: m,
                // SAFETY: `RoInitialize` matches the `RoInit` ABI.
                init: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, RoInit>(init_p)
                },
                // SAFETY: `RoUninitialize` matches the `RoUninit` ABI.
                uninit: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, RoUninit>(uninit_p)
                },
                // SAFETY: `WindowsCreateString` matches the `WinCreateString` ABI.
                create_string: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, WinCreateString>(
                        create_p,
                    )
                },
                // SAFETY: `WindowsDeleteString` matches the `WinDeleteString` ABI.
                delete_string: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, WinDeleteString>(
                        delete_p,
                    )
                },
                // SAFETY: `WindowsGetStringRawBuffer` matches the `WinGetStringRawBuffer` ABI.
                raw_buffer: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, WinGetStringRawBuffer>(
                        raw_buf_p,
                    )
                },
                // SAFETY: `RoGetActivationFactory` matches the `RoGetFactory` ABI.
                factory: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, RoGetFactory>(
                        factory_p,
                    )
                },
            })
        }

        unsafe fn statics(&self, class: &str, iid: &[u8; 16]) -> usize {
            let wide: Vec<u16> = class.encode_utf16().collect();
            let mut hs = 0usize;
            // SAFETY: `wide` has `wide.len()` UTF-16 code units and `hs` is a valid out-pointer.
            let cr = unsafe { (self.create_string)(wide.as_ptr(), wide.len() as u32, &mut hs) };
            if cr < 0 {
                return 0;
            }
            let mut out = 0usize;
            // SAFETY: `hs` is a valid HSTRING created above, `iid` points to 16 bytes, `out` is valid.
            let hr = unsafe { (self.factory)(hs, iid, &mut out) };
            // SAFETY: `hs` is owned by this function and released exactly once.
            unsafe { (self.delete_string)(hs) };
            if hr < 0 { 0 } else { out }
        }

        unsafe fn take_hstring(&self, hs: usize) -> String {
            if hs == 0 {
                return String::new();
            }
            let mut len = 0u32;
            // SAFETY: `hs` is a valid HSTRING and `len` is a valid out-pointer.
            let ptr = unsafe { (self.raw_buffer)(hs, &mut len) };
            let s = if !ptr.is_null() && len > 0 {
                // SAFETY: `WindowsGetStringRawBuffer` guarantees `ptr` is valid for `len` u16 elements while `hs` is alive.
                let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
                String::from_utf16_lossy(slice)
            } else {
                String::new()
            };
            // SAFETY: Caller transfers ownership of `hs` to `take_hstring`.
            unsafe { (self.delete_string)(hs) };
            s
        }
    }

    unsafe fn slot(obj: usize, i: usize) -> usize {
        // SAFETY: Caller guarantees `obj` is a live COM interface pointer with vtable index `i` in bounds.
        unsafe { *(*(obj as *const *const usize)).add(i) }
    }

    unsafe fn release(obj: usize) {
        if obj != 0 {
            // SAFETY: `IUnknown::Release` is vtable slot 2 for every COM interface.
            let f: unsafe extern "system" fn(usize) -> u32 =
                unsafe { std::mem::transmute(slot(obj, 2)) };
            // SAFETY: Caller transfers one refcount of `obj` to `release`.
            unsafe { f(obj) };
        }
    }

    unsafe fn query_interface(obj: usize, iid: &[u8; 16]) -> usize {
        if obj == 0 {
            return 0;
        }
        // SAFETY: `IUnknown::QueryInterface` is vtable slot 0 for every COM interface.
        let qi: unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32 =
            unsafe { std::mem::transmute(slot(obj, 0)) };
        let mut out = 0usize;
        // SAFETY: `obj` is a valid COM pointer, `iid` is 16 bytes, `out` is a valid out-pointer.
        let hr = unsafe { qi(obj, iid, &mut out) };
        if hr >= 0 { out } else { 0 }
    }

    /// Reads `(vid, pid, non_roamable_id, display_name)` for a `Gamepad` via
    /// `RawGameController::FromGameController` + `IRawGameController2`.
    unsafe fn raw_meta(
        com: &ComBase,
        raw_statics: usize,
        gamepad: usize,
    ) -> (u16, u16, String, String) {
        if raw_statics == 0 || gamepad == 0 {
            return (0, 0, String::new(), String::new());
        }
        // SAFETY: `gamepad` is a live `IGamepad` COM object.
        let gc = unsafe { query_interface(gamepad, &IID_IGAME_CONTROLLER) };
        if gc == 0 {
            return (0, 0, String::new(), String::new());
        }
        // IRawGameControllerStatics::FromGameController is vtable slot 11.
        // SAFETY: `raw_statics` is a live `IRawGameControllerStatics` COM object.
        let from_gc: unsafe extern "system" fn(usize, usize, *mut usize) -> i32 =
            unsafe { std::mem::transmute(slot(raw_statics, 11)) };
        let mut raw = 0usize;
        // SAFETY: `raw_statics` and `gc` are live COM pointers and `raw` is a valid out-pointer.
        let hr = unsafe { from_gc(raw_statics, gc, &mut raw) };
        // SAFETY: `gc` was returned by `query_interface` and is released once here.
        unsafe { release(gc) };
        if hr < 0 || raw == 0 {
            return (0, 0, String::new(), String::new());
        }
        // SAFETY: `IRawGameController::get_HardwareProductId` is vtable slot 9.
        let get_pid: unsafe extern "system" fn(usize, *mut u16) -> i32 =
            unsafe { std::mem::transmute(slot(raw, 9)) };
        // SAFETY: `IRawGameController::get_HardwareVendorId` is vtable slot 10.
        let get_vid: unsafe extern "system" fn(usize, *mut u16) -> i32 =
            unsafe { std::mem::transmute(slot(raw, 10)) };
        let (mut vid, mut pid) = (0u16, 0u16);
        // SAFETY: `raw` is live and `vid`/`pid` are valid out-pointers.
        let _ = unsafe { get_vid(raw, &mut vid) };
        // SAFETY: `raw` is live and `pid` is a valid out-pointer.
        let _ = unsafe { get_pid(raw, &mut pid) };
        let mut non_roamable = String::new();
        let mut display = String::new();
        // SAFETY: `raw` is a live `IRawGameController` COM object.
        let raw2 = unsafe { query_interface(raw, &IID_IRAW_GAME_CONTROLLER2) };
        if raw2 != 0 {
            // SAFETY: `IRawGameController2::get_NonRoamableId` is vtable slot 7.
            let get_id: unsafe extern "system" fn(usize, *mut usize) -> i32 =
                unsafe { std::mem::transmute(slot(raw2, 7)) };
            // SAFETY: `IRawGameController2::get_DisplayName` is vtable slot 8.
            let get_name: unsafe extern "system" fn(usize, *mut usize) -> i32 =
                unsafe { std::mem::transmute(slot(raw2, 8)) };
            let mut hs = 0usize;
            // SAFETY: `raw2` is live and `hs` is a valid out-pointer.
            let hr_id = unsafe { get_id(raw2, &mut hs) };
            if hr_id >= 0 {
                // SAFETY: `get_id` succeeded and transferred ownership of `hs` to caller.
                non_roamable = unsafe { com.take_hstring(hs) };
            }
            let mut hs_name = 0usize;
            // SAFETY: `raw2` is live and `hs_name` is a valid out-pointer.
            let hr_name = unsafe { get_name(raw2, &mut hs_name) };
            if hr_name >= 0 {
                // SAFETY: `get_name` succeeded and transferred ownership of `hs_name` to caller.
                display = unsafe { com.take_hstring(hs_name) };
            }
            // SAFETY: `raw2` was returned by `query_interface` and is released once here.
            unsafe { release(raw2) };
        }
        // SAFETY: `raw` was returned by `from_gc` and is released once here.
        unsafe { release(raw) };
        let trimmed = display.trim();
        let display = if trimmed.len() == display.len() {
            display
        } else {
            trimmed.to_string()
        };
        (vid, pid, non_roamable, display)
    }

    pub(super) fn run(
        list: Arc<Mutex<Arc<Vec<WgiPad>>>>,
        generation: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
        wake: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    ) {
        let Some(com) = ComBase::load() else { return };
        // RO_INIT_MULTITHREADED (1).
        // SAFETY: Initializes WinRT MTA on this dedicated thread; matched by `com.uninit` below.
        let inited = unsafe { (com.init)(1) } >= 0;
        // SAFETY: `com` is initialized and IIDs match the requested WinRT activation factories.
        let gp_statics =
            unsafe { com.statics("Windows.Gaming.Input.Gamepad", &IID_GAMEPAD_STATICS) };
        // SAFETY: `com` is initialized and IIDs match the requested WinRT activation factories.
        let raw_statics =
            unsafe { com.statics("Windows.Gaming.Input.RawGameController", &IID_RAW_STATICS) };
        if gp_statics != 0 {
            // IGamepadStatics::get_Gamepads is slot 10.
            // SAFETY: `gp_statics` is a live `IGamepadStatics` COM object.
            let get_gamepads: unsafe extern "system" fn(usize, *mut usize) -> i32 =
                unsafe { std::mem::transmute(slot(gp_statics, 10)) };
            // Holds one owned COM refcount so the allocator cannot reuse a cached address
            // while an entry lives in `meta_cache`.
            struct ComRef(usize);
            impl Drop for ComRef {
                fn drop(&mut self) {
                    // SAFETY: `ComRef` uniquely owns one COM refcount and is dropped before `com.uninit`.
                    unsafe { release(self.0) };
                }
            }
            struct CachedMeta {
                _com_ref: ComRef,
                vid: u16,
                pid: u16,
                id: u64,
                product: Arc<str>,
            }
            // Cache `(vid, pid, non_roamable_id, product)` per live refcounted COM pointer so we
            // don't call `FromGameController` + `HSTRING` allocations on every poll tick, and
            // cannot observe ABA pointer reuse after a disconnect/reconnect.
            let mut meta_cache: std::collections::HashMap<usize, CachedMeta> =
                std::collections::HashMap::new();
            let mut seen_ptrs: Vec<usize> = Vec::with_capacity(MAX_WGI_PADS);
            let mut prev_seen_ptrs: Vec<usize> = Vec::with_capacity(MAX_WGI_PADS);
            let mut out: Vec<WgiPad> = Vec::with_capacity(MAX_WGI_PADS);
            let mut prev_out: Vec<WgiPad> = Vec::with_capacity(MAX_WGI_PADS);
            let mut last_was_empty = true;
            while !stop.load(Ordering::Acquire) {
                out.clear();
                seen_ptrs.clear();
                let mut view = 0usize;
                // SAFETY: `gp_statics` is live and `view` is a valid out-pointer.
                let hr_view = unsafe { get_gamepads(gp_statics, &mut view) };
                if hr_view >= 0 && view != 0 {
                    // SAFETY: `IVectorView::get_Size` is vtable slot 7.
                    let get_size: unsafe extern "system" fn(usize, *mut u32) -> i32 =
                        unsafe { std::mem::transmute(slot(view, 7)) };
                    // SAFETY: `IVectorView::GetAt` is vtable slot 6.
                    let get_at: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
                        unsafe { std::mem::transmute(slot(view, 6)) };
                    let mut n = 0u32;
                    // SAFETY: `view` is live and `n` is a valid out-pointer.
                    let hr_size = unsafe { get_size(view, &mut n) };
                    if hr_size >= 0 {
                        let count = (n as usize).min(MAX_WGI_PADS);
                        out.reserve(count);
                        for idx in 0..count {
                            let mut gp = 0usize;
                            // SAFETY: `view` is live, `idx < n`, and `gp` is a valid out-pointer.
                            let hr_at = unsafe { get_at(view, idx as u32, &mut gp) };
                            if hr_at < 0 || gp == 0 {
                                continue;
                            }
                            seen_ptrs.push(gp);
                            let mut owned = true;
                            // SAFETY: `IGamepad::GetCurrentReading` is vtable slot 8.
                            let read_fn: unsafe extern "system" fn(usize, *mut [u8; 64]) -> i32 =
                                unsafe { std::mem::transmute(slot(gp, 8)) };
                            let mut buf = [0u8; 64];
                            // SAFETY: `gp` is live and `buf` matches the 64-byte `GamepadReading` layout.
                            let hr_read = unsafe { read_fn(gp, &mut buf) };
                            if hr_read >= 0 {
                                let (vid, pid, id, product) =
                                    if let Some(cached) = meta_cache.get(&gp) {
                                        (cached.vid, cached.pid, cached.id, cached.product.clone())
                                    } else {
                                        // SAFETY: `raw_statics` is either 0 or live, and `gp` is live.
                                        let (v, p, nrid, prod) =
                                            unsafe { raw_meta(&com, raw_statics, gp) };
                                        let prod: Arc<str> = Arc::from(prod);
                                        let id = stable_id(&nrid, v, p, idx);
                                        if v != 0 || p != 0 || !nrid.is_empty() {
                                            // Transfer `get_at`'s owned refcount into `meta_cache`.
                                            meta_cache.insert(
                                                gp,
                                                CachedMeta {
                                                    _com_ref: ComRef(gp),
                                                    vid: v,
                                                    pid: p,
                                                    id,
                                                    product: prod.clone(),
                                                },
                                            );
                                            owned = false;
                                        }
                                        (v, p, id, prod)
                                    };
                                out.push(WgiPad {
                                    id,
                                    vid,
                                    pid,
                                    product,
                                    state: parse_reading(&buf),
                                });
                            }
                            if owned {
                                // SAFETY: `gp` was returned by `get_at` and was not transferred to `meta_cache`.
                                unsafe { release(gp) };
                            }
                        }
                    }
                    // SAFETY: `view` was returned by `get_gamepads` and is released once here.
                    unsafe { release(view) };
                }
                if seen_ptrs != prev_seen_ptrs {
                    meta_cache.retain(|k, _| seen_ptrs.contains(k));
                    prev_seen_ptrs.clear();
                    prev_seen_ptrs.extend_from_slice(&seen_ptrs);
                }
                let pad_count = out.len();
                let is_empty = pad_count == 0;
                let changed = if is_empty {
                    !last_was_empty
                } else {
                    last_was_empty || super::pads_changed_quantized(&prev_out, &out)
                };
                if changed {
                    let snap = Arc::new(out.clone());
                    *list.lock() = snap;
                    generation.fetch_add(1, Ordering::Release);
                    last_was_empty = is_empty;
                    std::mem::swap(&mut prev_out, &mut out);
                }
                // Poll at 250 Hz only when >4 Xbox/GIP pads are active (XInput covers 0..4
                // with 0 ms latency); 20 Hz when 1..=4 pads exist, 4 Hz when idle.
                let sleep_ms = if pad_count > 4 {
                    4
                } else if pad_count > 0 {
                    50
                } else {
                    250
                };
                let (lock, cv) = &*wake;
                let stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
                let _ = cv.wait_timeout_while(stopped, Duration::from_millis(sleep_ms), |s| !*s);
            }
            // Drop cached COM refs while WinRT MTA is still initialized.
            drop(meta_cache);
        }
        // SAFETY: `raw_statics` and `gp_statics` are 0 or live factories owned by this thread,
        // and `uninit` is called only if `com.init` succeeded.
        unsafe {
            release(raw_statics);
            release(gp_statics);
            if inited {
                (com.uninit)();
            }
        }
    }
}

#[cfg(any(windows, test))]
fn pads_changed_quantized(prev: &[WgiPad], next: &[WgiPad]) -> bool {
    if prev.len() != next.len() {
        return true;
    }
    prev.iter().zip(next.iter()).any(|(a, b)| {
        a.id != b.id
            || a.vid != b.vid
            || a.pid != b.pid
            || a.product != b.product
            || crate::pad_common::quantized_state(a.state)
                != crate::pad_common::quantized_state(b.state)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_pad(id: u64, product: &str, state: State) -> WgiPad {
        WgiPad {
            id,
            vid: 0x045E,
            pid: 0x0B12,
            product: Arc::from(product),
            state,
        }
    }

    #[test]
    fn pads_changed_quantized_ignores_sub_lsb_stick_jitter() {
        let base = State {
            lx: 0.0,
            ly: 0.0,
            rx: 0.25,
            ry: -0.25,
            ..Default::default()
        };
        // ~0.01% stick jitter is smaller than 1/2048 step (12-bit quantized).
        let jitter = State {
            lx: 0.0001,
            ly: -0.0001,
            rx: 0.25005,
            ry: -0.25005,
            ..Default::default()
        };
        let prev = vec![mk_pad(1, "Pad A", base)];
        let next = vec![mk_pad(1, "Pad A", jitter)];
        assert!(!pads_changed_quantized(&prev, &next));
    }

    #[test]
    fn pads_changed_quantized_detects_real_state_and_metadata_changes() {
        let base = mk_pad(1, "Pad A", State::default());
        assert!(pads_changed_quantized(
            std::slice::from_ref(&base),
            &[mk_pad(
                1,
                "Pad A",
                State {
                    buttons: SOUTH,
                    ..Default::default()
                }
            )]
        ));
        assert!(pads_changed_quantized(
            std::slice::from_ref(&base),
            &[mk_pad(
                1,
                "Pad A",
                State {
                    lx: 0.01,
                    ..Default::default()
                }
            )]
        ));
        assert!(pads_changed_quantized(
            std::slice::from_ref(&base),
            &[mk_pad(
                1,
                "Pad A",
                State {
                    lt: 0.02,
                    ..Default::default()
                }
            )]
        ));
        assert!(pads_changed_quantized(
            std::slice::from_ref(&base),
            &[mk_pad(1, "Pad B", State::default())]
        ));
        assert!(pads_changed_quantized(
            std::slice::from_ref(&base),
            &[base.clone(), mk_pad(2, "Pad B", State::default())]
        ));
        assert!(pads_changed_quantized(&[base], &[]));
    }

    #[test]
    fn wgi_reading_decodes_buttons_triggers_and_sticks() {
        let mut buf = [0u8; 64];
        // A (0x0004) + Menu (0x0001) + DPadRight (0x0200) + LeftShoulder (0x0400) + RightThumbstick (0x2000).
        let btns: u32 = 0x0004 | 0x0001 | 0x0200 | 0x0400 | 0x2000;
        buf[8..12].copy_from_slice(&btns.to_le_bytes());
        buf[16..24].copy_from_slice(&0.75f64.to_le_bytes());
        buf[24..32].copy_from_slice(&1.0f64.to_le_bytes());
        buf[32..40].copy_from_slice(&(-0.5f64).to_le_bytes());
        buf[40..48].copy_from_slice(&0.8f64.to_le_bytes());
        buf[48..56].copy_from_slice(&0.25f64.to_le_bytes());
        buf[56..64].copy_from_slice(&(-1.0f64).to_le_bytes());
        let s = parse_reading(&buf);
        assert_eq!(s.buttons, SOUTH | START | RIGHT | LB | RSTICK);
        assert!((s.lt - 0.75).abs() < 0.01 && (s.rt - 1.0).abs() < 0.01);
        assert!((s.lx + 0.5).abs() < 0.01 && (s.ly - 0.8).abs() < 0.01);
        assert!((s.rx - 0.25).abs() < 0.01 && (s.ry + 1.0).abs() < 0.01);
    }

    #[test]
    fn wgi_reading_sanitizes_nan_and_infinite_axes() {
        let mut buf = [0u8; 64];
        buf[16..24].copy_from_slice(&f64::NAN.to_le_bytes());
        buf[24..32].copy_from_slice(&f64::INFINITY.to_le_bytes());
        buf[32..40].copy_from_slice(&f64::NAN.to_le_bytes());
        buf[40..48].copy_from_slice(&f64::NEG_INFINITY.to_le_bytes());
        buf[48..56].copy_from_slice(&f64::INFINITY.to_le_bytes());
        buf[56..64].copy_from_slice(&f64::NAN.to_le_bytes());
        let s = parse_reading(&buf);
        assert_eq!(s.lt, 0.0);
        assert_eq!(s.rt, 1.0);
        assert_eq!(s.lx, 0.0);
        assert_eq!(s.ly, -1.0);
        assert_eq!(s.rx, 1.0);
        assert_eq!(s.ry, 0.0);
        assert_eq!(s, s, "sanitized state must be reflexive for change checks");
    }

    #[test]
    fn stable_id_is_deterministic_and_nonzero() {
        let a = stable_id("HID#VID_045E&PID_0B12#1234", 0x045E, 0x0B12, 0);
        let b = stable_id("HID#VID_045E&PID_0B12#1234", 0x045E, 0x0B12, 4);
        let c = stable_id("HID#VID_045E&PID_0B12#5678", 0x045E, 0x0B12, 0);
        assert_ne!(a, 0);
        assert_eq!(a, b, "non-roamable id stays stable across enumerations");
        assert_ne!(a, c);
        let o0 = stable_id("", 0x045E, 0x0B12, 0);
        let o1 = stable_id("", 0x045E, 0x0B12, 1);
        assert_ne!(o0, 0);
        assert_ne!(o0, o1);
    }
}
