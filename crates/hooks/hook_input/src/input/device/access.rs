//! HID open refusal, handle tracking, device placement, KB/M key caching, and
//! `cfgmgr32` interface enumeration.

use super::*;

/// Whether the game's open of `path` (NUL-terminated or not) fails: in a split-screen
/// copy, another player's game controller isn't there for it. Called from every
/// CreateFile; a path that isn't a HID device's costs a comparison.
pub(crate) fn refuse_open(path: &[u16]) -> bool {
    if !super::super::shm::attached()
        || !is_hid_path(path)
        || super::super::in_xinput()
        || is_winexinput_path(path)
        || is_wine_xinput_thread()
        || ASKING.with(Cell::get)
    {
        return false;
    }
    // While the overlay has the controllers too (`topology`): opened then, another
    // player's controller became the game's, and was gone when the overlay closed.
    let super::super::Policy::Virtual(snap) = super::super::topology() else {
        return false;
    };
    // Never exempt uncorrelated `&IG_` paths (`hid_key == 0`): XInput's own DLL opens
    // already pass through via `super::super::in_xinput()` above, while a game opening `&IG_`
    // directly (HIDAPI / Raw Input) when `hid_key == 0` would otherwise see every
    // connected XInput controller in every split-screen copy.
    let mut path: Vec<u16> = path.iter().copied().take_while(|c| *c != 0).collect();
    path.push(0);
    let known = super::super::lock_state(&STATE.paths, "device::paths")
        .iter()
        .find(|(p, _, _)| *p == path)
        .map(|(_, d, r)| (*d, *r));
    let (d, prev_refused) = match known {
        Some((d, r)) => (d, r),
        None => {
            let d = of_path(&path);
            let mut paths = super::super::lock_state(&STATE.paths, "device::paths");
            if paths.len() >= 64 {
                paths.pop_front();
            }
            paths.push_back((path.clone(), d, None));
            (d, None)
        }
    };
    let Some(d) = d else { return false };
    if d.controller {
        STATE.game_opens_pads.store(true, Ordering::Relaxed);
    }
    let standby_anchor =
        is_others(&d, &snap) && d.placed() && is_standby_anchor_path(&path, &d, &snap);
    let refuse = is_others(&d, &snap) && d.placed() && !standby_anchor;
    if d.controller && prev_refused != Some(refuse) {
        if let Some(entry) = super::super::lock_state(&STATE.paths, "device::paths")
            .iter_mut()
            .find(|(p, _, _)| *p == path)
        {
            entry.2 = Some(refuse);
        }
        let what = if refuse {
            "another player's controller: not there for this copy"
        } else if standby_anchor {
            "cloaked &IG_ standby anchor: as it is (reads at rest until a controller claims this seat)"
        } else {
            "this copy's own controller: as it is"
        };
        log!(
            "input: the game opens HID {:04x}:{:04x}, {what}",
            d.vid,
            d.pid
        );
    }
    refuse
}

/// The game opens HID game controllers itself (any player's, refused or not): one may
/// be about to read its own DualSense natively, rather than XInput's (`super::super::route`).
pub(in crate::input) fn game_opens_pads() -> bool {
    STATE.game_opens_pads.load(Ordering::Relaxed)
}

pub(in crate::input) fn opened_any() -> bool {
    STATE.opened_any.load(Ordering::Acquire)
}

/// The game opened `path` as handle `h` (CreateFile's result). Leaves the thread's
/// last error as CreateFile set it.
fn opened(path: &[u16], h: isize) {
    // The hook's own opens, to ask a device what it is (`of_path`), aren't the game's.
    if h == -1 || h == 0 || !is_hid_path(path) || ASKING.with(Cell::get) {
        return;
    }
    let _keep = crate::sys::win::LastErrorGuard::new();
    if is_winexinput_path(path) || is_wine_xinput_thread() {
        STATE.winexinput_handles.insert(h as usize);
        if STATE.opened_any.load(Ordering::Acquire) {
            let mut hs = super::super::lock_state(&STATE.opened, "device::opened");
            hs.retain(|(k, _, _)| *k != h as usize);
            STATE.opened_any.store(!hs.is_empty(), Ordering::Release);
        }
        super::super::hid::reopened(h as usize);
        return;
    }
    STATE.winexinput_handles.remove(h as usize);
    let xinput = is_xinput_path(path);
    // The vendor and product ids are in the path, the same as the device's own
    // (`input_shm::hid_instance_key` takes them with where it's plugged in).
    let inst = wine_steam_pipe_hid(path)
        .map(|d| d.inst)
        .or_else(|| {
            let text = String::from_utf16_lossy(path);
            ids_in_path(&text).and_then(|(vid, pid)| hid_instance_key(vid, pid, &text))
        })
        .unwrap_or(0);
    let mut hs = super::super::lock_state(&STATE.opened, "device::opened");
    hs.retain(|(k, _, _)| *k != h as usize);
    if hs.len() >= 64 {
        hs.pop_front();
    }
    hs.push_back((h as usize, xinput, inst));
    STATE.opened_any.store(true, Ordering::Release);
    drop(hs);
    super::super::hid::reopened(h as usize);
}

