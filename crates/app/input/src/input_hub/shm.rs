use std::path::Path;

use peerparty_protocol::input_shm::{
    CursorBitmapSlot, CursorChannel, FastKeyboardBlock, FastMouseBlock, INPUT_BLOCK_SIZE,
    INPUT_SHM_SIZE, InputHeader, InputMode, InputSnapshot, MultiPadsBlock, VirtualPad,
};
use peerparty_protocol::transport::{FileShm, ShmBacking, token_from_bytes};

/// Shared-memory mapping backing one copy's `InputBlock`. Kept behind `Arc` so the GPU
/// compositor and dedicated low-latency input threads can access lock-free channels
/// directly without lifetime risk if the instance closes.
pub struct InputMapping {
    #[cfg(windows)]
    pub(super) map: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(unix)]
    #[expect(dead_code, reason = "holds mmap alive for view pointer lifetime")]
    pub(super) map: peerparty_rt::mmap::Mmap,
    pub(super) view: *mut u8,
    pub(super) file: Option<FileShm>,
}

// SAFETY: `view` stays mapped for the entire lifetime of `InputMapping` and is only
// accessed through atomic operations (`InputHeader`, `CursorChannel`, `CursorBitmapSlot`).
unsafe impl Send for InputMapping {}
// SAFETY: `view` stays mapped for the entire lifetime of `InputMapping` and is only
// accessed through atomic operations (`InputHeader`, `CursorChannel`, `CursorBitmapSlot`).
unsafe impl Sync for InputMapping {}

impl InputMapping {
    /// Returns a reference to the core `InputHeader` at the start of the mapped region.
    pub fn header(&self) -> &InputHeader {
        #[expect(
            clippy::expect_used,
            reason = "mapped view is page-aligned and sized to MAPPED"
        )]
        // SAFETY: the view is mapped (read and write) for as long as self, and holds
        // MAPPED bytes; the hook touches it only through its words.
        unsafe { InputHeader::from_raw(self.view, MAPPED) }
            .expect("a mapped view is aligned and long enough")
    }

    /// Returns the bidirectional cursor and coalesced-move channel, if present.
    pub fn cursor_channel(&self) -> Option<&CursorChannel> {
        // SAFETY: `self.view` is mapped read/write for `MAPPED` bytes for the lifetime of `self`.
        unsafe { CursorChannel::from_mapping(self.view, MAPPED) }
    }

    /// Returns the lock-free fast mouse block, if present.
    pub fn fast_mouse(&self) -> Option<&FastMouseBlock> {
        // SAFETY: `self.view` is mapped read/write for `MAPPED` bytes for the lifetime of `self`.
        unsafe { FastMouseBlock::from_mapping(self.view, MAPPED) }
    }

    /// Returns the lock-free fast keyboard block, if present.
    pub fn fast_keyboard(&self) -> Option<&FastKeyboardBlock> {
        // SAFETY: `self.view` is mapped read/write for `MAPPED` bytes for the lifetime of `self`.
        unsafe { FastKeyboardBlock::from_mapping(self.view, MAPPED) }
    }

    /// Returns the lock-free multi-pad block, if present.
    pub fn multi_pads(&self) -> Option<&MultiPadsBlock> {
        // SAFETY: `self.view` is mapped read/write for `MAPPED` bytes for the lifetime of `self`.
        unsafe { MultiPadsBlock::from_mapping(self.view, MAPPED) }
    }

    /// Returns the shared BGRA cursor bitmap slot, if present.
    pub fn cursor_bitmap(&self) -> Option<&CursorBitmapSlot> {
        // SAFETY: `self.view` is mapped read/write for `MAPPED` bytes for the lifetime of `self`.
        unsafe { CursorBitmapSlot::from_mapping(self.view, MAPPED) }
    }
}

impl peerparty_protocol::input_shm::CursorInputView for InputMapping {
    fn fast_mouse(&self) -> Option<&FastMouseBlock> {
        InputMapping::fast_mouse(self)
    }

