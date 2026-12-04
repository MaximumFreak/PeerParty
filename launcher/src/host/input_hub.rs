//! A session's input, read once for every copy of the game in it: the controllers
//! (pad.rs, every API there is), the keyboards and mice apart (Windows' raw input, by
//! device handle: `RawInput`), and wheels as readers for them come. Each copy that has a
//! virtual input block (`InputBlock`, `peerparty_protocol::input_shm`) gets what its
//! `InputAssignment` names written into it (`publish`), and the hook in that copy answers
//! the game's input calls from it:
//!
//! | assignment | the copy's block |
//! |---|---|
//! | `All` | `PassThrough`: the game reads the real devices |
//! | `None` | `BlockAll` |
//! | `Controller { index }` | `Virtual`: that controller (`Pads::readings`' seat) as its only pad |
//! | `KeyboardMouse { device_id }` | `Virtual`: that keyboard, and the mouse paired with it (`pair_mouse`; the mouse of the same id unpaired) |
//! | `KeyboardMouse { ANY_KEYBOARD }` | `Virtual`, no controller: every keyboard and mouse together while its pane has the focus |
//! | `Wheel { device_id }` | `Virtual`: that wheel |
//!
//! While the overlay is open every block says `BlockAll`: the overlay has the input.
//!
//! A copy alone (`host::run`) has no block: its hook holds the controllers back while
//! the overlay shows, as before (`HostMsg::Overlay`).

use std::collections::HashMap;
use std::path::Path;

use peerparty_protocol::input_shm::{
    CursorBitmapSlot, CursorChannel, FastKeyboardBlock, FastMouseBlock, INPUT_BLOCK_SIZE, INPUT_FLAG_CLAIM_PRESS,
    INPUT_FLAG_PAD_HELD, INPUT_FLAG_PAD_STANDBY, INPUT_SHM_SIZE, InputHeader, InputMode, InputSnapshot,
    MAX_PADS_PER_INSTANCE, MultiPadsBlock, PaneProjection, VirtualKeyboard, VirtualMouse, VirtualPad, VirtualWheel,
};
use peerparty_protocol::session::{ANY_KEYBOARD, InputAssignment};
use peerparty_protocol::transport::{FileShm, ShmBacking, token_from_bytes};

use super::instance::InstanceConn;
use super::pad;
use crate::launch::{InstanceInputMode, InstanceInputs, KbmDeviceBinding};

/// Shared-memory mapping backing one copy's `InputBlock`. Kept behind `Arc` so the GPU
/// compositor and dedicated low-latency input threads can access lock-free channels
/// directly without lifetime risk if the instance closes.
pub struct InputMapping {
    #[cfg(windows)]
    map: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(unix)]
    #[allow(dead_code)]
    map: crate::backend::linux::overlay::Mmap,
    view: *mut u8,
    file: Option<FileShm>,
}

// SAFETY: `view` stays mapped for the entire lifetime of `InputMapping` and is only
// accessed through atomic operations (`InputHeader`, `CursorChannel`, `CursorBitmapSlot`).
unsafe impl Send for InputMapping {}
unsafe impl Sync for InputMapping {}

impl InputMapping {
    pub fn header(&self) -> &InputHeader {
        // SAFETY: the view is mapped (read and write) for as long as self, and holds
        // MAPPED bytes; the hook touches it only through its words.
        unsafe { InputHeader::from_raw(self.view, MAPPED) }.expect("a mapped view is aligned and long enough")
    }

    pub fn cursor_channel(&self) -> Option<&CursorChannel> {
        unsafe { CursorChannel::from_mapping(self.view, MAPPED) }
    }

    pub fn fast_mouse(&self) -> Option<&FastMouseBlock> {
        unsafe { FastMouseBlock::from_mapping(self.view, MAPPED) }
    }

    pub fn fast_keyboard(&self) -> Option<&FastKeyboardBlock> {
        unsafe { FastKeyboardBlock::from_mapping(self.view, MAPPED) }
    }

    pub fn multi_pads(&self) -> Option<&MultiPadsBlock> {
        unsafe { MultiPadsBlock::from_mapping(self.view, MAPPED) }
    }

    pub fn cursor_bitmap(&self) -> Option<&CursorBitmapSlot> {
        unsafe { CursorBitmapSlot::from_mapping(self.view, MAPPED) }
    }
}

impl Drop for InputMapping {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view.cast() });
            windows_sys::Win32::Foundation::CloseHandle(self.map);
        }
        if let Some(f) = self.file.take() {
            let _ = f.remove();
        }
    }
}

/// One copy's virtual input block, in shared memory the hook maps: a named mapping
/// (`create`), or a file both sides map (`create_file`: a Linux launcher and a game under
/// Wine). The hook gets its `ShmBacking` string in `HostMsg::InputShm`.
pub struct InputBlock {
    /// Where the hook finds it (a `ShmBacking` string).
    pub name: String,
    mapping: std::sync::Arc<InputMapping>,
    /// The last snapshot published, so an unchanged one isn't published again.
    last: Option<InputSnapshot>,
    /// The last pad identity `(connected, xinput_slot, hid_key)` seen in `Virtual` mode,
    /// so a controller arriving, switching, or leaving notifies the game once (not when
    /// the overlay opens or closes).
    last_pad: Option<(bool, Option<u8>, u64)>,
    /// True while the high-priority `peerparty-rawinput` thread writes mouse deltas,
    /// buttons, and wheel directly into `FastMouseBlock` for this copy (pinned or active
    /// shared mouse), so `publish()` updates only cursor/metadata without overwriting
    /// fresher lock-free motion totals.
    direct_mouse: bool,
}

/// The size mapped: 32 KiB (`INPUT_SHM_SIZE`), holding the core header, cursor channel,
/// lock-free v2 extension blocks, and `CursorBitmapSlot`.
const MAPPED: usize = INPUT_SHM_SIZE;
const _: () = assert!(MAPPED >= INPUT_BLOCK_SIZE);

impl InputBlock {
    /// A named mapping for the game's process `pid`, named after it and random digits
    /// (nothing can open it by guessing, or make it first: one that exists is refused).
    /// Starts in `InputMode::Virtual` (no devices) so a split-screen copy never flashes
    /// `PassThrough` before the host's first publish.
    #[cfg(windows)]
    pub fn create(pid: u32) -> Option<InputBlock> {
        InputBlock::create_named(&format!("{pid}"), InputMode::Virtual)
    }

    /// A named mapping created before launch for split-screen slot `slot`, so its name can
    /// be passed in `PEERPARTY_INPUT_SHM` before the process executes its entry point.
    #[cfg(windows)]
    pub fn create_for_slot(slot: u32) -> Option<InputBlock> {
        InputBlock::create_named(&format!("s{slot}"), InputMode::Virtual)
    }

    #[cfg(windows)]
    fn create_named(tag: &str, initial: InputMode) -> Option<InputBlock> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
        let name = format!(r"Local\peerparty-input-{tag}-{}", token_from_bytes(&peerparty_core::inet::crypto::random_array::<8>()));
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let map = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, MAPPED as u32, wide.as_ptr()) };
        if map.is_null() {
            return None;
        }
        // ERROR_ALREADY_EXISTS: someone else's block of that name.
        if unsafe { GetLastError() } == 183 {
            unsafe { CloseHandle(map) };
            return None;
        }
        InputBlock::map(ShmBacking::WinMapping { name }, map, None, initial)
    }

    /// The same block in a file of its own in `dir`, deleted when this is dropped.
    #[cfg(windows)]
    pub fn create_file(dir: &Path, pid: u32) -> Option<InputBlock> {
        InputBlock::create_file_tagged(dir, &format!("{pid}"), InputMode::Virtual)
    }

    /// Pre-launch file-backed block for split-screen slot `slot`.
    #[cfg(windows)]
    pub fn create_file_for_slot(dir: &Path, slot: u32) -> Option<InputBlock> {
        InputBlock::create_file_tagged(dir, &format!("s{slot}"), InputMode::Virtual)
    }

    #[cfg(windows)]
    fn create_file_tagged(dir: &Path, tag: &str, initial: InputMode) -> Option<InputBlock> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
        let file = FileShm::create(&block_path_tagged(dir, tag), MAPPED as u64).ok()?;
        let map = unsafe { CreateFileMappingW(file.file.as_raw_handle(), std::ptr::null(), PAGE_READWRITE, 0, 0, std::ptr::null()) };
        if map.is_null() {
            let _ = file.remove();
            return None;
        }
        let backing = ShmBacking::FileMmap { path: file.path.to_string_lossy().into_owned() };
        InputBlock::map(backing, map, Some(file), initial)
    }

    #[cfg(windows)]
    fn map(backing: ShmBacking, map: windows_sys::Win32::Foundation::HANDLE, file: Option<FileShm>, initial: InputMode) -> Option<InputBlock> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MapViewOfFile};
        let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, MAPPED) };
        if view.Value.is_null() {
            unsafe { CloseHandle(map) };
            if let Some(f) = file {
                let _ = f.remove();
            }
            return None;
        }
        let mapping = std::sync::Arc::new(InputMapping { map, view: view.Value.cast(), file });
        let b = InputBlock { name: backing.to_env_string(), mapping, last: None, last_pad: None, direct_mouse: false };
        b.header().init_mode(initial);
        Some(b)
    }

    /// The block in a file in `dir`, mapped with `mmap` (the file is all there is off
    /// Windows).
    #[cfg(unix)]
    pub fn create_file(dir: &Path, pid: u32) -> Option<InputBlock> {
        InputBlock::create_file_tagged(dir, &format!("{pid}"), InputMode::Virtual)
    }

    /// Pre-launch file-backed block for split-screen slot `slot`.
    #[cfg(unix)]
    pub fn create_file_for_slot(dir: &Path, slot: u32) -> Option<InputBlock> {
        InputBlock::create_file_tagged(dir, &format!("s{slot}"), InputMode::Virtual)
    }

    #[cfg(unix)]
    fn create_file_tagged(dir: &Path, tag: &str, initial: InputMode) -> Option<InputBlock> {
        let file = FileShm::create(&block_path_tagged(dir, tag), MAPPED as u64).ok()?;
        let map = match crate::backend::linux::overlay::Mmap::shared(&file.file, MAPPED) {
            Ok(m) => m,
            Err(_) => {
                let _ = file.remove();
                return None;
            }
        };
        let name = ShmBacking::FileMmap { path: file.path.to_string_lossy().into_owned() }.to_env_string();
        let view = map.as_ptr();
        let mapping = std::sync::Arc::new(InputMapping { map, view, file: Some(file) });
        let b = InputBlock { name, mapping, last: None, last_pad: None, direct_mouse: false };
        b.header().init_mode(initial);
        Some(b)
    }

    /// Shared handle to the underlying SHM mapping (safe to share with `gpu.rs` and
    /// dedicated low-latency input threads).
    pub fn mapping(&self) -> std::sync::Arc<InputMapping> {
        self.mapping.clone()
    }

    /// The block's words. A view starts on a page, so it's aligned.
    pub fn header(&self) -> &InputHeader {
        self.mapping.header()
    }

    /// The bidirectional cursor & coalesced-move channel past `InputHeader`.
    pub fn cursor_channel(&self) -> Option<&CursorChannel> {
        self.mapping.cursor_channel()
    }

    /// The in-process captured BGRA cursor bitmap slot.
    pub fn cursor_bitmap(&self) -> Option<&CursorBitmapSlot> {
        self.mapping.cursor_bitmap()
    }

    /// Marks whether `peerparty-rawinput` (`DirectRouting`) currently owns lock-free
    /// `FastMouseBlock` delta/button/wheel updates for this copy.
    pub fn set_direct_mouse(&mut self, on: bool) {
        self.direct_mouse = on;
    }

    /// Publishes `s`, unless it's the one published last. Updates lock-free `FastMouseBlock`,
    /// `FastKeyboardBlock`, and `MultiPadsBlock` alongside `InputHeader` (only bumping each
    /// sub-block when its own slice actually changed to keep seqlock contention at zero).
    pub fn publish(&mut self, s: &InputSnapshot) -> bool {
        if self.last.as_ref() == Some(s) {
            return false;
        }
        let prev = self.last.as_ref();
        let mouse_changed = prev.is_none_or(|p| p.mouse != s.mouse);
        let kb_changed = prev.is_none_or(|p| p.keyboard != s.keyboard);
        let pads_changed = prev.is_none_or(|p| p.pad_count != s.pad_count || p.pads != s.pads || p.pad != s.pad || p.pad_claim_mask != s.pad_claim_mask);
        let core_changed = prev.is_none_or(|p| p.mode != s.mode || p.flags != s.flags || p.wheel != s.wheel || p.pane != s.pane || p.pad != s.pad);
        if mouse_changed && let Some(fm) = self.mapping.fast_mouse() {
            let direct_mouse_owned = s.mode == InputMode::Virtual
                && s.mouse.active
                && (self.direct_mouse || s.mouse.device_key != 0)
                && prev.is_some_and(|p| {
                    p.mode == InputMode::Virtual
                        && p.mouse.active
                        && p.mouse.device_key == s.mouse.device_key
                        && p.mouse.virtual_cursor == s.mouse.virtual_cursor
                });
            if direct_mouse_owned {
                if s.mouse.virtual_cursor || s.mouse.device_key != 0 {
                    fm.write_meta(s.mouse.active, s.mouse.virtual_cursor, s.mouse.device_key);
                } else {
                    fm.write_cursor_and_meta(s.mouse.cursor_x, s.mouse.cursor_y, s.mouse.active, s.mouse.virtual_cursor, s.mouse.device_key);
                }
            } else {
                fm.write(&s.mouse);
            }
        }
        if kb_changed && let Some(fk) = self.mapping.fast_keyboard() {
            let direct_kb_owned = s.mode == InputMode::Virtual
                && s.keyboard.device_key != 0
                && prev.is_some_and(|p| p.mode == InputMode::Virtual && p.keyboard.device_key == s.keyboard.device_key);
            if direct_kb_owned {
                fk.write_meta(s.keyboard.active, s.keyboard.device_key);
            } else {
                fk.write(&s.keyboard);
            }
        }
        if pads_changed && let Some(mp) = self.mapping.multi_pads() {
            let count = s.effective_pad_count();
            let mut list = [VirtualPad::default(); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE];
            for (i, dst) in list.iter_mut().take(count).enumerate() {
                if let Some(p) = s.pad_at(i) {
                    *dst = *p;
                }
            }
            mp.publish(&list[..count], s.pad_claim_mask);
        }
        if core_changed {
            self.header().publish(s);
        }
        self.last = Some(*s);
        true
    }

    /// Whether this copy currently has any controller seated & connected.
    pub fn pad_connected(&self) -> bool {
        self.last_pad.is_some_and(|(connected, _, _)| connected)
    }

    /// Whether any of this copy's assigned controllers arrived, switched, or went away in `s`.
    /// Ignores `BlockAll` (overlay open) so opening or closing the overlay doesn't look
    /// like an unplug.
    pub fn note_pad(&mut self, s: &InputSnapshot) -> bool {
        if s.mode != InputMode::Virtual {
            return false;
        }
        let any_connected = s.any_pad_connected();
        // Mix all ports' identities into a single fingerprint so adding/removing/reordering
        // port 1..7 also triggers `DevicesChanged`.
        let mut fp = 0u64;
        for i in 0..s.effective_pad_count() {
            if let Some(p) = s.pad_at(i) {
                let slot_bits = p.xinput_slot.map_or(0xffu64, u64::from);
                let mix = p.hid_key ^ p.wgi_id.rotate_left(13) ^ (slot_bits << 56) ^ (u64::from(p.connected) << 63);
                fp = fp.rotate_left(7) ^ mix.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            }
        }
        let now = (any_connected, s.pad.xinput_slot, fp);
        let prev = self.last_pad.replace(now);
        match prev {
            None => any_connected,
            Some(old) => old != now,
        }
    }
}