/// Whether the hook saw handle `h` opened (`Some`), and as an XInput controller's HID
/// side (`Some(true)`).
pub(in crate::input) fn opened_seen(h: usize) -> Option<bool> {
    super::super::lock_state(&STATE.opened, "device::opened")
        .iter()
        .find(|(k, _, _)| *k == h)
        .map(|(_, x, _)| *x)
}

/// The key by where it's plugged in of the device the game opened as handle `h`, when the
/// hook saw the path (and it was a HID one).
pub(super) fn opened_inst(h: usize) -> Option<u64> {
    super::super::lock_state(&STATE.opened, "device::opened")
        .iter()
        .find(|(k, _, i)| *k == h && *i != 0)
        .map(|(_, _, i)| *i)
}

/// The vendor and product ids in a HID path (`VID_054C&PID_0CE6`, Bluetooth Classic's
/// `VID&0002054C_PID&0CE6`, or Bluetooth LE's `VID&02045E_PID&0B13`).
pub(super) fn ids_in_path(path: &str) -> Option<(u16, u16)> {
    let hex = |after: &[u8]| -> Option<u16> {
        let at = path
            .as_bytes()
            .windows(after.len())
            .position(|w| w.eq_ignore_ascii_case(after))?
            + after.len();
        let rest = path.get(at..)?;
        let len = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        let start = len.checked_sub(4)?;
        u16::from_str_radix(rest.get(start..len)?, 16).ok()
    };
    let vid = hex(b"vid_").or_else(|| hex(b"vid&"))?;
    let pid = hex(b"pid_").or_else(|| hex(b"pid&"))?;
    Some((vid, pid))
}

/// Whether handle `h` (device `d`) may be unplugged for this copy under `snap`:
/// - Never while inside our own forwarded XInput call (`super::super::in_xinput()`).
/// - Always when this copy has no controller connected (`!snap.pad.connected`), even if
///   opened pre-hook among identical devices: no controller belongs to an empty seat.
/// - For `&IG_` handles, always unplugged when not `is_own(&d, &snap)` (even while
///   `hid_key == 0` or if opened pre-hook among identical `&IG_` pads): XInput's own DLL
///   reads still go through `super::super::in_xinput()`, so unplugging direct HID prevents
///   multiple XInput pads from leaking into every split-screen copy.
pub(in crate::input) fn may_unplug_for(h: usize, d: &Hid, snap: &InputSnapshot) -> bool {
    if super::super::in_xinput() || is_wine_xinput_thread() || is_winexinput_handle(h) {
        return false;
    }
    if !snap.any_pad_connected() {
        return true;
    }
    match opened_seen(h) {
        Some(true) => true,
        Some(false) => d.placed(),
        None => place(d).is_some_and(|(inst, xinput)| xinput || d.key != 0 || inst != 0),
    }
}