    fn cursor_channel(&self) -> Option<&CursorChannel> {
        InputMapping::cursor_channel(self)
    }

    fn cursor_bitmap(&self) -> Option<&CursorBitmapSlot> {
        InputMapping::cursor_bitmap(self)
    }
}

impl Drop for InputMapping {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: `self.view` and `self.map` were returned by `MapViewOfFile` / `CreateFileMappingW`
        // and are released once when the last `Arc<InputMapping>` drops.
        unsafe {
            use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.cast(),
            });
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
    pub(super) mapping: std::sync::Arc<InputMapping>,
    /// The last snapshot published, so an unchanged one isn't published again.
    pub(super) last: Option<InputSnapshot>,
    /// The last pad identity `(connected, xinput_slot, hid_key)` seen in `Virtual` mode,
    /// so a controller arriving, switching, or leaving notifies the game once (not when
    /// the overlay opens or closes).
    pub(super) last_pad: Option<(bool, Option<u8>, u64)>,
    /// True while the high-priority `peerparty-rawinput` thread writes mouse deltas,
    /// buttons, and wheel directly into `FastMouseBlock` for this copy (pinned or active
    /// shared mouse), so `publish()` updates only cursor/metadata without overwriting
    /// fresher lock-free motion totals.
    pub(super) direct_mouse: bool,
    /// True while a remote input overlay (e.g. Companion Screen) is supplying mouse state
    /// for this copy, requiring full `FastMouseBlock` publication even under direct routing.
    pub(super) remote_mouse: bool,
    /// True while a remote input overlay is supplying keyboard state for this copy.
    pub(super) remote_kb: bool,
    /// Whether the previously published snapshot had `remote_mouse` / `remote_kb` active;
    /// forces one final full `fm.write`/`fk.write` flush when remote input transitions off
    /// so held remote keys/buttons cannot stick in SHM under direct routing.
    pub(super) last_remote_mouse: bool,
    pub(super) last_remote_kb: bool,
    /// Last observed `CursorChannel::rumble_seq` from the copy's hook.
    pub(super) last_rumble_seq: u32,
}