/// A block file's name in `dir`, for a game's process or split-screen slot.
fn block_path_tagged(dir: &Path, tag: &str) -> std::path::PathBuf {
    dir.join(format!("peerparty-input-{tag}-{}.bin", token_from_bytes(&peerparty_core::inet::crypto::random_array::<8>())))
}

/// The devices of a session as they are now, each apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Devices {
    /// The controllers, by index (`Pads::readings`' order).
    pub pads: Vec<VirtualPad>,
    /// Wheel state for controller seats whose physical device is a racing wheel, matching `pads`.
    pub pad_wheels: Vec<Option<VirtualWheel>>,
    /// Each controller's log name ("XInput slot 1", "HID 054c:0ce6"), matching `pads`.
    pub pad_names: Vec<Option<String>>,
    /// Whether each seat's controller is currently carrying a first-use claim press.
    pub pad_claim_press: Vec<bool>,
    pub keyboards: HashMap<u64, VirtualKeyboard>,
    pub mice: HashMap<u64, VirtualMouse>,
    pub wheels: HashMap<u64, VirtualWheel>,
    /// A keyboard's mouse, by their ids: `KeyboardMouse { device_id }` is the keyboard
    /// `device_id` and this mouse.
    pub pairs: HashMap<u64, u64>,
}

impl Devices {
    /// The mouse that goes with keyboard `id`: the one paired with it, else the mouse of
    /// the same id.
    fn mouse_of(&self, id: u64) -> u64 {
        self.pairs.get(&id).copied().unwrap_or(id)
    }

    /// Combined state of every connected keyboard and mouse, for the focused pane of a
    /// split-screen session when it isn't bound to one specific device.
    pub fn combined_kbm(&self, cursor: Option<(i32, i32)>) -> (VirtualKeyboard, VirtualMouse) {
        combined_excluding(&self.keyboards, &self.mice, cursor, &[], &[])
    }

    pub fn combined_kbm_excluding(
        &self,
        cursor: Option<(i32, i32)>,
        exclude_kbs: &[u64],
        exclude_mice: &[u64],
    ) -> (VirtualKeyboard, VirtualMouse) {
        combined_excluding(&self.keyboards, &self.mice, cursor, exclude_kbs, exclude_mice)
    }
}

fn combined_excluding(
    keyboards: &HashMap<u64, VirtualKeyboard>,
    mice: &HashMap<u64, VirtualMouse>,
    cursor: Option<(i32, i32)>,
    exclude_kbs: &[u64],
    exclude_mice: &[u64],
) -> (VirtualKeyboard, VirtualMouse) {
    let mut kb = VirtualKeyboard { active: true, ..Default::default() };
    for (&dev_key, k) in keyboards {
        if exclude_kbs.contains(&dev_key) {
            continue;
        }
        for (dst, src) in kb.keys.iter_mut().zip(&k.keys) {
            *dst |= *src;
        }
    }
    let mut ms = VirtualMouse { active: true, ..Default::default() };
    let mut any_cursor = false;
    for (&dev_key, m) in mice {
        if exclude_mice.contains(&dev_key) {
            continue;
        }
        ms.buttons |= m.buttons;
        ms.delta_x = ms.delta_x.wrapping_add(m.delta_x);
        ms.delta_y = ms.delta_y.wrapping_add(m.delta_y);
        ms.wheel_delta = ms.wheel_delta.wrapping_add(m.wheel_delta);
        if !any_cursor {
            ms.cursor_x = m.cursor_x;
            ms.cursor_y = m.cursor_y;
            any_cursor = true;
        }
    }
    if let Some((cx, cy)) = cursor {
        ms.cursor_x = cx;
        ms.cursor_y = cy;
    }
    (kb, ms)
}

/// Whether a Raw Input KBM device is a keyboard or a mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KbmKind {
    Keyboard,
    Mouse,
}

/// One physical keyboard or mouse discovered via Raw Input for the Input Stage UI and
/// Touch-to-Identify activity readout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KbmDeviceInfo {
    /// Stable 64-bit `kbm_device_key` (identical in launcher and hook).
    pub key: u64,
    /// Canonical token (`kb:<hex>` or `mouse:<hex>`).
    pub token: String,
    pub kind: KbmKind,
    /// Friendly hardware product name (or `"Keyboard #N"` / `"Mouse #N"`).
    pub label: String,
    /// Short connection/port badge (`"USB"`, `"HID"`, `"PS/2"`, ...).
    pub badge: String,
    /// True if this physical device produced input within the last ~600 ms.
    pub active: bool,
    /// Short live readout for Touch-to-Identify (e.g. `"W"`, `"L-Click"`, `"Moving"`).
    pub last_activity: String,
}

/// Direct lock-free target for a pinned physical keyboard on the dedicated Raw Input thread.
#[derive(Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct DirectKbTarget {
    pub instance_idx: usize,
    pub mapping: std::sync::Arc<InputMapping>,
    pub hwnd: isize,
    pub active: bool,
}

/// Direct lock-free target for a pinned physical mouse on the dedicated Raw Input thread.
#[derive(Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct DirectMouseTarget {
    pub mapping: std::sync::Arc<InputMapping>,
    pub hwnd: isize,
    pub client_w: u32,
    pub client_h: u32,
    pub virtual_cursor: bool,
    /// Optional ref-counted Win32 event handle (`gpu.rs` wake event) pulsed on virtual cursor move.
    #[cfg(windows)]
    pub wake_event: Option<std::sync::Arc<super::gpu::WakeHandle>>,
    pub active: bool,
}

/// Snapshot of pinned and active shared KB/M routing read lock-free (via version check)
/// by the dedicated Raw Input thread on every `WM_INPUT` packet.
#[derive(Clone, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct DirectRouting {
    pub keyboards: HashMap<u64, DirectKbTarget>,
    pub mice: HashMap<u64, DirectMouseTarget>,
    /// Active shared (unpinned) mouse target (the focused pane when its mouse binding is
    /// `KbmDeviceBinding::Shared`), so raw deltas/buttons/wheel land in `FastMouseBlock`
    /// at full mouse polling rate instead of waiting for the 60 Hz session host tick.
    pub shared_mouse: Option<DirectMouseTarget>,
    /// True while any overlay/Layout Studio/dialog owns global input (suppresses direct game posting).
    pub paused: bool,
}

/// Whether `PEERPARTY_PAD_STANDBY` allows cloaked standby pads (default: true; off when
/// explicitly set to `0` / `off` / `false`).
pub fn pad_standby_env_enabled() -> bool {
    peerparty_protocol::env::env_bool(peerparty_protocol::env::PAD_STANDBY).unwrap_or(true)
}

/// Computes whether an instance's `InputSnapshot` should carry `INPUT_FLAG_PAD_STANDBY`,
/// and updates `latched` so a copy that started in Standby (or had a tentative pad
/// migrate away while still having an open controller port) never unplugs mid-game.
pub fn compute_pad_standby(
    profile: &InstanceInputs,
    any_pad_connected: bool,
    has_any_physical_pad: bool,
    standby_enabled: bool,
    latched: &mut bool,
) -> bool {
    if !standby_enabled || profile.mode == InstanceInputMode::WatchOnly || profile.pads.is_empty() {
        *latched = false;
        return false;
    }
    let has_any_pad_binding = profile.pads.iter().any(|p| matches!(p, crate::launch::PadPortBinding::AnyPad));
    let has_open_pad = profile
        .pads
        .iter()
        .any(|p| matches!(p, crate::launch::PadPortBinding::Auto | crate::launch::PadPortBinding::AnyPad));
    if any_pad_connected {
        if has_open_pad {
            *latched = true;
        }
        return false;
    }
    let active = *latched || has_any_pad_binding || (has_open_pad && has_any_physical_pad);
    if active {
        *latched = true;
    }
    active
}

/// Routes a composable `InstanceInputs` profile (independent keyboard, independent mouse,
/// and `0..=8` ordered controller ports mapped via `flat_seats`) into an `InputSnapshot`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn route_profile(
    profile: &InstanceInputs,
    flat_seats: &[usize],
    overlay_open: bool,
    is_focus: bool,
    multi_mouse: bool,
    focus_cursor: Option<(i32, i32)>,
    focus_pane: PaneProjection,
    idle_pane: PaneProjection,
    d: &Devices,
) -> InputSnapshot {
    route_profile_excluding(profile, flat_seats, overlay_open, is_focus, multi_mouse, focus_cursor, focus_pane, idle_pane, d, &[], &[])
}

#[allow(clippy::too_many_arguments)]
fn route_profile_excluding(
    profile: &InstanceInputs,
    flat_seats: &[usize],
    overlay_open: bool,
    is_focus: bool,
    multi_mouse: bool,
    focus_cursor: Option<(i32, i32)>,
    focus_pane: PaneProjection,
    idle_pane: PaneProjection,
    d: &Devices,
    pinned_kbs: &[u64],
    pinned_mice: &[u64],
) -> InputSnapshot {
    let mut s = InputSnapshot::default();
    if overlay_open || profile.mode == InstanceInputMode::WatchOnly {
        s.mode = InputMode::BlockAll;
        return s;
    }
    s.mode = InputMode::Virtual;
    s.pane = idle_pane;

    // 1. Controllers (0..=8 ports mapped from `flat_seats` into `MultiPadsBlock`).
    let mut pads = Vec::with_capacity(flat_seats.len().min(MAX_PADS_PER_INSTANCE));
    let mut claim_mask = 0u32;
    let mut wheel = VirtualWheel::default();
    for (port, &flat) in flat_seats.iter().take(MAX_PADS_PER_INSTANCE).enumerate() {
        let p = d.pads.get(flat).copied().unwrap_or_default();
        if d.pad_claim_press.get(flat).copied().unwrap_or(false) {
            claim_mask |= 1u32 << port;
            if port == 0 {
                s.flags |= INPUT_FLAG_CLAIM_PRESS;
            }
        }
        if !wheel.connected
            && let Some(w) = d.pad_wheels.get(flat).and_then(|w| *w)
        {
            wheel = w;
        }
        pads.push(p);
    }
    s = s.with_pads(&pads);
    s.pad_claim_mask = claim_mask;
    s.wheel = wheel;

    // 2. Keyboard (independent of mouse).
    match profile.keyboard {
        KbmDeviceBinding::None => {}
        KbmDeviceBinding::Shared => {
            if is_focus {
                let (kb, _) = d.combined_kbm_excluding(focus_cursor, pinned_kbs, pinned_mice);
                s.keyboard = kb;
            }
        }
        KbmDeviceBinding::Pinned(kb_key) => {
            let mut kb = d.keyboards.get(&kb_key).copied().unwrap_or_default();
            kb.active = true;
            kb.device_key = kb_key;
            s.keyboard = kb;
        }
    }

    // 3. Mouse (completely independent of keyboard).
    match profile.mouse {
        KbmDeviceBinding::None => {}
        KbmDeviceBinding::Shared => {
            if is_focus {
                let (_, mut ms) = d.combined_kbm_excluding(focus_cursor, pinned_kbs, pinned_mice);
                ms.virtual_cursor = multi_mouse;
                s.mouse = ms;
                if !multi_mouse {
                    s.pane = focus_pane;
                }
            }
        }
        KbmDeviceBinding::Pinned(ms_key) => {
            let mut ms = d.mice.get(&ms_key).copied().unwrap_or_default();
            ms.active = true;
            ms.device_key = ms_key;
            ms.virtual_cursor = multi_mouse;
            s.mouse = ms;
            // Smart `live_os` retention: when <= 1 mouse is active in the session (even if
            // multiple keyboards are split!), preserve 0.0 ms OS hardware cursor projection!
            if !multi_mouse && is_focus {
                s.pane = focus_pane;
            }
        }
    }

    s
}

/// What a copy with `assignment` sees now (`overlay_open`: the overlay has the input).
pub fn route(assignment: &InputAssignment, overlay_open: bool, d: &Devices) -> InputSnapshot {
    let mut s = InputSnapshot::default();
    if overlay_open {
        s.mode = InputMode::BlockAll;
        return s;
    }
    match *assignment {
        InputAssignment::All => s.mode = InputMode::PassThrough,
        InputAssignment::None => s.mode = InputMode::BlockAll,
        InputAssignment::Controller { index } => {
            s.mode = InputMode::Virtual;
            if let Ok(i) = usize::try_from(index) {
                s.pad = d.pads.get(i).copied().unwrap_or_default();
                if d.pad_claim_press.get(i).copied().unwrap_or(false) {
                    s.flags |= INPUT_FLAG_CLAIM_PRESS;
                }
                if let Some(w) = d.pad_wheels.get(i).and_then(|w| *w) {
                    s.wheel = w;
                }
            }
        }
        InputAssignment::KeyboardMouse { device_id } => {
            s.mode = InputMode::Virtual;
            s.keyboard = d.keyboards.get(&device_id).map(|k| VirtualKeyboard { active: true, ..*k }).unwrap_or_default();
            s.mouse = d.mice.get(&d.mouse_of(device_id)).map(|m| VirtualMouse { active: true, ..*m }).unwrap_or_default();
        }
        InputAssignment::Wheel { device_id } => {
            s.mode = InputMode::Virtual;
            s.wheel = d.wheels.get(&device_id).map(|w| VirtualWheel { connected: true, ..*w }).unwrap_or_default();
        }
    }
    s
}

/// XInput's `wButtons` for the logical layout's buttons (pad.rs), Home as the Guide bit
/// `XInputGetStateEx` reports.
pub fn xinput_buttons(logical: u32) -> u32 {
    const MAP: [(u32, u32); 15] = [
        (pad::UP, 0x0001),
        (pad::DOWN, 0x0002),
        (pad::LEFT, 0x0004),
        (pad::RIGHT, 0x0008),
        (pad::START, 0x0010),
        (pad::BACK, 0x0020),
        (pad::LSTICK, 0x0040),
        (pad::RSTICK, 0x0080),
        (pad::LB, 0x0100),
        (pad::RB, 0x0200),
        (pad::HOME, 0x0400),
        (pad::SOUTH, 0x1000),
        (pad::EAST, 0x2000),
        (pad::WEST, 0x4000),
        (pad::NORTH, 0x8000),
    ];
    MAP.iter().filter(|(l, _)| logical & l != 0).fold(0, |b, (_, x)| b | x)
}