/// Which of the HID devices present device `d` (opened before the hook could see its
/// path) is: the one with its vendor, product and serial number (or none). Its key by
/// where it's plugged in, and whether it's an XInput controller's HID side (`&IG_` in its
/// path). None when no device present matches, or more than one does (two identical pads
/// without serial numbers: which is which can't be told).
pub(in crate::input) fn place(d: &Hid) -> Option<(u64, bool)> {
    if let Some(&(_, _, _, s)) = super::super::lock_state(&STATE.sides, "device::sides")
        .iter()
        .find(|(v, p, k, _)| (*v, *p, *k) == (d.vid, d.pid, d.key))
    {
        return s;
    }
    let paths = hid_interface_paths();
    if paths.is_empty() {
        // Not there to ask (under the loader lock): asked again next time.
        return None;
    }
    let matching: Vec<(&Vec<u16>, Hid)> = paths
        .iter()
        .filter_map(|p| {
            of_path(p)
                .filter(|o| (o.vid, o.pid, o.key) == (d.vid, d.pid, d.key))
                .map(|o| (p, o))
        })
        .collect();
    // A device's collections are one device: one place.
    let mut places: Vec<u64> = matching.iter().map(|(_, o)| o.inst).collect();
    places.sort_unstable();
    places.dedup();
    let all_xinput = !matching.is_empty() && matching.iter().all(|(p, _)| is_xinput_path(p));
    let side = match places.as_slice() {
        [inst] if *inst != 0 => Some((*inst, matching.iter().any(|(p, _)| is_xinput_path(p)))),
        _ if all_xinput => Some((0, true)),
        _ => None,
    };
    let shown: Vec<String> = matching
        .iter()
        .map(|(p, _)| {
            String::from_utf16_lossy(p.get(..p.len().saturating_sub(1)).unwrap_or_default())
        })
        .collect();
    let what = match (side, places.len()) {
        (None, 0) => format!(
            "no HID device present matches it ({} looked at): left as it is",
            paths.len()
        ),
        (None, 1) => format!(
            "its path can't be placed ({}): left as it is",
            shown.join(", ")
        ),
        (None, n) => format!(
            "{n} identical devices match it ({}): which is which can't be told, left as it is",
            shown.join(", ")
        ),
        (Some((_, true)), _) => format!(
            "an XInput controller's HID side ({}): left to XInput's own routing",
            shown.join(", ")
        ),
        (Some((_, false)), _) => format!(
            "not an XInput controller's ({}): judged as if its opening had been seen",
            shown.join(", ")
        ),
    };
    log!(
        "input: HID {:04x}:{:04x} was opened before the hook could see its path; {what}",
        d.vid,
        d.pid
    );
    let mut s = super::super::lock_state(&STATE.sides, "device::sides");
    if s.len() >= 64 {
        s.pop_front();
    }
    s.push_back((d.vid, d.pid, d.key, side));
    side
}

/// Cached HID interface path (NUL-terminated) for `key`, if the game has already touched
/// that device; pure in-memory lookup with no device I/O.
pub(in crate::input) fn cached_path_for(key: u64) -> Option<Vec<u16>> {
    if key == 0 {
        return None;
    }
    super::super::lock_state(&STATE.paths, "device::paths")
        .iter()
        .find(|(_, d, _)| d.is_some_and(|h| h.is(key)))
        .map(|(p, _, _)| p.clone())
}

/// Stable `kbm_device_key` for Raw Input keyboard/mouse handle `dev`.
/// Lock-free lookup on hit; miss calls `GetRawInputDeviceInfoW(RIDI_DEVICENAME)` once.
pub(in crate::input) fn kbm_key_of_raw(dev: isize) -> u64 {
    if dev == 0 {
        return 0;
    }
    let start = ((dev as usize).wrapping_mul(0x9E37_79B9) >> 4) & (KBM_CACHE_CAP - 1);
    if let Some(k) = STATE.kbm_cache.lookup(dev, start) {
        return k;
    }
    let key = raw_path(dev)
        .map(|w| {
            let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
            let s = String::from_utf16_lossy(w.get(..n).unwrap_or(w.as_slice()));
            peerparty_protocol::input_shm::kbm_device_key(&s)
        })
        .unwrap_or(0);
    let key = if key != 0 { key } else { dev as usize as u64 };
    STATE.kbm_cache.insert(dev, start, key);
    key
}

/// Controllers came or went (`HostMsg::DevicesChanged`): what was learnt of devices by
/// Raw Input handle or path may be stale (a handle reused, a device in another port).
pub(in crate::input) fn forget_devices() {
    super::super::lock_state(&STATE.raw, "device::raw").clear();
    super::super::lock_state(&STATE.paths, "device::paths").clear();
    super::super::lock_state(&STATE.sides, "device::sides").clear();
    STATE.kbm_cache.clear();
}