/// The size mapped: 32 KiB (`INPUT_SHM_SIZE`), holding the core header, cursor channel,
/// lock-free v2 extension blocks, and `CursorBitmapSlot`.
pub(super) const MAPPED: usize = INPUT_SHM_SIZE;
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
    pub(super) fn create_named(tag: &str, initial: InputMode) -> Option<InputBlock> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
        let name = format!(
            r"Local\peerparty-input-{tag}-{}",
            token_from_bytes(&peerparty_base::random_array::<8>())
        );
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated UTF-16 and `MAPPED` fits in `u32`.
        let map = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                MAPPED as u32,
                wide.as_ptr(),
            )
        };
        if map.is_null() {
            return None;
        }
        // ERROR_ALREADY_EXISTS: someone else's block of that name.
        // SAFETY: Queries the thread-local last-error code set by `CreateFileMappingW`.
        let last_err = unsafe { GetLastError() };
        if last_err == 183 {
            // SAFETY: `map` is a valid non-null handle owned by this function.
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
    pub(super) fn create_file_tagged(
        dir: &Path,
        tag: &str,
        initial: InputMode,
    ) -> Option<InputBlock> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
        let file = FileShm::create(&block_path_tagged(dir, tag), MAPPED as u64).ok()?;
        // SAFETY: `file.file` is an open handle sized to `MAPPED` bytes for the duration of this call.
        let map = unsafe {
            CreateFileMappingW(
                file.file.as_raw_handle(),
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                0,
                std::ptr::null(),
            )
        };
        if map.is_null() {
            let _ = file.remove();
            return None;
        }
        let backing = ShmBacking::FileMmap {
            path: file.path.to_string_lossy().into_owned(),
        };
        InputBlock::map(backing, map, Some(file), initial)
    }

    #[cfg(windows)]
    pub(super) fn map(
        backing: ShmBacking,
        map: windows_sys::Win32::Foundation::HANDLE,
        file: Option<FileShm>,
        initial: InputMode,
    ) -> Option<InputBlock> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MapViewOfFile};
        // SAFETY: `map` is a valid non-null file-mapping handle backed by at least `MAPPED` bytes.
        let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, MAPPED) };
        if view.Value.is_null() {
            // SAFETY: `map` is valid and ownership has not been transferred to `InputMapping`.
            unsafe { CloseHandle(map) };
            if let Some(f) = file {
                let _ = f.remove();
            }
            return None;
        }
        let mapping = std::sync::Arc::new(InputMapping {
            map,
            view: view.Value.cast(),
            file,
        });
        let b = InputBlock {
            name: backing.to_env_string(),
            mapping,
            last: None,
            last_pad: None,
            direct_mouse: false,
            remote_mouse: false,
            remote_kb: false,
            last_remote_mouse: false,
            last_remote_kb: false,
            last_rumble_seq: 0,
        };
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
    pub(super) fn create_file_tagged(
        dir: &Path,
        tag: &str,
        initial: InputMode,
    ) -> Option<InputBlock> {
        let file = FileShm::create(&block_path_tagged(dir, tag), MAPPED as u64).ok()?;
        let Ok(map) = peerparty_rt::mmap::Mmap::shared(&file.file, MAPPED) else {
            let _ = file.remove();
            return None;
        };
        let name = ShmBacking::FileMmap {
            path: file.path.to_string_lossy().into_owned(),
        }
        .to_env_string();
        let view = map.as_ptr();
        let mapping = std::sync::Arc::new(InputMapping {
            map,
            view,
            file: Some(file),
        });
        let b = InputBlock {
            name,
            mapping,
            last: None,
            last_pad: None,
            direct_mouse: false,
            remote_mouse: false,
            remote_kb: false,
            last_remote_mouse: false,
            last_remote_kb: false,
            last_rumble_seq: 0,
        };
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

    /// Returns the most recently published `InputSnapshot`, if any.
    pub fn last_snapshot(&self) -> Option<InputSnapshot> {
        self.last
    }

    /// Polls for a newer virtual-pad rumble update written by the copy's `XInputSetState` hook.
    pub fn poll_virtual_rumble(&mut self) -> Option<(u16, u16)> {
        self.mapping
            .cursor_channel()?
            .read_virtual_rumble(&mut self.last_rumble_seq)
    }

    /// Marks whether `peerparty-rawinput` (`DirectRouting`) currently owns lock-free
    /// `FastMouseBlock` delta/button/wheel updates for this copy.
    pub fn set_direct_mouse(&mut self, on: bool) {
        self.direct_mouse = on;
    }

    /// Marks whether a remote overlay (e.g. Companion Screen) contributed mouse/keyboard
    /// state to the next published snapshot so `publish()` writes full `FastMouseBlock` /
    /// `FastKeyboardBlock` contents instead of metadata-only updates.
    pub fn set_remote_kbm(&mut self, mouse: bool, kb: bool) {
        self.remote_mouse = mouse;
        self.remote_kb = kb;
    }

    /// Returns the last remote overlay `(mouse, keyboard)` active flags set on this block.
    pub fn remote_kbm(&self) -> (bool, bool) {
        (self.remote_mouse, self.remote_kb)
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
        let pads_changed = prev.is_none_or(|p| {
            p.pad_count != s.pad_count
                || p.pads != s.pads
                || p.pad != s.pad
                || p.pad_claim_mask != s.pad_claim_mask
        });
        let core_changed = prev.is_none_or(|p| {
            p.mode != s.mode
                || p.flags != s.flags
                || p.wheel != s.wheel
                || p.pane != s.pane
                || p.pad != s.pad
        });
        if mouse_changed && let Some(fm) = self.mapping.fast_mouse() {
            let direct_mouse_owned = !self.remote_mouse
                && !self.last_remote_mouse
                && s.mode == InputMode::Virtual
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
                    fm.write_cursor_and_meta(
                        s.mouse.cursor_x,
                        s.mouse.cursor_y,
                        s.mouse.active,
                        s.mouse.virtual_cursor,
                        s.mouse.device_key,
                    );
                }
            } else {
                fm.write(&s.mouse);
            }
        }
        if kb_changed && let Some(fk) = self.mapping.fast_keyboard() {
            let direct_kb_owned = !self.remote_kb
                && !self.last_remote_kb
                && s.mode == InputMode::Virtual
                && s.keyboard.device_key != 0
                && prev.is_some_and(|p| {
                    p.mode == InputMode::Virtual && p.keyboard.device_key == s.keyboard.device_key
                });
            if direct_kb_owned {
                fk.write_meta(s.keyboard.active, s.keyboard.device_key);
            } else {
                fk.write(&s.keyboard);
            }
        }
        if pads_changed && let Some(mp) = self.mapping.multi_pads() {
            let count = s.effective_pad_count();
            let mut list =
                [VirtualPad::default(); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE];
            for (i, dst) in list.iter_mut().take(count).enumerate() {
                if let Some(p) = s.pad_at(i) {
                    *dst = *p;
                }
            }
            if let Some(slice) = list.get(..count) {
                mp.publish(slice, s.pad_claim_mask);
            }
        }
        if core_changed {
            self.header().publish(s);
        }
        self.last = Some(*s);
        self.last_remote_mouse = self.remote_mouse;
        self.last_remote_kb = self.remote_kb;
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
                let mix = p.hid_key
                    ^ p.wgi_id.rotate_left(13)
                    ^ (slot_bits << 56)
                    ^ (u64::from(p.connected) << 63);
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
pub(super) fn block_path_tagged(dir: &Path, tag: &str) -> std::path::PathBuf {
    dir.join(format!(
        "peerparty-input-{tag}-{}.bin",
        token_from_bytes(&peerparty_base::random_array::<8>())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::input_shm::{MOUSE_LEFT, VirtualKeyboard, VirtualMouse};

    #[test]
    fn remote_kbm_publishes_full_fast_blocks_even_under_direct_routing() {
        let dir = std::env::temp_dir().join(format!(
            "pp-shm-remote-kbm-{}",
            peerparty_base::random_array::<4>()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mut block = InputBlock::create_file(&dir, 42).expect("create block");
        block.set_direct_mouse(true);

        let mut base = InputSnapshot {
            mode: InputMode::Virtual,
            mouse: VirtualMouse {
                active: true,
                device_key: 0xDEAD_BEEF,
                ..Default::default()
            },
            keyboard: VirtualKeyboard {
                active: true,
                device_key: 0xCAFE_BABE,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(block.publish(&base));

        // Simulate Companion Screen remote mouse + keyboard arriving on a pinned KBM pane.
        block.set_remote_kbm(true, true);
        base.mouse.delta_x = 123;
        base.mouse.buttons = MOUSE_LEFT;
        base.keyboard.keys[2] = 1 << (0x57 % 32);
        assert!(block.publish(&base));

        let mapping = block.mapping();
        let fm = mapping.fast_mouse().expect("fast_mouse");
        let fk = mapping.fast_keyboard().expect("fast_keyboard");
        let m_read = fm.read().expect("read fast_mouse");
        let k_read = fk.read().expect("read fast_keyboard");
        assert_eq!(m_read.delta_x, 123);
        assert_eq!(m_read.buttons, MOUSE_LEFT);
        assert_eq!(k_read.keys[2], 1 << (0x57 % 32));

        // Transitioning remote overlay off must flush one final full write so buttons/keys
        // do not stick down in SHM under direct routing.
        block.set_remote_kbm(false, false);
        base.mouse.buttons = 0;
        base.keyboard.keys[2] = 0;
        assert!(block.publish(&base));
        assert_eq!(fm.read().expect("read fast_mouse cleared").buttons, 0);
        assert_eq!(fk.read().expect("read fast_keyboard cleared").keys[2], 0);

        drop(mapping);
        drop(block);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