/// A stick value, -1..1, as XInput's.
fn thumb(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// A trigger value, 0..1, as XInput's.
fn trigger(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A controller as read (`Pads::readings`) as a copy's virtual pad, with `packet` as
/// its packet number: an XInput pad's state as XInput gave it, byte for byte, with its
/// slot (the game's XInput calls go to that slot); another pad's translated
/// (`virtual_pad`), with its HID key (the game's reads of that device go through).
pub fn reading_pad(r: &pad::Reading, packet: u32) -> VirtualPad {
    let Some((slot, raw)) = r.xinput else {
        return VirtualPad { hid_key: r.hid_key, wgi_id: r.wgi_id, ..virtual_pad(&r.state, packet) };
    };
    let i16_at = |at: usize| i16::from_le_bytes([raw[at], raw[at + 1]]);
    VirtualPad {
        connected: true,
        buttons: u32::from(u16::from_le_bytes([raw[0], raw[1]])),
        left_trigger: raw[2],
        right_trigger: raw[3],
        thumb_lx: i16_at(4),
        thumb_ly: i16_at(6),
        thumb_rx: i16_at(8),
        thumb_ry: i16_at(10),
        packet_number: packet,
        xinput_slot: u8::try_from(slot).ok(),
        hid_key: r.hid_key,
        wgi_id: r.wgi_id,
    }
}

/// A controller's state as a copy's virtual pad: its buttons, both sticks and both
/// triggers, with `packet` as its packet number.
pub fn virtual_pad(state: &pad::State, packet: u32) -> VirtualPad {
    VirtualPad {
        connected: true,
        buttons: xinput_buttons(state.buttons),
        left_trigger: trigger(state.lt),
        right_trigger: trigger(state.rt),
        thumb_lx: thumb(state.lx),
        thumb_ly: thumb(state.ly),
        thumb_rx: thumb(state.rx),
        thumb_ry: thumb(state.ry),
        packet_number: packet,
        xinput_slot: None,
        hid_key: 0,
        wgi_id: 0,
    }
}

/// A racing wheel reading mapped to `VirtualWheel` (None for non-wheel devices).
pub fn reading_wheel(r: &pad::Reading) -> Option<VirtualWheel> {
    (r.kind == pad::DeviceKind::Wheel).then(|| VirtualWheel {
        connected: true,
        steer: (r.state.lx.clamp(-1.0, 1.0) * 32767.0).round() as i32,
        throttle: (r.state.rt.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16,
        brake: (r.state.lt.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16,
        clutch: 0,
        buttons: xinput_buttons(r.state.buttons),
    })
}

/// The keyboards and mice apart, from their raw input events (`RawInput` on Windows).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kbm {
    pub keyboards: HashMap<u64, VirtualKeyboard>,
    pub mice: HashMap<u64, VirtualMouse>,
    /// The client size of the copy each mouse moves in, its cursor kept inside.
    bounds: HashMap<u64, (u32, u32)>,
    /// Keys and mouse buttons gone down so far (a held key's repeats and the modifiers
    /// not counted, nor keys of a hotkey): a session sees from it which player plays
    /// with the keyboard.
    pub presses: u64,
    /// Non-modifier keyboard keys gone down so far (excluding mouse clicks and keys
    /// pressed with Ctrl+Alt or a Windows key held).
    pub key_presses: u64,
    /// Key and mouse button events of any kind so far (ups too): while this stays the
    /// same, only the mice moved or turned their wheels (`InputHub::publish_kbm`).
    pub others: u64,
}

/// Shift, Ctrl, Alt and the Windows keys, either side: held for a hotkey (Ctrl+Alt+1
/// focusing a pane), not playing.
fn modifier(vk: u8) -> bool {
    matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// One raw input event, by device. (Off Windows nothing reads keyboards and mice apart
/// yet: an evdev reader would make these.)
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawEvent {
    Key { device: u64, vk: u8, down: bool },
    /// Relative motion.
    Motion { device: u64, dx: i32, dy: i32 },
    /// `MOUSE_*` buttons gone down and up.
    Buttons { device: u64, down: u32, up: u32 },
    Wheel { device: u64, delta: i32 },
}

impl Kbm {
    pub fn apply(&mut self, e: RawEvent) {
        match e {
            RawEvent::Key { device, vk, down } => {
                self.others += 1;
                let k = self.keyboards.entry(device).or_default();
                // A session hotkey (Ctrl+Alt+1-4, Ctrl+Alt+E) isn't playing either.
                let chord = (k.is_down(0x11) && k.is_down(0x12)) || k.is_down(0x5B) || k.is_down(0x5C);
                if down && !k.is_down(vk) && !modifier(vk) && !chord {
                    self.presses += 1;
                    self.key_presses += 1;
                }
                k.set(vk, down);
                // A left or right Shift, Ctrl or Alt is also the key either side reads
                // as (VK_SHIFT ...), down while either is.
                if let 0xA0..=0xA5 = vk {
                    let left = vk & !1;
                    k.set(0x10 + (vk - 0xA0) / 2, k.is_down(left) || k.is_down(left + 1));
                }
            }
            RawEvent::Motion { device, dx, dy } => {
                let bounds = self.bounds.get(&device).copied();
                let m = self.mice.entry(device).or_default();
                m.delta_x = m.delta_x.wrapping_add(dx);
                m.delta_y = m.delta_y.wrapping_add(dy);
                let (w, h) = bounds.unwrap_or((u32::MAX, u32::MAX));
                let max = |n: u32| i32::try_from(n.saturating_sub(1)).unwrap_or(i32::MAX);
                m.cursor_x = m.cursor_x.saturating_add(dx).clamp(0, max(w));
                m.cursor_y = m.cursor_y.saturating_add(dy).clamp(0, max(h));
            }
            RawEvent::Buttons { device, down, up } => {
                self.others += 1;
                let m = self.mice.entry(device).or_default();
                if down & !m.buttons != 0 {
                    self.presses += 1;
                }
                m.buttons = (m.buttons | down) & !up;
            }
            RawEvent::Wheel { device, delta } => {
                let m = self.mice.entry(device).or_default();
                m.wheel_delta = m.wheel_delta.wrapping_add(delta);
            }
        }
    }

    /// The mouse `device` moves in a copy `w` by `h` pixels: its cursor stays inside.
    pub fn set_bounds(&mut self, device: u64, w: u32, h: u32) {
        self.bounds.insert(device, (w, h));
        if let Some(m) = self.mice.get_mut(&device) {
            m.cursor_x = m.cursor_x.clamp(0, i32::try_from(w.saturating_sub(1)).unwrap_or(i32::MAX));
            m.cursor_y = m.cursor_y.clamp(0, i32::try_from(h.saturating_sub(1)).unwrap_or(i32::MAX));
        }
    }
}

/// The session's devices and every copy's block.
pub struct InputHub {
    pads: pad::Pads,
    /// The controllers as last published, and their packet numbers (which change when a
    /// controller's state does).
    last_pads: Vec<(pad::State, u32)>,
    wheels: HashMap<u64, VirtualWheel>,
    pairs: HashMap<u64, u64>,
    /// Whether this hub has ensured the process-wide Raw Input thread is running.
    #[cfg(windows)]
    raw_started: bool,
    /// Off Windows (and in tests) the keyboards and mice come in through `apply_raw`.
    #[cfg(not(windows))]
    kbm: Kbm,
    /// The pane the last `publish_session` gave the combined keyboard and mouse.
    kbm_focus: Option<usize>,
    /// Per-instance standby latch so copies that started in Standby (or had a tentative
    /// pad migrate away) never unplug mid-game while their controller port remains open.
    standby_latched: Vec<bool>,
    /// Cached `PEERPARTY_PAD_STANDBY` setting (true unless explicitly disabled).
    standby_enabled: bool,
}

impl InputHub {
    pub fn new() -> InputHub {
        InputHub {
            pads: pad::Pads::new(),
            last_pads: Vec::new(),
            wheels: HashMap::new(),
            pairs: HashMap::new(),
            #[cfg(windows)]
            raw_started: false,
            #[cfg(not(windows))]
            kbm: Kbm::default(),
            kbm_focus: None,
            standby_latched: Vec::new(),
            standby_enabled: pad_standby_env_enabled(),
        }
    }

    /// Builds the initial `InputSnapshot` for split-screen slot `slot` (including
    /// pre-seated controllers or `INPUT_FLAG_PAD_STANDBY`) so its `InputBlock` can be
    /// published before the game process executes its first instruction.
    pub fn initial_snapshot_for_slot(
        &mut self,
        slot: usize,
        profiles: &[InstanceInputs],
        seat_map: &[Vec<usize>],
    ) -> InputSnapshot {
        let devices = self.devices();
        let has_any_physical_pad = self.pads.has_any_physical_pad();
        let prof = profiles.get(slot).cloned().unwrap_or_default();
        let flat_seats = seat_map.get(slot).map(Vec::as_slice).unwrap_or(&[]);
        let mut snapshot = route_profile_excluding(
            &prof,
            flat_seats,
            false,
            false,
            false,
            None,
            PaneProjection::default(),
            PaneProjection::default(),
            &devices,
            &[],
            &[],
        );
        if self.standby_latched.len() <= slot {
            self.standby_latched.resize(slot + 1, false);
        }
        if compute_pad_standby(
            &prof,
            snapshot.any_pad_connected(),
            has_any_physical_pad,
            self.standby_enabled,
            &mut self.standby_latched[slot],
        ) {
            snapshot.flags |= INPUT_FLAG_PAD_STANDBY;
        }
        snapshot
    }

    /// The controllers, for the overlay (it reads them while open, and for its buttons).
    pub fn pads(&mut self) -> &mut pad::Pads {
        &mut self.pads
    }

    /// Remaps cached `last_pads` entries when `seat_map` renumbers flat seats.
    pub fn remap_last_pads(&mut self, new_len: usize, old_to_new: &[(usize, usize)]) {
        let mut next = vec![(pad::State::default(), 0u32); new_len];
        for &(old, new) in old_to_new {
            if new < new_len && let Some(prev) = self.last_pads.get(old) {
                next[new] = prev.clone();
            }
        }
        self.last_pads = next;
    }

    /// Mouse `mouse` goes with keyboard `keyboard` (`InputAssignment::KeyboardMouse`),
    /// as the session's player picks them.
    #[allow(dead_code)]
    pub fn pair_mouse(&mut self, keyboard: u64, mouse: u64) {
        self.pairs.insert(keyboard, mouse);
    }

    /// A wheel's state, from its reader.
    #[allow(dead_code)]
    pub fn set_wheel(&mut self, device: u64, wheel: VirtualWheel) {
        self.wheels.insert(device, wheel);
    }

    /// Whether Windows reported a device arrival/removal (`WM_DEVICECHANGE`) since the last
    /// check, used to wake XInput polling immediately when a wireless controller turns on.
    pub fn take_device_changed(&self) -> bool {
        #[cfg(windows)]
        {
            raw::DEVICE_CHANGED.swap(false, std::sync::atomic::Ordering::AcqRel)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Starts telling keyboards and mice apart (raw input, on this thread's window
    /// messages), for copies given one.
    fn want_kbm(&mut self) {
        #[cfg(windows)]
        if !self.raw_started {
            // Reuse the single process-wide Raw Input thread so session start/exit
            // never clobbers or removes global `RegisterRawInputDevices` registration.
            raw::ensure_global_monitor();
            self.raw_started = true;
        }
    }

    /// A keyboard or mouse event from a reader other than Windows' raw input.
    #[cfg(not(windows))]
    #[allow(dead_code)]
    pub fn apply_raw(&mut self, e: RawEvent) {
        self.kbm.apply(e);
    }

    fn with_kbm<T>(&mut self, f: impl FnOnce(&mut Kbm) -> T) -> T {
        #[cfg(windows)]
        {
            let mut kbm = raw_kbm().lock().unwrap_or_else(|e| e.into_inner());
            f(&mut kbm)
        }
        #[cfg(not(windows))]
        {
            f(&mut self.kbm)
        }
    }

    /// Keys and mouse buttons pressed so far (`Kbm::presses`).
    pub fn kbm_presses(&mut self) -> u64 {
        self.with_kbm(|k| k.presses)
    }

    /// Non-modifier keyboard keys pressed so far (`Kbm::key_presses`).
    pub fn kbm_key_presses(&mut self) -> u64 {
        self.with_kbm(|k| k.key_presses)
    }

    /// Key and button events so far (`Kbm::others`).
    pub fn kbm_others(&mut self) -> u64 {
        self.with_kbm(|k| k.others)
    }

    /// The pane the last whole publish gave the combined keyboard and mouse, if any.
    #[allow(dead_code)]
    pub fn kbm_focus(&self) -> Option<usize> {
        self.kbm_focus
    }

    /// The devices now: the controllers as the last poll read them (a packet number
    /// moves on for each one whose state changed), the keyboards and mice, the wheels.
    pub fn devices(&mut self) -> Devices {
        let readings = self.pads.readings();
        self.last_pads.resize(readings.len(), (pad::State::default(), 0));
        let mut pads = Vec::with_capacity(readings.len());
        let mut pad_wheels = Vec::with_capacity(readings.len());
        let mut pad_names = Vec::with_capacity(readings.len());
        let mut pad_claim_press = Vec::with_capacity(readings.len());
        for (r, (last, packet)) in readings.iter().zip(self.last_pads.iter_mut()) {
            // A seat whose controller is away: its copy has no controller meanwhile.
            let Some(r) = r else {
                pads.push(VirtualPad::default());
                pad_wheels.push(None);
                pad_names.push(None);
                pad_claim_press.push(false);
                continue;
            };
            if r.state != *last {
                *last = r.state;
                *packet = packet.wrapping_add(1);
            }
            pads.push(reading_pad(r, *packet));
            pad_wheels.push(reading_wheel(r));
            pad_names.push(Some(r.name.clone()));
            pad_claim_press.push(r.claim_press);
        }
        let (keyboards, mice) = self.with_kbm(|k| (k.keyboards.clone(), k.mice.clone()));
        Devices { pads, pad_wheels, pad_names, pad_claim_press, keyboards, mice, wheels: self.wheels.clone(), pairs: self.pairs.clone() }
    }

    /// Updates the lock-free direct routing table used by the dedicated high-priority
    /// Raw Input thread so pinned keyboards and mice write straight into SHM and post
    /// directly to their target game windows with zero host-tick wait.
    pub fn set_direct_routing(&mut self, routing: DirectRouting) {
        if !routing.keyboards.is_empty() || !routing.mice.is_empty() || routing.shared_mouse.is_some() {
            self.want_kbm();
        }
        #[cfg(windows)]
        raw::set_routing(routing);
        #[cfg(not(windows))]
        let _ = routing;
    }

    /// Consumes a pending per-keyboard overlay open request (e.g. `Shift+Tab` pressed on
    /// Keyboard #2 opens Keyboard #2's instance overlay while other copies keep playing).
    pub fn take_overlay_hotkey_instance(&self) -> Option<usize> {
        #[cfg(windows)]
        {
            raw::take_overlay_instance()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Fast mouse/keyboard publish for composable `InstanceInputs` profiles (runs between
    /// full ticks when only mouse/keyboard moved).
    #[allow(clippy::too_many_arguments)]
    pub fn publish_kbm_profiles(
        &mut self,
        instances: &mut [InstanceConn],
        profiles: &[InstanceInputs],
        focus: Option<usize>,
        multi_mouse: bool,
        focus_cursor: Option<(i32, i32)>,
        focus_pane: PaneProjection,
    ) {
        self.kbm_focus = focus;
        let pinned_kbs: Vec<u64> = profiles
            .iter()
            .enumerate()
            .filter(|&(i, p)| p.mode != InstanceInputMode::WatchOnly && instances.get(i).is_some_and(|inst| !inst.gone))
            .filter_map(|(_, p)| match p.keyboard { KbmDeviceBinding::Pinned(k) => Some(k), _ => None })
            .collect();
        let pinned_mice: Vec<u64> = profiles
            .iter()
            .enumerate()
            .filter(|&(i, p)| p.mode != InstanceInputMode::WatchOnly && instances.get(i).is_some_and(|inst| !inst.gone))
            .filter_map(|(_, p)| match p.mouse { KbmDeviceBinding::Pinned(m) => Some(m), _ => None })
            .collect();
        let idle_pane = PaneProjection { compositor_hwnd: focus_pane.compositor_hwnd, ..Default::default() };
        self.with_kbm(|k| {
            for (idx, inst) in instances.iter_mut().enumerate() {
                let Some(block) = inst.input.as_mut() else { continue };
                let Some(mut s) = block.last.filter(|s| s.mode == InputMode::Virtual) else { continue };
                let Some(prof) = profiles.get(idx) else { continue };
                if prof.mode == InstanceInputMode::WatchOnly {
                    continue;
                }
                let is_focus = focus == Some(idx);
                s.pane = idle_pane;
                match prof.keyboard {
                    KbmDeviceBinding::None => s.keyboard = VirtualKeyboard::default(),
                    KbmDeviceBinding::Shared => {
                        if is_focus {
                            let (kb, _) = combined_excluding(&k.keyboards, &k.mice, focus_cursor, &pinned_kbs, &pinned_mice);
                            s.keyboard = kb;
                        } else {
                            s.keyboard = VirtualKeyboard::default();
                        }
                    }
                    KbmDeviceBinding::Pinned(kb_key) => {
                        let mut kb = k.keyboards.get(&kb_key).copied().unwrap_or_default();
                        kb.active = true;
                        kb.device_key = kb_key;
                        s.keyboard = kb;
                    }
                }
                match prof.mouse {
                    KbmDeviceBinding::None => s.mouse = VirtualMouse::default(),
                    KbmDeviceBinding::Shared => {
                        if is_focus {
                            let (_, mut ms) = combined_excluding(&k.keyboards, &k.mice, focus_cursor, &pinned_kbs, &pinned_mice);
                            ms.virtual_cursor = multi_mouse;
                            s.mouse = ms;
                            if !multi_mouse {
                                s.pane = focus_pane;
                            }
                        } else {
                            s.mouse = VirtualMouse::default();
                        }
                    }
                    KbmDeviceBinding::Pinned(ms_key) => {
                        let mut ms = k.mice.get(&ms_key).copied().unwrap_or_default();
                        ms.active = true;
                        ms.device_key = ms_key;
                        ms.virtual_cursor = multi_mouse;
                        s.mouse = ms;
                        if !multi_mouse && is_focus {
                            s.pane = focus_pane;
                        }
                    }
                }
                block.publish(&s);
            }
        });
    }

    /// Full session publish using composable `InstanceInputs` profiles and per-instance
    /// `seat_map` (`0..=8` flat controller seats per instance).
    #[allow(clippy::too_many_arguments)]
    pub fn publish_session_profiles(
        &mut self,
        instances: &mut [InstanceConn],
        profiles: &[InstanceInputs],
        seat_map: &[Vec<usize>],
        open: &[bool],
        pads_held: &[bool],
        focus: Option<usize>,
        multi_mouse: bool,
        focus_cursor: Option<(i32, i32)>,
        focus_pane: PaneProjection,
    ) {
        if !instances.iter().any(|i| i.input.is_some()) {
            return;
        }
        let any_kbm = focus.is_some() || profiles.iter().any(InstanceInputs::has_pinned_kbm);
        if any_kbm {
            self.want_kbm();
        }
        let mut pinned_mice_bounds: Vec<u64> = Vec::new();
        for (idx, inst) in instances.iter().enumerate() {
            if inst.input.is_none() {
                continue;
            }
            if let Some(prof) = profiles.get(idx)
                && let KbmDeviceBinding::Pinned(ms_key) = prof.mouse
                && let Some((w, h)) = inst.screen_size()
            {
                pinned_mice_bounds.push(ms_key);
                self.with_kbm(|k| k.set_bounds(ms_key, w, h));
            }
        }
        if multi_mouse
            && let Some(f) = focus
            && profiles.get(f).is_some_and(|p| p.mouse == KbmDeviceBinding::Shared)
            && let Some((w, h)) = instances.get(f).and_then(|inst| inst.screen_size())
        {
            self.with_kbm(|k| {
                let unpinned: Vec<u64> = k.mice.keys().copied().filter(|id| !pinned_mice_bounds.contains(id)).collect();
                for id in unpinned {
                    k.set_bounds(id, w, h);
                }
            });
        }
        let devices = self.devices();
        let has_any_physical_pad = self.pads.has_any_physical_pad();
        if self.standby_latched.len() < instances.len() {
            self.standby_latched.resize(instances.len(), false);
        }
        let is_open = |i: usize| open.get(i).copied().unwrap_or(false);
        let is_held = |i: usize| pads_held.get(i).copied().unwrap_or(false);
        self.kbm_focus = focus.filter(|&f| !is_open(f));
        let pinned_kbs: Vec<u64> = profiles
            .iter()
            .enumerate()
            .filter(|&(i, p)| p.mode != InstanceInputMode::WatchOnly && instances.get(i).is_some_and(|inst| !inst.gone))
            .filter_map(|(_, p)| match p.keyboard { KbmDeviceBinding::Pinned(k) => Some(k), _ => None })
            .collect();
        let pinned_mice: Vec<u64> = profiles
            .iter()
            .enumerate()
            .filter(|&(i, p)| p.mode != InstanceInputMode::WatchOnly && instances.get(i).is_some_and(|inst| !inst.gone))
            .filter_map(|(_, p)| match p.mouse { KbmDeviceBinding::Pinned(m) => Some(m), _ => None })
            .collect();
        let idle_pane = PaneProjection { compositor_hwnd: focus_pane.compositor_hwnd, ..Default::default() };
        for (idx, inst) in instances.iter_mut().enumerate() {
            let prof = profiles.get(idx).cloned().unwrap_or_default();
            let flat_seats = seat_map.get(idx).map(Vec::as_slice).unwrap_or(&[]);
            let mut snapshot = route_profile_excluding(
                &prof,
                flat_seats,
                is_open(idx),
                self.kbm_focus == Some(idx),
                multi_mouse,
                focus_cursor,
                focus_pane,
                idle_pane,
                &devices,
                &pinned_kbs,
                &pinned_mice,
            );
            if snapshot.mode == InputMode::Virtual
                && compute_pad_standby(
                    &prof,
                    snapshot.any_pad_connected(),
                    has_any_physical_pad,
                    self.standby_enabled,
                    &mut self.standby_latched[idx],
                )
            {
                snapshot.flags |= INPUT_FLAG_PAD_STANDBY;
            }
            if is_held(idx) {
                apply_pad_held(&mut snapshot);
            }
            if let Some(block) = inst.input.as_mut() {
                block.publish(&snapshot);
                if block.note_pad(&snapshot) {
                    let names: Vec<String> = flat_seats
                        .iter()
                        .enumerate()
                        .filter_map(|(port, &flat)| {
                            let p = snapshot.pad_at(port).filter(|p| p.connected)?;
                            let name = devices.pad_names.get(flat).and_then(|n| n.as_deref()).unwrap_or("pad");
                            Some(format!("port {port}={name} (xinput={:?}, hid={:#x}, wgi={:#x})", p.xinput_slot, p.hid_key, p.wgi_id))
                        })
                        .collect();
                    let text = if names.is_empty() && snapshot.is_pad_standby() {
                        "input: this copy's controller moved away; staying in cloaked standby at rest".into()
                    } else if names.is_empty() {
                        "input: this copy's controller(s) went away".into()
                    } else {
                        format!("input: this copy's controller(s): {}", names.join(", "))
                    };
                    inst.send(&peerparty_protocol::ipc::HostMsg::Note { text });
                    inst.send(&peerparty_protocol::ipc::HostMsg::DevicesChanged);
                }
            }
        }
    }

    /// Writes each copy's block from its assignment (`route`). A copy given a keyboard
    /// and mouse starts the raw input reader; its mouse's cursor is kept inside the
    /// copy's screen.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn publish(&mut self, instances: &mut [InstanceConn], overlay_open: bool) {
        let open = vec![overlay_open; instances.len()];
        let held = vec![false; instances.len()];
        self.publish_session(instances, &open, &held, None, None, PaneProjection::default());
    }

    /// Writes each copy's block from its assignment (`route`; `open[i]`: copy `i`'s
    /// overlay is open, and has its input; `pads_held[i]`: buttons from an overlay close
    /// or seat swap are still held), and in a split-screen session (`focus: Some(i)`) also
    /// routes combined keyboard and mouse state to the focused pane (a controller player's,
    /// or the keyboard player's: `ANY_KEYBOARD`) while keeping unfocused panes isolated.
    pub fn publish_session(
        &mut self,
        instances: &mut [InstanceConn],
        open: &[bool],
        pads_held: &[bool],
        focus: Option<usize>,
        focus_cursor: Option<(i32, i32)>,
        focus_pane: PaneProjection,
    ) {
        if !instances.iter().any(|i| i.input.is_some()) {
            return;
        }
        if focus.is_some() {
            self.want_kbm();
        }
        for inst in instances.iter().filter(|i| i.input.is_some()) {
            if let InputAssignment::KeyboardMouse { device_id } = inst.spec.input_assignment
                && device_id != ANY_KEYBOARD
            {
                self.want_kbm();
                let mouse = self.pairs.get(&device_id).copied().unwrap_or(device_id);
                if let Some((w, h)) = inst.screen_size() {
                    self.with_kbm(|k| k.set_bounds(mouse, w, h));
                }
            }
        }
        let devices = self.devices();
        let is_open = |i: usize| open.get(i).copied().unwrap_or(false);
        let is_held = |i: usize| pads_held.get(i).copied().unwrap_or(false);
        self.kbm_focus = focus.filter(|&f| !is_open(f));
        let focused_kbm = self.kbm_focus.map(|_| devices.combined_kbm(focus_cursor));
        let idle_pane = PaneProjection { compositor_hwnd: focus_pane.compositor_hwnd, ..Default::default() };
        for (idx, inst) in instances.iter_mut().enumerate() {
            let mut snapshot = route(&inst.spec.input_assignment, is_open(idx), &devices);
            if is_held(idx) {
                apply_pad_held(&mut snapshot);
            }
            snapshot.pane = idle_pane;
            if let Some((kb, ms)) = focused_kbm
                && focus == Some(idx)
                && matches!(inst.spec.input_assignment, InputAssignment::Controller { .. } | InputAssignment::KeyboardMouse { device_id: ANY_KEYBOARD })
            {
                snapshot.keyboard = kb;
                snapshot.mouse = ms;
                snapshot.pane = focus_pane;
            }
            if let Some(block) = inst.input.as_mut() {
                block.publish(&snapshot);
                if block.note_pad(&snapshot) {
                    let (seat_idx, seat_name) = match inst.spec.input_assignment {
                        InputAssignment::Controller { index } => (
                            Some(index),
                            usize::try_from(index)
                                .ok()
                                .and_then(|i| devices.pad_names.get(i))
                                .and_then(|n| n.as_deref()),
                        ),
                        _ => (None, None),
                    };
                    let text = match (snapshot.pad.connected, seat_idx, seat_name) {
                        (true, Some(seat), Some(name)) => format!(
                            "input: this copy's controller (seat {seat}) is {name} (xinput_slot={:?}, hid_key={:#x})",
                            snapshot.pad.xinput_slot, snapshot.pad.hid_key
                        ),
                        (true, _, _) => format!(
                            "input: this copy's controller connected (xinput_slot={:?}, hid_key={:#x})",
                            snapshot.pad.xinput_slot, snapshot.pad.hid_key
                        ),
                        (false, Some(seat), _) => format!("input: this copy's controller (seat {seat}) went away"),
                        (false, None, _) => "input: this copy's controller went away".into(),
                    };
                    inst.send(&peerparty_protocol::ipc::HostMsg::Note { text });
                    inst.send(&peerparty_protocol::ipc::HostMsg::DevicesChanged);
                }
            }
        }
    }
}

/// Holds all controller ports at rest after an overlay close or seat swap while keeping
/// `connected`, `xinput_slot`, `hid_key`, and `wgi_id` intact for seat tracking.
fn apply_pad_held(snapshot: &mut InputSnapshot) {
    if snapshot.mode != InputMode::Virtual {
        return;
    }
    snapshot.flags |= INPUT_FLAG_PAD_HELD;
    snapshot.flags &= !INPUT_FLAG_CLAIM_PRESS;
    snapshot.pad_claim_mask = 0;
    let zero = |p: &mut VirtualPad| {
        p.buttons = 0;
        p.left_trigger = 0;
        p.right_trigger = 0;
        p.thumb_lx = 0;
        p.thumb_ly = 0;
        p.thumb_rx = 0;
        p.thumb_ry = 0;
    };
    zero(&mut snapshot.pad);
    for p in &mut snapshot.pads {
        zero(p);
    }
}

/// Enumerates all connected physical keyboards and mice with friendly product names and
/// live Touch-to-Identify activity readouts (safe to call from the launcher UI or overlay).
pub fn list_kbm_devices() -> Vec<KbmDeviceInfo> {
    #[cfg(windows)]
    {
        raw::list_devices()
    }
    #[cfg(unix)]
    {
        crate::backend::linux::pads::list_kbm_devices()
    }
    #[cfg(not(any(windows, unix)))]
    {
        Vec::new()
    }
}

/// Starts the background Raw Input listener for Touch-to-Identify in the launcher UI
/// (idempotent; shares the same dedicated thread).
#[cfg(windows)]
pub fn ensure_kbm_monitor() {
    raw::ensure_global_monitor();
}

#[cfg(not(windows))]
pub fn ensure_kbm_monitor() {}

/// The keyboards and mice raw input has seen, written by `RawInput`'s dedicated thread.
#[cfg(windows)]
fn raw_kbm() -> &'static std::sync::Mutex<Kbm> {
    static KBM: std::sync::OnceLock<std::sync::Mutex<Kbm>> = std::sync::OnceLock::new();
    KBM.get_or_init(Default::default)
}

/// Dedicated high-priority (`THREAD_PRIORITY_HIGHEST`) Windows Raw Input engine:
/// reads every physical keyboard and mouse by persistent `kbm_device_key`, updates
/// lock-free `FastKeyboardBlock` / `FastMouseBlock` directly inside `WM_INPUT` (zero
/// host-tick wait), posts keyboard/mouse messages directly to pinned target HWNDs,
/// and tracks live Touch-to-Identify pulses for the Input Stage UI.
#[cfg(windows)]
pub struct RawInput {
    thread_id: u32,
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
mod raw {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Instant;

    use peerparty_protocol::input_shm::{
        MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2, kbm_device_key,
    };
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    // Wake events are signaled via `gpu::WakeHandle::signal`.
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, MapVirtualKeyW, ToUnicodeEx};
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, HRAWINPUT, RAWINPUT, RAWINPUTDEVICELIST,
        RAWINPUTHEADER, RID_INPUT, RIDI_DEVICENAME,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, PostMessageW, WM_CHAR, WM_DEVICECHANGE, WM_INPUT, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
        WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    use super::{DirectRouting, KbmDeviceInfo, KbmKind, RawEvent};

    /// Set on any `WM_DEVICECHANGE` so `Pads` retries disconnected XInput slots immediately
    /// instead of waiting out the 2-second backoff, and caches refresh.
    pub(super) static DEVICE_CHANGED: AtomicBool = AtomicBool::new(false);
    static DEVICE_CACHE_GEN: AtomicU64 = AtomicU64::new(1);

    /// Shared RCU routing table updated by `SessionHost`, read lock-free on the Raw Input
    /// thread via version-checked thread-local cache.
    static ROUTING_VER: AtomicU64 = AtomicU64::new(0);
    static ROUTING: OnceLock<Mutex<Arc<DirectRouting>>> = OnceLock::new();
    /// Pending per-keyboard overlay open request (`instance_idx + 1`, `0` = none).
    static OVERLAY_REQ: AtomicU32 = AtomicU32::new(0);

    fn routing_store() -> &'static Mutex<Arc<DirectRouting>> {
        ROUTING.get_or_init(|| Mutex::new(Arc::new(DirectRouting::default())))
    }

    pub(super) fn set_routing(r: DirectRouting) {
        *routing_store().lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(r);
        ROUTING_VER.fetch_add(1, Ordering::Release);
    }

    pub(super) fn take_overlay_instance() -> Option<usize> {
        let v = OVERLAY_REQ.swap(0, Ordering::AcqRel);
        v.checked_sub(1).map(|i| i as usize)
    }

    /// Live per-device Touch-to-Identify activity timestamps & short labels.
    struct ActivityMap {
        entries: HashMap<u64, (u64, String)>,
    }

    fn activity_store() -> &'static Mutex<ActivityMap> {
        static ACT: OnceLock<Mutex<ActivityMap>> = OnceLock::new();
        ACT.get_or_init(|| Mutex::new(ActivityMap { entries: HashMap::new() }))
    }

    fn mono_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
    }

    fn note_activity(key: u64, label: &str) {
        if key == 0 {
            return;
        }
        let now = mono_ms();
        if let Ok(mut map) = activity_store().try_lock() {
            if map.entries.len() > 64 {
                map.entries.retain(|_, (t, _)| now.saturating_sub(*t) < 5_000);
            }
            map.entries.insert(key, (now, label.to_string()));
        }
    }

    fn vk_short_label(vk: u8) -> String {
        match vk {
            0x30..=0x39 | 0x41..=0x5A => (vk as char).to_string(),
            0x20 => "Space".into(),
            0x0D => "Enter".into(),
            0x1B => "Esc".into(),
            0x09 => "Tab".into(),
            0x08 => "Bksp".into(),
            0x25 => "Left".into(),
            0x26 => "Up".into(),
            0x27 => "Right".into(),
            0x28 => "Down".into(),
            0xA0 | 0xA1 | 0x10 => "Shift".into(),
            0xA2 | 0xA3 | 0x11 => "Ctrl".into(),
            0xA4 | 0xA5 | 0x12 => "Alt".into(),
            0x70..=0x7B => format!("F{}", vk - 0x6F),
            _ => format!("Key {vk:#02X}"),
        }
    }

    const RIM_TYPEMOUSE: u32 = 0;
    const RIM_TYPEKEYBOARD: u32 = 1;
    const RI_KEY_BREAK: u16 = 1;
    const RI_KEY_E0: u16 = 2;
    const MOUSE_MOVE_ABSOLUTE: u16 = 1;
    const RI_MOUSE_WHEEL: u16 = 0x0400;
    /// `RI_MOUSE_*` down and up bits, each with its `MOUSE_*` button.
    const BUTTONS: [(u16, u16, u32); 5] = [
        (0x0001, 0x0002, MOUSE_LEFT),
        (0x0004, 0x0008, MOUSE_RIGHT),
        (0x0010, 0x0020, MOUSE_MIDDLE),
        (0x0040, 0x0080, MOUSE_X1),
        (0x0100, 0x0200, MOUSE_X2),
    ];

    /// Resolves a Raw Input `HANDLE` to its device interface path (`RIDI_DEVICENAME`).
    fn device_path_of(hdev: isize) -> Option<String> {
        if hdev == 0 {
            return None;
        }
        let mut len = 0u32;
        unsafe { GetRawInputDeviceInfoW(hdev as _, RIDI_DEVICENAME, std::ptr::null_mut(), &mut len) };
        if len == 0 || len > 1024 {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let got = unsafe { GetRawInputDeviceInfoW(hdev as _, RIDI_DEVICENAME, buf.as_mut_ptr().cast(), &mut len) };
        if got == u32::MAX || got == 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(got as usize);
        let s = String::from_utf16_lossy(&buf[..end]);
        (!s.trim().is_empty()).then_some(s)
    }

    /// Combines HID manufacturer and product strings into a clean display name without
    /// duplicating the brand when the product string already includes it.
    pub(super) fn combine_hid_name(mfg: &str, prod: &str, kind: KbmKind) -> Option<String> {
        let mfg = mfg.trim();
        let prod = prod.trim();
        match (mfg.is_empty(), prod.is_empty()) {
            (false, false) => {
                let prod_low = prod.to_lowercase();
                let mfg_low = mfg.to_lowercase();
                let brand_word = mfg_low
                    .split_whitespace()
                    .next()
                    .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
                    .unwrap_or("");
                if prod_low.contains(&mfg_low) || (brand_word.len() >= 3 && prod_low.contains(brand_word)) {
                    Some(prod.to_string())
                } else {
                    Some(format!("{mfg} {prod}"))
                }
            }
            (true, false) => Some(prod.to_string()),
            (false, true) => Some(match kind {
                KbmKind::Keyboard => format!("{mfg} Keyboard"),
                KbmKind::Mouse => format!("{mfg} Mouse"),
            }),
            (true, true) => None,
        }
    }

    /// Reads friendly HID manufacturer + product name from a device interface path (no read access needed).
    fn friendly_kbm_name(path: &str, kind: KbmKind, ordinal: usize) -> (String, String) {
        let lower = path.to_ascii_lowercase();
        let badge = if lower.contains("acpi") || lower.contains("i8042") || lower.contains("ps2") {
            "PS/2"
        } else if lower.contains("bth") || lower.contains("00001124") || lower.contains("00001812") {
            "Bluetooth"
        } else if lower.contains("hid#") {
            "USB"
        } else {
            "HID"
        }
        .to_string();
        if lower.contains("hid#") {
            use windows_sys::Win32::Devices::HumanInterfaceDevice::{HidD_GetManufacturerString, HidD_GetProductString};
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let h = unsafe { CreateFileW(wide.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
            if h != INVALID_HANDLE_VALUE {
                let mut mfg_buf = [0u16; 128];
                let mut prod_buf = [0u16; 128];
                let mfg_ok = unsafe { HidD_GetManufacturerString(h, mfg_buf.as_mut_ptr().cast(), (mfg_buf.len() * 2) as u32) };
                let prod_ok = unsafe { HidD_GetProductString(h, prod_buf.as_mut_ptr().cast(), (prod_buf.len() * 2) as u32) };
                unsafe { CloseHandle(h) };
                let mfg = if mfg_ok {
                    let n = mfg_buf.iter().position(|&c| c == 0).unwrap_or(mfg_buf.len());
                    String::from_utf16_lossy(&mfg_buf[..n])
                } else {
                    String::new()
                };
                let prod = if prod_ok {
                    let n = prod_buf.iter().position(|&c| c == 0).unwrap_or(prod_buf.len());
                    String::from_utf16_lossy(&prod_buf[..n])
                } else {
                    String::new()
                };
                if let Some(name) = combine_hid_name(&mfg, &prod, kind) {
                    return (name, badge);
                }
            }
        }
        let fallback = match kind {
            KbmKind::Keyboard => format!("Keyboard #{ordinal}"),
            KbmKind::Mouse => format!("Mouse #{ordinal}"),
        };
        (fallback, badge)
    }

    /// Filters out software/virtual KBM drivers (root-enumerated `ROOT\...`, software `SWD\...`,
    /// RDP / Terminal Services, and virtual HID drivers) so only real hardware appears in Input Stage.
    pub(super) fn is_virtual_ghost(path: &str) -> bool {
        let l = path.to_ascii_lowercase();
        let body = l.strip_prefix(r"\\?\").or_else(|| l.strip_prefix(r"\??\")).unwrap_or(&l);
        if body.starts_with("root#") || body.starts_with("root\\") || body.starts_with("swd#") || body.starts_with("swd\\") {
            return true;
        }
        l.contains("rdp_kbd")
            || l.contains("rdp_mou")
            || l.contains("ts_mouse")
            || l.contains("ts_kbd")
            || l.contains("virtual_keyboard")
            || l.contains("virtual_mouse")
            || l.contains("virtualkeyboard")
            || l.contains("virtualmouse")
            || l.contains("vmulti")
    }

    /// Enumerates all physical keyboards and mice with friendly names & Touch-to-Identify status.
    pub(super) fn list_devices() -> Vec<KbmDeviceInfo> {
        let mut n = 0u32;
        if unsafe { GetRawInputDeviceList(std::ptr::null_mut(), &mut n, size_of::<RAWINPUTDEVICELIST>() as u32) } == u32::MAX || n == 0 {
            return Vec::new();
        }
        let mut list: Vec<RAWINPUTDEVICELIST> = vec![unsafe { std::mem::zeroed() }; n as usize + 8];
        let mut cap = list.len() as u32;
        let got = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut cap, size_of::<RAWINPUTDEVICELIST>() as u32) };
        if got == u32::MAX {
            return Vec::new();
        }
        list.truncate(got as usize);
        let now = mono_ms();
        let act_snap: HashMap<u64, (u64, String)> = activity_store().lock().unwrap_or_else(|e| e.into_inner()).entries.clone();
        let mut out = Vec::new();
        let mut seen_keys = std::collections::HashSet::new();
        let (mut kb_ord, mut ms_ord) = (0usize, 0usize);
        for d in list {
            let kind = match d.dwType {
                RIM_TYPEKEYBOARD => KbmKind::Keyboard,
                RIM_TYPEMOUSE => KbmKind::Mouse,
                _ => continue,
            };
            let Some(path) = device_path_of(d.hDevice as isize) else { continue };
            if is_virtual_ghost(&path) {
                continue;
            }
            let key = kbm_device_key(&path);
            if key == 0 || !seen_keys.insert(key) {
                continue;
            }
            let ord = match kind {
                KbmKind::Keyboard => {
                    kb_ord += 1;
                    kb_ord
                }
                KbmKind::Mouse => {
                    ms_ord += 1;
                    ms_ord
                }
            };
            let (label, badge) = friendly_kbm_name(&path, kind, ord);
            let token = match kind {
                KbmKind::Keyboard => format!("kb:{key:016x}"),
                KbmKind::Mouse => format!("mouse:{key:016x}"),
            };
            let (active, last_activity) = match act_snap.get(&key) {
                Some((t, lbl)) if now.saturating_sub(*t) < 700 => (true, lbl.clone()),
                _ => (false, String::new()),
            };
            out.push(KbmDeviceInfo { key, token, kind, label, badge, active, last_activity });
        }
        // Disambiguate identical product names ("Logitech G502" -> "Logitech G502 #1", "#2").
        let mut counts: HashMap<(KbmKind, String), usize> = HashMap::new();
        for d in &out {
            *counts.entry((d.kind, d.label.clone())).or_insert(0) += 1;
        }
        let mut seen_idx: HashMap<(KbmKind, String), usize> = HashMap::new();
        for d in &mut out {
            if counts.get(&(d.kind, d.label.clone())).copied().unwrap_or(0) > 1 {
                let idx = seen_idx.entry((d.kind, d.label.clone())).or_insert(0);
                *idx += 1;
                d.label = format!("{} #{}", d.label, *idx);
            }
        }
        out
    }

    /// Ensures a lightweight global Raw Input listener is running for launcher UI
    /// Touch-to-Identify even before a split-screen session starts.
    pub(super) fn ensure_global_monitor() {
        static GLOBAL: OnceLock<Option<super::RawInput>> = OnceLock::new();
        let _ = GLOBAL.get_or_init(super::RawInput::start);
    }

    /// Per-thread state on the dedicated `peerparty-rawinput` thread (zero locks on hot path!).
    pub(super) struct ThreadState {
        dev_gen: u64,
        /// `hDevice -> stable kbm_device_key`
        dev_keys: HashMap<isize, u64>,
        routing_ver: u64,
        pub(super) routing: Arc<DirectRouting>,
        /// Per-pinned-keyboard Win32 256-byte key state for independent `ToUnicodeEx`.
        kb_states: HashMap<u64, [u8; 256]>,
        /// Per-pinned-mouse virtual cursor coordinates `(cx, cy)` & coalesced move seq.
        mouse_pos: HashMap<u64, (i32, i32)>,
        mouse_move_posted: HashMap<u64, (u32, Instant)>,
    }

    impl Default for ThreadState {
        fn default() -> Self {
            Self {
                dev_gen: 0,
                dev_keys: HashMap::new(),
                routing_ver: 0,
                routing: Arc::new(DirectRouting::default()),
                kb_states: HashMap::new(),
                mouse_pos: HashMap::new(),
                mouse_move_posted: HashMap::new(),
            }
        }
    }

    thread_local! {
        static TLS: RefCell<ThreadState> = RefCell::new(ThreadState::default());
    }

    /// A keyboard's raw report as a key: Shift, Ctrl and Alt as the side they are
    /// (VK_LSHIFT ... VK_RMENU: raw input says only VK_SHIFT, the scan code or the E0
    /// prefix tells the side). None for the 0xFF Windows sends for a key that is part
    /// of another (an escape sequence's first half).
    pub(super) fn key_event(device: u64, vkey: u16, make: u16, flags: u16) -> Option<RawEvent> {
        let e0 = flags & RI_KEY_E0 != 0;
        let vk = match vkey {
            0x10 => if make == 0x36 { 0xA1 } else { 0xA0 },
            0x11 => if e0 { 0xA3 } else { 0xA2 },
            0x12 => if e0 { 0xA5 } else { 0xA4 },
            0xFF => return None,
            v => u8::try_from(v).ok()?,
        };
        Some(RawEvent::Key { device, vk, down: flags & RI_KEY_BREAK == 0 })
    }

    /// The events in a mouse's raw report: its button changes, wheel and motion.
    pub(super) fn mouse_events(device: u64, flags: u16, button_flags: u16, button_data: u16, dx: i32, dy: i32) -> Vec<RawEvent> {
        let mut out = Vec::new();
        let (down, up) = BUTTONS.iter().fold((0, 0), |(d, u), (bd, bu, b)| (d | if button_flags & bd != 0 { *b } else { 0 }, u | if button_flags & bu != 0 { *b } else { 0 }));
        if down | up != 0 {
            out.push(RawEvent::Buttons { device, down, up });
        }
        if button_flags & RI_MOUSE_WHEEL != 0 {
            out.push(RawEvent::Wheel { device, delta: i32::from(button_data as i16) });
        }
        // A tablet's absolute positions aren't motion.
        if flags & MOUSE_MOVE_ABSOLUTE == 0 && (dx != 0 || dy != 0) {
            out.push(RawEvent::Motion { device, dx, dy });
        }
        out
    }

    fn resolve_key(st: &mut ThreadState, hdev: isize) -> u64 {
        let cur_gen = DEVICE_CACHE_GEN.load(Ordering::Acquire);
        if st.dev_gen != cur_gen {
            st.dev_gen = cur_gen;
            st.dev_keys.clear();
        }
        if let Some(&k) = st.dev_keys.get(&hdev) {
            return k;
        }
        let key = device_path_of(hdev).map_or(0, |p| kbm_device_key(&p));
        let key = if key != 0 { key } else { hdev as usize as u64 };
        if st.dev_keys.len() >= 64 {
            st.dev_keys.clear();
        }
        st.dev_keys.insert(hdev, key);
        key
    }

    fn release_held_keys(st: &mut ThreadState, device: u64, target: &super::DirectKbTarget) {
        let Some(state) = st.kb_states.get_mut(&device) else { return };
        if let Some(fk) = target.mapping.fast_keyboard() {
            fk.clear_keys();
        }
        let hwnd = target.hwnd as HWND;
        let is_alt = state[0x12] != 0;
        if !hwnd.is_null() {
            for vk in 1u8..=254 {
                if state[vk as usize] != 0 {
                    let has_sided = match vk {
                        0x10 => state[0xA0] != 0 || state[0xA1] != 0,
                        0x11 => state[0xA2] != 0 || state[0xA3] != 0,
                        0x12 => state[0xA4] != 0 || state[0xA5] != 0,
                        _ => false,
                    };
                    if has_sided {
                        continue;
                    }
                    let scan = unsafe { MapVirtualKeyW(u32::from(vk), 0) } as u16;
                    let lp = make_key_lparam(scan, 0, false);
                    let msg = if is_alt && vk != 0x12 { WM_SYSKEYUP } else { WM_KEYUP };
                    unsafe { PostMessageW(hwnd, msg, vk as WPARAM, lp) };
                }
            }
        }
        *state = [0u8; 256];
    }

    fn refresh_routing(st: &mut ThreadState) {
        let ver = ROUTING_VER.load(Ordering::Acquire);
        if st.routing_ver != ver {
            let next = routing_store().lock().unwrap_or_else(|e| e.into_inner()).clone();
            let old_paused = st.routing.paused;
            let old_routing = std::mem::replace(&mut st.routing, next);
            for (&dev, old_target) in &old_routing.keyboards {
                if !old_paused && old_target.active {
                    let still_same = !st.routing.paused
                        && st.routing.keyboards.get(&dev).is_some_and(|t| t.active && t.hwnd == old_target.hwnd);
                    if !still_same {
                        release_held_keys(st, dev, old_target);
                    }
                }
            }
            if !st.routing.paused {
                let mut init_vc = |key: u64, target: &super::DirectMouseTarget, was_vc: bool| {
                    if target.active && target.virtual_cursor && !was_vc {
                        let w = target.client_w.max(1) as i32;
                        let h = target.client_h.max(1) as i32;
                        let pos = st.mouse_pos.entry(key).or_insert((w / 2, h / 2));
                        pos.0 = pos.0.clamp(0, w - 1);
                        pos.1 = pos.1.clamp(0, h - 1);
                        if let Some(fm) = target.mapping.fast_mouse() {
                            fm.record_motion(0, 0, pos.0, pos.1);
                        }
                        if let Some(wake) = target.wake_event.as_ref() {
                            wake.signal();
                        }
                    }
                };
                for (&dev, target) in &st.routing.mice {
                    let was_vc = !old_paused && old_routing.mice.get(&dev).is_some_and(|t| t.active && t.virtual_cursor);
                    init_vc(dev, target, was_vc);
                }
                if let Some(target) = st.routing.shared_mouse.as_ref() {
                    let was_vc = !old_paused && old_routing.shared_mouse.as_ref().is_some_and(|t| t.active && t.virtual_cursor);
                    init_vc(0, target, was_vc);
                }
            }
            st.routing_ver = ver;
        }
    }

    fn make_key_lparam(make: u16, flags: u16, down: bool) -> LPARAM {
        let scan = (make as usize & 0xFF) << 16;
        let ext = if flags & RI_KEY_E0 != 0 { 1usize << 24 } else { 0 };
        let up = if down { 0 } else { (1usize << 30) | (1usize << 31) };
        (1usize | scan | ext | up | peerparty_protocol::session::FORWARDED_KEY as usize) as LPARAM
    }

    fn direct_keyboard(st: &mut ThreadState, device: u64, vk: u8, make: u16, flags: u16, down: bool) {
        let Some(target) = st.routing.keyboards.get(&device).cloned() else { return };
        if st.routing.paused || !target.active {
            // Still apply key-up transitions to `kb_states` so modifiers/keys released
            // while paused or while an overlay is open never stick when resuming.
            if !down && let Some(state) = st.kb_states.get_mut(&device) {
                state[vk as usize] = 0;
                if let 0xA0..=0xA5 = vk {
                    let left = (vk & !1) as usize;
                    let generic = (0x10 + (vk - 0xA0) / 2) as usize;
                    state[generic] = if state[left] != 0 || state[left + 1] != 0 { 0x80 } else { 0 };
                }
            }
            return;
        }
        // Per-keyboard Win32 modifier table so Keyboard #1's Shift never leaks into Keyboard #2's WM_CHAR!
        let state = st.kb_states.entry(device).or_insert([0u8; 256]);
        state[vk as usize] = if down { 0x80 } else { 0 };
        if let 0xA0..=0xA5 = vk {
            let left = (vk & !1) as usize;
            let generic = (0x10 + (vk - 0xA0) / 2) as usize;
            state[generic] = if state[left] != 0 || state[left + 1] != 0 { 0x80 } else { 0 };
        }
        // Per-keyboard Shift+Tab opens THAT keyboard's instance overlay without interrupting others.
        if down && vk == 0x09 && state[0x10] != 0 && state[0x11] == 0 && state[0x12] == 0 {
            // Clear VK_TAB before releasing held keys so we don't post an unmatched WM_KEYUP for Tab.
            state[0x09] = 0;
            OVERLAY_REQ.store(target.instance_idx as u32 + 1, Ordering::Release);
            release_held_keys(st, device, &target);
            return;
        }
        // Lock-free direct SHM write (0 host-tick wait!).
        if let Some(fk) = target.mapping.fast_keyboard() {
            fk.set_key(vk, down);
            if let 0xA0..=0xA5 = vk {
                let generic = 0x10 + (vk - 0xA0) / 2;
                fk.set_key(generic, state[generic as usize] != 0);
            }
        }
        if target.hwnd == 0 {
            return;
        }
        let hwnd = target.hwnd as HWND;
        let is_alt = state[0x12] != 0;
        let msg = match (down, is_alt) {
            (true, false) => WM_KEYDOWN,
            (false, false) => WM_KEYUP,
            (true, true) => WM_SYSKEYDOWN,
            (false, true) => WM_SYSKEYUP,
        };
        let lp = make_key_lparam(make, flags, down);
        unsafe { PostMessageW(hwnd, msg, vk as WPARAM, lp) };
        if down {
            let mut chars = [0u16; 4];
            let scan = if make != 0 { u32::from(make) } else { unsafe { MapVirtualKeyW(u32::from(vk), 0) } };
            let layout = unsafe { GetKeyboardLayout(0) };
            let n = unsafe { ToUnicodeEx(u32::from(vk), scan, state.as_ptr(), chars.as_mut_ptr(), chars.len() as i32, 0, layout) };
            if n > 0 {
                for &ch in &chars[..(n as usize).min(chars.len())] {
                    if ch >= 0x20 || ch == 0x08 || ch == 0x0D || ch == 0x09 {
                        unsafe { PostMessageW(hwnd, WM_CHAR, ch as WPARAM, lp) };
                    }
                }
            }
        }
    }

    pub(super) fn direct_mouse(st: &mut ThreadState, device: u64, events: &[RawEvent]) {
        let (target, pos_key) = match st.routing.mice.get(&device) {
            Some(t) => (t.clone(), device),
            None => match st.routing.shared_mouse.as_ref() {
                Some(t) => (t.clone(), 0u64),
                None => return,
            },
        };
        if st.routing.paused || !target.active {
            return;
        }
        let w = target.client_w.max(1);
        let h = target.client_h.max(1);
        let pos = st.mouse_pos.entry(pos_key).or_insert((w as i32 / 2, h as i32 / 2));
        if target.virtual_cursor
            && let Some(fm) = target.mapping.fast_mouse()
        {
            let shm_pos = fm.cursor_xy();
            if shm_pos != *pos {
                *pos = shm_pos;
            }
        }
        let mut moved = false;
        let hwnd = target.hwnd as HWND;
        for &ev in events {
            match ev {
                RawEvent::Motion { dx, dy, .. } => {
                    if target.virtual_cursor {
                        pos.0 = pos.0.saturating_add(dx).clamp(0, w as i32 - 1);
                        pos.1 = pos.1.saturating_add(dy).clamp(0, h as i32 - 1);
                        if let Some(fm) = target.mapping.fast_mouse() {
                            fm.record_motion(dx, dy, pos.0, pos.1);
                        }
                    } else if let Some(fm) = target.mapping.fast_mouse() {
                        // Live OS cursor mode: write raw deltas at full hardware polling
                        // rate without touching `cursor_packed` (live OS cursor owns that).
                        fm.record_delta(dx, dy);
                    }
                    moved = true;
                }
                RawEvent::Buttons { down, up, .. } => {
                    if let Some(fm) = target.mapping.fast_mouse() {
                        fm.record_buttons(down, up);
                    }
                    if target.virtual_cursor && !hwnd.is_null() {
                        let lp = ((pos.0 as u16 as u32) | ((pos.1 as u16 as u32) << 16)) as LPARAM;
                        let mk = target.mapping.fast_mouse().map_or(0, |fm| {
                            let b = fm.buttons.load(Ordering::Relaxed);
                            let mut w = 0usize;
                            if b & MOUSE_LEFT != 0 { w |= 0x0001; }
                            if b & MOUSE_RIGHT != 0 { w |= 0x0002; }
                            if b & MOUSE_MIDDLE != 0 { w |= 0x0010; }
                            if b & MOUSE_X1 != 0 { w |= 0x0020; }
                            if b & MOUSE_X2 != 0 { w |= 0x0040; }
                            w
                        });
                        for (bit, dmsg, umsg, xhi) in [
                            (MOUSE_LEFT, WM_LBUTTONDOWN, WM_LBUTTONUP, 0usize),
                            (MOUSE_RIGHT, WM_RBUTTONDOWN, WM_RBUTTONUP, 0usize),
                            (MOUSE_MIDDLE, WM_MBUTTONDOWN, WM_MBUTTONUP, 0usize),
                            (MOUSE_X1, WM_XBUTTONDOWN, WM_XBUTTONUP, 1usize << 16),
                            (MOUSE_X2, WM_XBUTTONDOWN, WM_XBUTTONUP, 2usize << 16),
                        ] {
                            if down & bit != 0 {
                                unsafe { PostMessageW(hwnd, dmsg, mk | xhi, lp) };
                            }
                            if up & bit != 0 {
                                unsafe { PostMessageW(hwnd, umsg, mk | xhi, lp) };
                            }
                        }
                    }
                }
                RawEvent::Wheel { delta, .. } => {
                    if let Some(fm) = target.mapping.fast_mouse() {
                        fm.record_wheel(delta);
                    }
                    if target.virtual_cursor && !hwnd.is_null() {
                        let mut pt = POINT { x: pos.0, y: pos.1 };
                        unsafe { ClientToScreen(hwnd, &mut pt) };
                        let lp = ((pt.x as u16 as u32) | ((pt.y as u16 as u32) << 16)) as LPARAM;
                        let wp = ((delta as i16 as u16 as usize) << 16) as WPARAM;
                        unsafe { PostMessageW(hwnd, WM_MOUSEWHEEL, wp, lp) };
                    }
                }
                RawEvent::Key { .. } => {}
            }
        }
        if moved && target.virtual_cursor {
            // Wake GPU compositor immediately so the virtual cursor renders on the very next VBlank.
            if let Some(wake) = target.wake_event.as_ref() {
                wake.signal();
            }
            if !hwnd.is_null() {
                let (cx, cy) = *pos;
                let lp = ((cx as u16 as u32) | ((cy as u16 as u32) << 16)) as LPARAM;
                let mk = target.mapping.fast_mouse().map_or(0usize, |fm| {
                    let b = fm.buttons.load(Ordering::Relaxed);
                    let mut w = 0usize;
                    if b & MOUSE_LEFT != 0 { w |= 0x0001; }
                    if b & MOUSE_RIGHT != 0 { w |= 0x0002; }
                    if b & MOUSE_MIDDLE != 0 { w |= 0x0010; }
                    if b & MOUSE_X1 != 0 { w |= 0x0020; }
                    if b & MOUSE_X2 != 0 { w |= 0x0040; }
                    w
                });
                let post = if let Some(ch) = target.mapping.cursor_channel() {
                    let seq = ch.record_move(mk as u32, cx, cy);
                    let in_flight = st.mouse_move_posted.get(&pos_key).is_some_and(|&(last, at)| {
                        ch.coalescing_active() && last != 0 && !ch.is_move_acked(last) && at.elapsed().as_millis() < 16
                    });
                    if in_flight {
                        false
                    } else {
                        st.mouse_move_posted.insert(pos_key, (seq, Instant::now()));
                        true
                    }
                } else {
                    true
                };
                if post {
                    unsafe { PostMessageW(hwnd, WM_MOUSEMOVE, mk, lp) };
                }
            }
        }
    }

    pub(super) unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_DEVICECHANGE {
            DEVICE_CHANGED.store(true, Ordering::Release);
            DEVICE_CACHE_GEN.fetch_add(1, Ordering::Release);
        } else if m == WM_INPUT {
            let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
            let mut size = size_of::<RAWINPUT>() as u32;
            let got = unsafe { GetRawInputData(l as HRAWINPUT, RID_INPUT, (&mut raw as *mut RAWINPUT).cast(), &mut size, size_of::<RAWINPUTHEADER>() as u32) };
            if got != u32::MAX && got as usize >= size_of::<RAWINPUTHEADER>() {
                let hdev = raw.header.hDevice as isize;
                let dw_type = raw.header.dwType;
                TLS.with(|cell| {
                    let mut st = cell.borrow_mut();
                    refresh_routing(&mut st);
                    let device = resolve_key(&mut st, hdev);
                    match dw_type {
                        RIM_TYPEKEYBOARD => {
                            let k = unsafe { raw.data.keyboard };
                            if let Some(ev) = key_event(device, k.VKey, k.MakeCode, k.Flags) {
                                if let RawEvent::Key { vk, down, .. } = ev {
                                    if down {
                                        note_activity(device, &vk_short_label(vk));
                                    }
                                    direct_keyboard(&mut st, device, vk, k.MakeCode, k.Flags, down);
                                }
                                let mut kbm = super::raw_kbm().lock().unwrap_or_else(|e| e.into_inner());
                                kbm.apply(ev);
                            }
                        }
                        RIM_TYPEMOUSE => {
                            let ms = unsafe { raw.data.mouse };
                            let b = unsafe { ms.Anonymous.Anonymous };
                            let events = mouse_events(device, ms.usFlags, b.usButtonFlags, b.usButtonData, ms.lLastX, ms.lLastY);
                            if !events.is_empty() {
                                for &ev in &events {
                                    match ev {
                                        RawEvent::Buttons { down, .. } if down != 0 => {
                                            let lbl = if down & MOUSE_LEFT != 0 {
                                                "L-Click"
                                            } else if down & MOUSE_RIGHT != 0 {
                                                "R-Click"
                                            } else if down & MOUSE_MIDDLE != 0 {
                                                "M-Click"
                                            } else {
                                                "Click"
                                            };
                                            note_activity(device, lbl);
                                        }
                                        RawEvent::Motion { .. } => note_activity(device, "Moving"),
                                        RawEvent::Wheel { .. } => note_activity(device, "Scroll"),
                                        _ => {}
                                    }
                                }
                                direct_mouse(&mut st, device, &events);
                                let mut kbm = super::raw_kbm().lock().unwrap_or_else(|e| e.into_inner());
                                for ev in events {
                                    kbm.apply(ev);
                                }
                            }
                        }
                        _ => {}
                    }
                });
            }
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }
}

#[cfg(windows)]
impl RawInput {
    /// Starts the dedicated high-priority Raw Input thread (`THREAD_PRIORITY_HIGHEST`)
    /// owning the `HWND_MESSAGE` window so `WM_INPUT` wakes immediately with zero
    /// host-tick latency.
    fn start() -> Option<RawInput> {
        use std::sync::mpsc;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE, RegisterRawInputDevices};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, RegisterClassW, WNDCLASSW,
        };
        let (tx, rx) = mpsc::channel::<Option<u32>>();
        let join = std::thread::Builder::new()
            .name("peerparty-rawinput".into())
            .spawn(move || {
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                static CLASS: std::sync::Once = std::sync::Once::new();
                let class: Vec<u16> = "peerparty-rawinput".encode_utf16().chain(Some(0)).collect();
                let module = unsafe { GetModuleHandleW(std::ptr::null()) };
                CLASS.call_once(|| {
                    let wc = WNDCLASSW { lpfnWndProc: Some(raw::proc), hInstance: module, lpszClassName: class.as_ptr(), ..unsafe { std::mem::zeroed() } };
                    unsafe { RegisterClassW(&wc) };
                });
                let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), module, std::ptr::null()) };
                if hwnd.is_null() {
                    let _ = tx.send(None);
                    return;
                }
                let devices = [2u16, 6].map(|usage| RAWINPUTDEVICE { usUsagePage: 1, usUsage: usage, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd });
                if unsafe { RegisterRawInputDevices(devices.as_ptr(), devices.len() as u32, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
                    unsafe { DestroyWindow(hwnd) };
                    let _ = tx.send(None);
                    return;
                }
                let tid = unsafe { GetCurrentThreadId() };
                let _ = tx.send(Some(tid));
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe { DispatchMessageW(&msg) };
                }
                let remove = [2u16, 6].map(|usage| RAWINPUTDEVICE { usUsagePage: 1, usUsage: usage, dwFlags: RIDEV_REMOVE, hwndTarget: std::ptr::null_mut() });
                unsafe {
                    RegisterRawInputDevices(remove.as_ptr(), remove.len() as u32, size_of::<RAWINPUTDEVICE>() as u32);
                    DestroyWindow(hwnd);
                }
            })
            .ok()?;
        let tid = rx.recv().ok().flatten()?;
        Some(RawInput { thread_id: tid, join: Some(join) })
    }
}

#[cfg(windows)]
impl Drop for RawInput {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_RIGHT};
    use peerparty_protocol::session::{InstanceId, InstanceSpec};

    fn devices() -> Devices {
        let mut d = Devices::default();
        d.pads.push(virtual_pad(&pad::State { buttons: pad::SOUTH, lx: 1.0, ly: -1.0, ..Default::default() }, 3));
        d.pads.push(virtual_pad(&pad::State { buttons: pad::START | pad::HOME, ly: 0.5, ..Default::default() }, 9));
        let mut k = VirtualKeyboard::default();
        k.set(0x41, true);
        d.keyboards.insert(10, k);
        d.keyboards.insert(20, VirtualKeyboard::default());
        d.mice.insert(11, VirtualMouse { cursor_x: 5, buttons: MOUSE_LEFT, ..Default::default() });
        d.mice.insert(20, VirtualMouse { cursor_x: 7, ..Default::default() });
        d.pairs.insert(10, 11);
        d.wheels.insert(30, VirtualWheel { steer: -100, throttle: 500, ..Default::default() });
        d
    }

    /// Each assignment's copy sees what it names and nothing else; with the overlay open
    /// every copy sees nothing.
    #[test]
    fn each_copy_gets_what_it_was_assigned() {
        let d = devices();
        assert_eq!(route(&InputAssignment::All, false, &d), InputSnapshot { mode: InputMode::PassThrough, ..Default::default() });
        assert_eq!(route(&InputAssignment::None, false, &d), InputSnapshot { mode: InputMode::BlockAll, ..Default::default() });
        let p1 = route(&InputAssignment::Controller { index: 1 }, false, &d);
        assert_eq!(p1.mode, InputMode::Virtual);
        assert_eq!(p1.pad, d.pads[1]);
        assert_eq!((p1.pad.xinput_buttons(), p1.pad.packet_number, p1.pad.thumb_ly), (0x0010 | 0x0400, 9, 16384));
        assert!(!p1.keyboard.active && !p1.mouse.active && !p1.wheel.connected, "only its controller");
        let p0 = route(&InputAssignment::Controller { index: 0 }, false, &d);
        assert_eq!((p0.pad.xinput_buttons(), p0.pad.thumb_lx, p0.pad.thumb_ly), (0x1000, 32767, -32767));
        let gone = route(&InputAssignment::Controller { index: 7 }, false, &d);
        assert_eq!((gone.mode, gone.pad.connected), (InputMode::Virtual, false), "a controller that isn't there: none");
        let kbm = route(&InputAssignment::KeyboardMouse { device_id: 10 }, false, &d);
        assert_eq!(kbm.mode, InputMode::Virtual);
        assert!(kbm.keyboard.active && kbm.keyboard.is_down(0x41));
        assert!(kbm.mouse.active && kbm.mouse.is_down(MOUSE_LEFT), "its paired mouse");
        assert_eq!(kbm.mouse.cursor_x, 5);
        assert!(!kbm.pad.connected, "no controller");
        let unpaired = route(&InputAssignment::KeyboardMouse { device_id: 20 }, false, &d);
        assert_eq!((unpaired.keyboard.is_down(0x41), unpaired.mouse.cursor_x), (false, 7), "the mouse of the same id");
        let missing = route(&InputAssignment::KeyboardMouse { device_id: 99 }, false, &d);
        assert!(!missing.keyboard.active && !missing.mouse.active);
        let wheel = route(&InputAssignment::Wheel { device_id: 30 }, false, &d);
        assert_eq!((wheel.mode, wheel.wheel.connected, wheel.wheel.steer, wheel.wheel.throttle), (InputMode::Virtual, true, -100, 500));
        assert!(!wheel.pad.connected && !wheel.keyboard.active);
        assert!(!route(&InputAssignment::Wheel { device_id: 31 }, false, &d).wheel.connected);
        for a in [InputAssignment::All, InputAssignment::None, InputAssignment::Controller { index: 0 }, InputAssignment::KeyboardMouse { device_id: 10 }, InputAssignment::Wheel { device_id: 30 }] {
            assert_eq!(route(&a, true, &d), InputSnapshot { mode: InputMode::BlockAll, ..Default::default() }, "{a:?} with the overlay open");
        }
    }

    #[test]
    fn logical_buttons_become_xinputs() {
        assert_eq!(xinput_buttons(0), 0);
        assert_eq!(xinput_buttons(pad::SOUTH | pad::EAST | pad::WEST | pad::NORTH), 0xf000);
        assert_eq!(xinput_buttons(pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT), 0x000f);
        assert_eq!(xinput_buttons(pad::LB | pad::RB | pad::BACK | pad::START | pad::HOME), 0x0100 | 0x0200 | 0x0020 | 0x0010 | 0x0400);
        let p = virtual_pad(&pad::State { lx: -3.0, ..Default::default() }, 1);
        assert_eq!((p.connected, p.thumb_lx, p.thumb_ly), (true, -32767, 0), "clamped");
        // A twin-stick shooter aims with the right stick; triggers and stick clicks too.
        let p = virtual_pad(&pad::State { buttons: pad::LSTICK | pad::RSTICK, rx: 1.0, ry: -0.5, lt: 1.0, rt: 0.5, ..Default::default() }, 2);
        assert_eq!((p.thumb_rx, p.thumb_ry, p.left_trigger, p.right_trigger), (32767, -16384, 255, 128));
        assert_eq!(p.xinput_buttons(), 0x0040 | 0x0080);
        // An XInput pad goes over as XInput gave it, with its slot; a HID pad with its key.
        let mut raw = [0u8; 12];
        raw[0..2].copy_from_slice(&(0x1000u16 | 0x0400).to_le_bytes());
        raw[2] = 7;
        raw[8..10].copy_from_slice(&(-123i16).to_le_bytes());
        let r = pad::Reading { name: "XInput slot 2".into(), style: pad::Style::Xbox, kind: pad::DeviceKind::Gamepad, state: pad::State::default(), xinput: Some((2, raw)), hid_key: 0, wgi_id: 0, claim_press: false };
        let p = reading_pad(&r, 5);
        assert_eq!((p.xinput_buttons(), p.left_trigger, p.thumb_rx, p.xinput_slot, p.packet_number), (0x1400, 7, -123, Some(2), 5));
        let r = pad::Reading { name: "HID 054c:09cc".into(), style: pad::Style::PlayStation, kind: pad::DeviceKind::Gamepad, state: pad::State { buttons: pad::SOUTH, ..Default::default() }, xinput: None, hid_key: 99, wgi_id: 0, claim_press: false };
        let p = reading_pad(&r, 1);
        assert_eq!((p.xinput_buttons(), p.xinput_slot, p.hid_key), (0x1000, None, 99));
        let w = pad::Reading { name: "HID 046d:c24f".into(), style: pad::Style::Xbox, kind: pad::DeviceKind::Wheel, state: pad::State { lx: -0.5, lt: 0.5, rt: 1.0, buttons: pad::SOUTH, ..Default::default() }, xinput: None, hid_key: 77, wgi_id: 0, claim_press: false };
        let vw = reading_wheel(&w).expect("wheel reading");
        assert!(vw.connected && vw.steer < -16000 && vw.throttle == u16::MAX && vw.brake > 32000 && vw.buttons == 0x1000);
    }

    /// Keyboards and mice stay apart by device; motion and wheel are running totals; a
    /// cursor stays inside its copy's screen.
    #[test]
    fn keyboards_and_mice_stay_apart() {
        let mut k = Kbm::default();
        k.apply(RawEvent::Key { device: 1, vk: 0x57, down: true });
        k.apply(RawEvent::Key { device: 2, vk: 0x26, down: true });
        assert!(k.keyboards[&1].is_down(0x57) && !k.keyboards[&1].is_down(0x26));
        assert!(k.keyboards[&2].is_down(0x26) && !k.keyboards[&2].is_down(0x57));
        k.apply(RawEvent::Key { device: 1, vk: 0x57, down: false });
        assert!(!k.keyboards[&1].is_down(0x57));
        k.set_bounds(5, 100, 50);
        // Motion and the wheel aren't "other" events: only they may skip a host tick.
        let others = k.others;
        for _ in 0..3 {
            k.apply(RawEvent::Motion { device: 5, dx: 40, dy: -10 });
        }
        k.apply(RawEvent::Wheel { device: 5, delta: 0 });
        assert_eq!(k.others, others);
        let m = k.mice[&5];
        assert_eq!((m.delta_x, m.delta_y), (120, -30), "the motion, whole");
        assert_eq!((m.cursor_x, m.cursor_y), (99, 0), "the cursor, inside");
        k.apply(RawEvent::Motion { device: 6, dx: 7, dy: 8 });
        assert_eq!((k.mice[&6].cursor_x, k.mice[&5].delta_x), (7, 120), "another mouse");
        k.apply(RawEvent::Buttons { device: 5, down: MOUSE_LEFT | MOUSE_RIGHT, up: 0 });
        k.apply(RawEvent::Buttons { device: 5, down: 0, up: MOUSE_LEFT });
        assert_eq!(k.mice[&5].buttons, MOUSE_RIGHT);
        assert_eq!(k.others, others + 2, "button downs and ups");
        k.apply(RawEvent::Wheel { device: 5, delta: -120 });
        k.apply(RawEvent::Wheel { device: 5, delta: 240 });
        assert_eq!(k.mice[&5].wheel_delta, 120);
        // Presses: a key going down once (not its repeats, not a modifier), a button.
        let before = k.presses;
        k.apply(RawEvent::Key { device: 1, vk: 0x41, down: true });
        k.apply(RawEvent::Key { device: 1, vk: 0x41, down: true });
        k.apply(RawEvent::Key { device: 1, vk: 0xA2, down: true });
        k.apply(RawEvent::Buttons { device: 5, down: MOUSE_LEFT, up: 0 });
        assert_eq!(k.presses - before, 2);
        k.set_bounds(6, 4, 4);
        assert_eq!((k.mice[&6].cursor_x, k.mice[&6].cursor_y), (3, 3), "a smaller screen pulls the cursor in");
    }

    /// Raw input's Shift / Ctrl / Alt read as their side, and as the either-side key
    /// while one side is down.
    #[cfg(windows)]
    #[test]
    fn modifiers_have_sides() {
        assert_eq!(raw::key_event(1, 0x10, 0x36, 0), Some(RawEvent::Key { device: 1, vk: 0xA1, down: true }));
        assert_eq!(raw::key_event(1, 0x11, 0x1D, 2 | 1), Some(RawEvent::Key { device: 1, vk: 0xA3, down: false }));
        assert_eq!(raw::key_event(1, 0x12, 0x38, 0), Some(RawEvent::Key { device: 1, vk: 0xA4, down: true }));
        assert_eq!(raw::key_event(1, 0xFF, 0x2A, 0), None);
        let mut k = Kbm::default();
        k.apply(RawEvent::Key { device: 1, vk: 0xA0, down: true });
        k.apply(RawEvent::Key { device: 1, vk: 0xA1, down: true });
        k.apply(RawEvent::Key { device: 1, vk: 0xA0, down: false });
        assert!(k.keyboards[&1].is_down(0x10), "the right one still holds Shift");
        k.apply(RawEvent::Key { device: 1, vk: 0xA1, down: false });
        assert!(!k.keyboards[&1].is_down(0x10));
        k.apply(RawEvent::Key { device: 1, vk: 0xA5, down: true });
        assert!(k.keyboards[&1].is_down(0x12) && k.keyboards[&1].is_down(0xA5));
    }

    #[cfg(windows)]
    #[test]
    fn raw_mouse_reports_read_as_events() {
        use peerparty_protocol::input_shm::{MOUSE_MIDDLE, MOUSE_X2};
        assert_eq!(
            raw::mouse_events(4, 0, 0x0001 | 0x0020 | 0x0100, 0, 3, -2),
            [RawEvent::Buttons { device: 4, down: MOUSE_LEFT | MOUSE_X2, up: MOUSE_MIDDLE }, RawEvent::Motion { device: 4, dx: 3, dy: -2 }]
        );
        assert_eq!(raw::mouse_events(4, 0, 0x0400, (-120i16) as u16, 0, 0), [RawEvent::Wheel { device: 4, delta: -120 }]);
        assert!(raw::mouse_events(4, 1, 0, 0, 500, 500).is_empty(), "absolute positions aren't motion");
    }

    /// A block's snapshot is the one the hook reads from the same mapping; an unchanged
    /// one isn't published again.
    #[cfg(windows)]
    fn round_trip(block: &mut InputBlock, reader: &InputHeader) {
        assert!(reader.valid_magic());
        assert_eq!(reader.mode(), InputMode::Virtual, "new split-screen blocks start isolated");
        let s = route(&InputAssignment::Controller { index: 0 }, false, &devices());
        assert!(block.publish(&s));
        assert!(!block.publish(&s), "the same again");
        let got = reader.read_stable().expect("a whole snapshot");
        assert_eq!(InputSnapshot { seq: 0, ..got }, s);
        assert_eq!(got.seq, 2);
        block.publish(&route(&InputAssignment::None, true, &devices()));
        assert_eq!(reader.mode(), InputMode::BlockAll);
    }

    #[cfg(windows)]
    #[test]
    fn a_named_input_block_round_trips() {
        use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile};
        let mut block = InputBlock::create(std::process::id()).expect("a block");
        let Some(ShmBacking::WinMapping { name }) = ShmBacking::parse(&block.name) else { panic!("{}", block.name) };
        assert!(name.starts_with(r"Local\peerparty-input-"), "{name}");
        // The hook's end: the mapping opened by its name.
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let map = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, wide.as_ptr()) };
        assert!(!map.is_null());
        let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, INPUT_BLOCK_SIZE) };
        let reader = unsafe { InputHeader::from_raw(view.Value.cast(), INPUT_BLOCK_SIZE) }.unwrap();
        round_trip(&mut block, reader);
        unsafe {
            UnmapViewOfFile(view);
            windows_sys::Win32::Foundation::CloseHandle(map);
        }
    }

    /// The file a Linux launcher shares with a game under Wine: what's published is in
    /// its bytes, and it goes when the block does.
    #[test]
    fn a_file_input_block_round_trips_and_goes() {
        let mut block = InputBlock::create_file(&std::env::temp_dir(), std::process::id()).expect("a file block");
        let Some(ShmBacking::FileMmap { path }) = ShmBacking::parse(&block.name) else { panic!("{}", block.name) };
        let reader = InputHeader::new();
        // The words as another mapping of the file sees them.
        let copy = |reader: &InputHeader| {
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(bytes.len(), MAPPED);
            for (i, w) in bytes[..INPUT_BLOCK_SIZE].chunks(4).enumerate() {
                let v = u32::from_le_bytes(w.try_into().unwrap());
                // SAFETY: InputHeader is INPUT_BLOCK_SIZE bytes of AtomicU32 words.
                unsafe { &*(reader as *const InputHeader as *const std::sync::atomic::AtomicU32).add(i) }.store(v, std::sync::atomic::Ordering::Relaxed);
            }
        };
        copy(&reader);
        assert!(reader.valid_magic());
        let s = route(&InputAssignment::KeyboardMouse { device_id: 10 }, false, &devices());
        assert!(block.publish(&s));
        copy(&reader);
        assert_eq!(InputSnapshot { seq: 0, ..reader.read_stable().unwrap() }, s);
        drop(block);
        assert!(!Path::new(&path).exists());
    }

    /// The hub writes every copy's block from its assignment, and blocks a copy while its
    /// overlay is open.
    #[test]
    fn the_hub_publishes_each_copys_block() {
        let mut hub = InputHub::new();
        let dir = std::env::temp_dir();
        let mut instances: Vec<InstanceConn> = [InputAssignment::All, InputAssignment::None, InputAssignment::Controller { index: 0 }]
            .into_iter()
            .enumerate()
            .map(|(i, a)| {
                let mut spec = InstanceSpec::solo(InstanceId(i as u32), i as u32);
                spec.input_assignment = a;
                let mut inst = InstanceConn::detached(spec);
                inst.input = InputBlock::create_file(&dir, std::process::id());
                inst
            })
            .collect();
        instances.push(InstanceConn::detached(InstanceSpec::solo(InstanceId(3), 3)));
        hub.publish(&mut instances, false);
        let modes: Vec<_> = instances[..3].iter().map(|i| i.input.as_ref().unwrap().header().mode()).collect();
        assert_eq!(modes, [InputMode::PassThrough, InputMode::BlockAll, InputMode::Virtual]);
        hub.publish(&mut instances, true);
        assert!(instances[..3].iter().all(|i| i.input.as_ref().unwrap().header().mode() == InputMode::BlockAll));
        hub.publish(&mut instances, false);
        assert_eq!(instances[2].input.as_ref().unwrap().header().mode(), InputMode::Virtual, "closed again");
        // One player's overlay open holds back that copy alone.
        let no_held = [false; 4];
        hub.publish_session(&mut instances, &[false, false, true, false], &no_held, None, None, PaneProjection::default());
        let modes: Vec<_> = instances[..3].iter().map(|i| i.input.as_ref().unwrap().header().mode()).collect();
        assert_eq!(modes, [InputMode::PassThrough, InputMode::BlockAll, InputMode::BlockAll]);
        hub.publish_session(&mut instances, &[true, false, false, false], &no_held, None, None, PaneProjection::default());
        let modes: Vec<_> = instances[..3].iter().map(|i| i.input.as_ref().unwrap().header().mode()).collect();
        assert_eq!(modes, [InputMode::BlockAll, InputMode::BlockAll, InputMode::Virtual], "the others play on");
        // A copy given a keyboard and mouse keeps its mouse's cursor inside its screen.
        hub.pair_mouse(10, 11);
        assert_eq!(hub.pairs.get(&10), Some(&11));
        // Focused controller pane receives combined KBM with mapped cursor; unfocused stays isolated.
        let mut d = devices();
        let (kb, ms) = d.combined_kbm(Some((640, 360)));
        assert!(kb.active && kb.is_down(0x41));
        assert!(ms.active && ms.is_down(MOUSE_LEFT) && (ms.cursor_x, ms.cursor_y) == (640, 360));
        d.mice.clear();
        let (_, ms2) = d.combined_kbm(Some((10, 20)));
        assert!(ms2.active && (ms2.cursor_x, ms2.cursor_y) == (10, 20));
    }

    /// A copy's block notices when its assigned controller arrives, switches, or leaves,
    /// and stays quiet on button presses or overlay open/close.
    #[test]
    fn pad_arrival_and_overlay_changes_are_told_apart() {
        let dir = std::env::temp_dir();
        let mut block = InputBlock::create_file(&dir, std::process::id()).unwrap();
        let virt = |pad: VirtualPad| InputSnapshot { mode: InputMode::Virtual, pad, ..Default::default() };
        let empty = virt(VirtualPad::default());
        assert!(!block.note_pad(&empty), "no controller at start-up");
        assert!(!block.note_pad(&empty));
        let xi1 = VirtualPad { connected: true, xinput_slot: Some(1), ..Default::default() };
        assert!(block.note_pad(&virt(xi1)), "controller took its seat");
        let xi1_pressed = VirtualPad { buttons: 0x1000, packet_number: 2, ..xi1 };
        assert!(!block.note_pad(&virt(xi1_pressed)), "same controller, different buttons");
        // Overlay opens and closes: not a hot-plug.
        assert!(!block.note_pad(&InputSnapshot { mode: InputMode::BlockAll, ..Default::default() }));
        assert!(!block.note_pad(&virt(xi1)), "back from overlay with same controller");
        // Switching to a HID pad, then unplugging.
        let hid = VirtualPad { connected: true, xinput_slot: None, hid_key: 42, ..Default::default() };
        assert!(block.note_pad(&virt(hid)), "switched controller");
        assert!(block.note_pad(&empty), "controller went away");
    }

    #[test]
    fn claim_press_and_pad_held_flags_propagate_cleanly() {
        let mut d = devices();
        d.pads[0].xinput_slot = Some(1);
        d.pads[0].hid_key = 0xabcd;
        d.pads[0].left_trigger = 200;
        d.pads[0].thumb_rx = -12000;
        d.pad_claim_press = vec![true, false];

        let mut s = route(&InputAssignment::Controller { index: 0 }, false, &d);
        assert_eq!(s.flags, INPUT_FLAG_CLAIM_PRESS);
        assert_eq!(s.pad.buttons, 0x1000);

        // Arming pad-held zeros active inputs, clears CLAIM_PRESS, sets PAD_HELD, and preserves identity.
        apply_pad_held(&mut s);
        assert_eq!(s.flags, INPUT_FLAG_PAD_HELD);
        assert!(s.pad.connected);
        assert_eq!(s.pad.xinput_slot, Some(1));
        assert_eq!(s.pad.hid_key, 0xabcd);
        assert_eq!((s.pad.buttons, s.pad.left_trigger, s.pad.right_trigger, s.pad.thumb_lx, s.pad.thumb_ly, s.pad.thumb_rx, s.pad.thumb_ry), (0, 0, 0, 0, 0, 0, 0));

        // InputBlock::note_pad still sees the controller arrival while PAD_HELD is active.
        let dir = std::env::temp_dir();
        let mut block = InputBlock::create_file(&dir, std::process::id()).unwrap();
        assert!(block.note_pad(&s));

        // publish_session propagates pads_held into INPUT_FLAG_PAD_HELD on Virtual blocks.
        let mut hub = InputHub::new();
        let mut spec = InstanceSpec::solo(InstanceId(0), 0);
        spec.input_assignment = InputAssignment::Controller { index: 0 };
        let mut inst = InstanceConn::detached(spec);
        inst.input = InputBlock::create_file(&dir, std::process::id());
        let mut instances = vec![inst];
        hub.publish_session(&mut instances, &[false], &[true], None, None, PaneProjection::default());
        let got = instances[0].input.as_ref().unwrap().header().read_stable().unwrap();
        assert_eq!(got.mode, InputMode::Virtual);
        assert_eq!(got.flags, INPUT_FLAG_PAD_HELD);
    }

    #[test]
    fn route_profile_supports_split_kbm_multi_pad_and_wgi_overflow() {
        use crate::launch::{InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding};

        let mut d = devices();
        // Add a 3rd pad representing Xbox #5 WGI overflow (`xinput_slot: None, wgi_id != 0`).
        d.pads.push(VirtualPad {
            connected: true,
            buttons: 0x4000,
            xinput_slot: None,
            hid_key: 0,
            wgi_id: 0x5555_0005,
            ..Default::default()
        });
        d.pad_claim_press = vec![false, false, true];

        // Player 1 gets pinned Keyboard #1 ONLY + two controllers (port 0 = pad 0, port 1 = Xbox #5 WGI overflow).
        let p1 = InstanceInputs {
            keyboard: KbmDeviceBinding::Pinned(0xaaaa_1111),
            mouse: KbmDeviceBinding::None,
            pads: vec![PadPortBinding::AnyPad, PadPortBinding::AnyPad],
            mode: InstanceInputMode::default(),
        };
        let s1 = route_profile(&p1, &[0, 2], false, false, false, None, PaneProjection::default(), PaneProjection::default(), &d);
        assert!(s1.keyboard.active);
        assert_eq!(s1.keyboard.device_key, 0xaaaa_1111);
        assert!(!s1.mouse.active);
        assert_eq!(s1.effective_pad_count(), 2);
        assert_eq!(s1.pad_at(0).unwrap().buttons, 0x1000);
        assert_eq!(s1.pad_at(1).unwrap().wgi_id, 0x5555_0005);
        assert!(s1.port_claim_press(1));

        // Player 2 gets pinned Mouse #1 ONLY (split from P1's keyboard!) with virtual cursor active.
        let p2 = InstanceInputs {
            keyboard: KbmDeviceBinding::None,
            mouse: KbmDeviceBinding::Pinned(0xbbbb_2222),
            pads: Vec::new(),
            mode: InstanceInputMode::default(),
        };
        let s2 = route_profile(&p2, &[], false, false, true, None, PaneProjection::default(), PaneProjection::default(), &d);
        assert!(!s2.keyboard.active);
        assert!(s2.mouse.active);
        assert_eq!(s2.mouse.device_key, 0xbbbb_2222);
        assert!(s2.mouse.virtual_cursor);
        assert!(!s2.any_pad_connected());
    }

    #[cfg(windows)]
    #[test]
    fn virtual_kbm_filter_and_hid_name_combining() {
        // Real hardware paths are kept.
        assert!(!raw::is_virtual_ghost(r"\\?\HID#VID_046D&PID_C548&MI_00#b&1478d915&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"));
        assert!(!raw::is_virtual_ghost(r"\\?\HID#VID_046D&PID_C548&MI_01&Col01#b&2c3c655a&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"));
        assert!(!raw::is_virtual_ghost(r"\\?\ACPI#PNP0303#4&1a2b3c&0#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"));

        // Root-enumerated, software, RDP, and virtual HID drivers are filtered out.
        assert!(raw::is_virtual_ghost(r"\\?\ROOT#FEIZHI_VIRTUAL_KEYBOARD#0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"));
        assert!(raw::is_virtual_ghost(r"\??\ROOT#RDP_KBD#0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"));
        assert!(raw::is_virtual_ghost(r"\\?\SWD#VIRTUAL_INPUT#0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"));
        assert!(raw::is_virtual_ghost(r"\\?\HID#VMULTI_MOUSE#0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"));

        // Friendly HID manufacturer + product combining avoids brand duplication.
        assert_eq!(raw::combine_hid_name("Logitech", "USB Receiver", KbmKind::Keyboard).as_deref(), Some("Logitech USB Receiver"));
        assert_eq!(raw::combine_hid_name("Logitech", "Logitech G502 HERO", KbmKind::Mouse).as_deref(), Some("Logitech G502 HERO"));
        assert_eq!(raw::combine_hid_name("Logitech, Inc.", "Logitech G502 HERO", KbmKind::Mouse).as_deref(), Some("Logitech G502 HERO"));
        assert_eq!(raw::combine_hid_name("", "USB Receiver", KbmKind::Mouse).as_deref(), Some("USB Receiver"));
        assert_eq!(raw::combine_hid_name("Corsair", "", KbmKind::Keyboard).as_deref(), Some("Corsair Keyboard"));
        assert_eq!(raw::combine_hid_name("  ", "  ", KbmKind::Keyboard), None);
    }

    #[cfg(windows)]
    #[test]
    fn shared_direct_mouse_updates_deltas_without_publish_stepping_them_back() {
        let mut block = InputBlock::create(std::process::id()).expect("input block");
        let mapping = block.mapping();
        let fm = mapping.fast_mouse().expect("fast mouse block");
        let mut s = InputSnapshot {
            mode: InputMode::Virtual,
            mouse: VirtualMouse { active: true, cursor_x: 100, cursor_y: 200, delta_x: 10, delta_y: 20, buttons: MOUSE_LEFT, ..Default::default() },
            ..Default::default()
        };
        block.set_direct_mouse(true);
        assert!(block.publish(&s));
        assert_eq!(fm.read().unwrap().delta_x, 10);

        // Simulate `peerparty-rawinput` writing fresher raw deltas for the active shared mouse.
        let mut st = raw::ThreadState::default();
        st.routing = std::sync::Arc::new(DirectRouting {
            shared_mouse: Some(DirectMouseTarget {
                mapping: mapping.clone(),
                hwnd: 0,
                client_w: 1280,
                client_h: 720,
                virtual_cursor: false,
                wake_event: None,
                active: true,
            }),
            paused: false,
            ..Default::default()
        });
        raw::direct_mouse(&mut st, 0x1234, &[RawEvent::Motion { device: 0x1234, dx: 5, dy: -4 }]);
        let after_raw = fm.read().unwrap();
        assert_eq!((after_raw.delta_x, after_raw.delta_y), (15, 16));
        assert_eq!((after_raw.cursor_x, after_raw.cursor_y), (100, 200), "live OS cursor coords untouched");

        // A slightly stale 60 Hz snapshot from `publish()` updates cursor coords without
        // stepping `delta_x`/`delta_y` backward.
        s.mouse.cursor_x = 120;
        s.mouse.cursor_y = 210;
        assert!(block.publish(&s));
        let after_pub = fm.read().unwrap();
        assert_eq!((after_pub.cursor_x, after_pub.cursor_y), (120, 210));
        assert_eq!((after_pub.delta_x, after_pub.delta_y), (15, 16), "lock-free raw deltas preserved");

        // Deactivating mouse (e.g. focus moved away or overlay opened) writes full reset.
        s.mouse.active = false;
        s.mouse.buttons = 0;
        assert!(block.publish(&s));
        let after_off = fm.read().unwrap();
        assert!(!after_off.active);
        assert_eq!(after_off.buttons, 0);
    }

    #[test]
    fn compute_pad_standby_rules_and_latching() {
        let auto = InstanceInputs::auto();
        let kbm = crate::launch::SlotInput::KeyboardMouse.to_profile();
        let any_pad = crate::launch::SlotInput::Controller.to_profile();
        let watch = InstanceInputs { mode: InstanceInputMode::WatchOnly, ..InstanceInputs::auto() };

        // 0 physical pads: Auto stays OFF, AnyPad turns ON, KB/M and WatchOnly stay OFF.
        let (mut l_auto, mut l_any, mut l_kbm, mut l_watch) = (false, false, false, false);
        assert!(!compute_pad_standby(&auto, false, false, true, &mut l_auto));
        assert!(compute_pad_standby(&any_pad, false, false, true, &mut l_any));
        assert!(!compute_pad_standby(&kbm, false, true, true, &mut l_kbm));
        assert!(!compute_pad_standby(&watch, false, true, true, &mut l_watch));

        // 1+ physical pads: unseated Auto turns ON and latches so it never unplugs later.
        let mut l_seat1 = false;
        assert!(compute_pad_standby(&auto, false, true, true, &mut l_seat1));
        assert!(l_seat1);
        assert!(compute_pad_standby(&auto, false, false, true, &mut l_seat1), "latched standby persists");

        // Tentative Auto seat that had a pad connected latches so migrating the pad away
        // transitions quietly to Standby instead of unplugging.
        let mut l_seat0 = false;
        assert!(!compute_pad_standby(&auto, true, true, true, &mut l_seat0));
        assert!(l_seat0);
        assert!(compute_pad_standby(&auto, false, true, true, &mut l_seat0));

        // Escape hatch (`PEERPARTY_PAD_STANDBY=0`) disables Standby everywhere.
        let mut l_off = true;
        assert!(!compute_pad_standby(&any_pad, false, true, false, &mut l_off));
        assert!(!l_off);
    }
}