/// The interface paths (NUL-terminated) of the HID devices present, from cfgmgr32.dll
/// (System32): not through the hooked Raw Input device list.
pub(in crate::input) fn hid_interface_paths() -> Vec<Vec<u16>> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    // GUID_DEVINTERFACE_HID {4D1E55B2-F16F-11CF-88CB-001111000030}.
    const HID: [u8; 16] = super::super::guid(
        0x4D1E55B2,
        0xF16F,
        0x11CF,
        [0x88, 0xCB, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30],
    );
    type Size = unsafe extern "system" fn(*mut u32, *const [u8; 16], *const u16, u32) -> u32;
    type List = unsafe extern "system" fn(*const [u8; 16], *const u16, *mut u16, u32, u32) -> u32;
    if crate::watch::in_loader() {
        return Vec::new();
    }
    let m = module("cfgmgr32.dll").or_else(|| {
        let wide: Vec<u16> = "cfgmgr32.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated UTF-16 naming a System32 DLL.
        let m = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        (!m.is_null()).then_some(m)
    });
    let Some(m) = m else { return Vec::new() };
    let (Some(size), Some(list)) = (
        proc_addr(m, c"CM_Get_Device_Interface_List_SizeW".as_ptr().cast()),
        proc_addr(m, c"CM_Get_Device_Interface_ListW".as_ptr().cast()),
    ) else {
        return Vec::new();
    };
    // SAFETY: Exported `CM_Get_Device_Interface_List_SizeW` and `CM_Get_Device_Interface_ListW`
    // match the `Size` and `List` function pointer signatures.
    let (size, list): (Size, List) = unsafe {
        (
            std::mem::transmute::<usize, Size>(size),
            std::mem::transmute::<usize, List>(list),
        )
    };
    // A device may arrive between the two calls: tried a few times.
    for _ in 0..3 {
        let mut len = 0u32;
        // CM_GET_DEVICE_INTERFACE_LIST_PRESENT (0); CR_SUCCESS (0), CR_BUFFER_SMALL (0x1a).
        // SAFETY: `len` and `&HID` are valid stack pointers; null device instance ID queries all.
        if unsafe { size(&mut len, &HID, std::ptr::null(), 0) } != 0 || len == 0 || len > 1 << 20 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` holds `len` `u16` elements as requested from `size`.
        match unsafe { list(&HID, std::ptr::null(), buf.as_mut_ptr(), len, 0) } {
            0 => {
                return buf
                    .split(|c| *c == 0)
                    .filter(|p| !p.is_empty())
                    .map(|p| p.iter().copied().chain(Some(0)).collect())
                    .collect();
            }
            0x1a => continue,
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

/// A wide path's first characters, up to 1024 (NUL not included).
///
/// # Safety
/// `name` must be valid for reads up to and including the first NUL terminator or 1024 `u16`s.
unsafe fn wide_path(name: *const u16) -> Vec<u16> {
    let mut path = Vec::with_capacity(128);
    for i in 0..1024 {
        // SAFETY: Caller guarantees `name` is readable up to NUL or 1024 `u16` units.
        let c = unsafe { *name.add(i) };
        if c == 0 {
            break;
        }
        path.push(c);
    }
    path
}

/// # Safety
/// CreateFileW (or CreateFile2) of `name` returned `h`; non-null `name` must be NUL-terminated UTF-16.
pub unsafe fn opened_w(name: *const u16, h: isize) {
    if !name.is_null()
        && super::super::shm::attached()
        && h != -1
        && h != 0
        && hid_prefix(name.cast(), true)
    {
        // SAFETY: Non-null `name` is NUL-terminated UTF-16 per caller contract.
        opened(&unsafe { wide_path(name) }, h);
    }
}

/// # Safety
/// Non-null `name` must be NUL-terminated ANSI.
unsafe fn ansi_path(name: *const u8) -> Vec<u16> {
    let mut path = Vec::with_capacity(128);
    for i in 0..1024 {
        // SAFETY: Non-null `name` is NUL-terminated ANSI per caller contract.
        let c = unsafe { *name.add(i) };
        if c == 0 {
            break;
        }
        path.push(u16::from(c));
    }
    path
}

/// # Safety
/// CreateFileA of `name` returned `h`; non-null `name` must be NUL-terminated ANSI.
pub unsafe fn opened_a(name: *const u8, h: isize) {
    if name.is_null()
        || !super::super::shm::attached()
        || h == -1
        || h == 0
        || !hid_prefix(name, false)
    {
        return;
    }
    // SAFETY: Non-null `name` is NUL-terminated ANSI per caller contract.
    opened(&unsafe { ansi_path(name) }, h);
}

/// # Safety
/// `refuse_open` for a UTF-16 path; non-null `name` must be NUL-terminated UTF-16.
pub unsafe fn refuse_open_w(name: *const u16) -> bool {
    if name.is_null() || !super::super::shm::attached() || !hid_prefix(name.cast(), true) {
        return false;
    }
    // SAFETY: Non-null `name` is NUL-terminated UTF-16 per caller contract.
    refuse_open(&unsafe { wide_path(name) })
}

/// # Safety
/// `refuse_open` for an ANSI path; non-null `name` must be NUL-terminated ANSI.
pub unsafe fn refuse_open_a(name: *const u8) -> bool {
    if name.is_null() || !super::super::shm::attached() || !hid_prefix(name, false) {
        return false;
    }
    // SAFETY: Non-null `name` is NUL-terminated ANSI per caller contract.
    refuse_open(&unsafe { ansi_path(name) })
}
