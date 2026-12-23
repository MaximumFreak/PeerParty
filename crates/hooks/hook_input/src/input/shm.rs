//! Shared-memory reader for `protocol::input_shm::InputHeader`.
//!
//! Maps either a named Win32 file mapping (`ShmBacking::WinMapping`) or a shared file
//! (`ShmBacking::FileMmap`, used by a Linux host with a game under Wine) read-only and
//! reads lock-free seqlock snapshots for `input::policy()`.

use peerparty_base::sync::traced;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};

use peerparty_protocol::input_shm::{
    CURSOR_BITMAP_OFFSET, CURSOR_BITMAP_SLOT_SIZE, CURSOR_CHANNEL_OFFSET, CURSOR_CHANNEL_SIZE,
    CursorBitmapSlot, CursorChannel, FAST_KB_OFFSET, FAST_KB_SIZE, FAST_MOUSE_OFFSET,
    FAST_MOUSE_SIZE, FastKeyboardBlock, FastMouseBlock, INPUT_BLOCK_SIZE, InputHeader, InputMode,
    InputSnapshot, MAX_PADS_PER_INSTANCE, MULTI_PADS_OFFSET, MULTI_PADS_SIZE, MultiPadsBlock,
    VirtualPad,
};
use peerparty_protocol::transport::ShmBacking;

use crate::log;

struct View {
    base: usize,
    size: usize,
    writable: bool,
}

type PadsCache = (usize, u32, u8, [VirtualPad; MAX_PADS_PER_INSTANCE], u32);

/// Consolidated SHM mapping, generation stamp, and fallback snapshot cache.
struct ShmState {
    /// Mapped block: never unmapped during the process lifetime so input threads reading
    /// without a lock never race with unmapping.
    view: AtomicPtr<View>,
    view_name: traced::Mutex<String>,
    attached: AtomicBool,
    /// Monotonic attachment generation (`0` before first attach; increments on each new mapping).
    generation: AtomicU64,
    /// Last complete snapshot read for a block `(base, snapshot)`, returned if the writer is
    /// mid-publish when a reader polls.
    last: traced::Mutex<Option<(usize, InputSnapshot)>>,
    /// Last observed `InputMode` (`u32::MAX` before the first read), so transitions are logged.
    last_mode: AtomicU32,
    /// Last stable `MultiPadsBlock` read, shared across threads for contention fallback.
    last_pads: traced::Mutex<Option<PadsCache>>,
}

impl ShmState {
    const fn new() -> Self {
        Self {
            view: AtomicPtr::new(std::ptr::null_mut()),
            view_name: traced::Mutex::new("input.shm.view_name", String::new()),
            attached: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            last: traced::Mutex::new("input.shm.last", None),
            last_mode: AtomicU32::new(u32::MAX),
            last_pads: traced::Mutex::new("input.shm.last_pads", None),
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn attach_with(
        &self,
        name: &str,
        opener: impl FnOnce(&str) -> Option<(usize, usize, bool)>,
    ) -> AttachOutcome {
        let mut known = crate::sys::lock(&self.view_name);
        if *known == name && self.attached.load(Ordering::Acquire) {
            return AttachOutcome::AlreadyAttached {
                generation: self.generation(),
            };
        }
        match opener(name) {
            Some((base, size, writable)) => {
                *crate::sys::lock(&self.last) = None;
                *self.last_pads.lock() = None;
                self.last_mode.store(u32::MAX, Ordering::Relaxed);
                self.view.store(
                    Box::into_raw(Box::new(View {
                        base,
                        size,
                        writable,
                    })),
                    Ordering::Release,
                );
                *known = name.to_string();
                let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
                self.attached.store(true, Ordering::Release);
                log!(
                    "input: mapped virtual input block {name} ({size} bytes{}, gen={generation})",
                    if writable { ", rw" } else { ", ro" }
                );
                AttachOutcome::AttachedNew { generation }
            }
            None => {
                log!(
                    "input: couldn't map virtual input block {name}{}",
                    crate::sys::wine::tag()
                );
                AttachOutcome::Failed
            }
        }
    }
}

static SHM: ShmState = ShmState::new();

thread_local! {
    /// This thread's last whole read: the block (its address: views are never unmapped,
    /// so a new block has another), its sequence and the snapshot.
    static SEEN: std::cell::Cell<Option<(usize, u32, InputSnapshot)>> = const { std::cell::Cell::new(None) };
    /// Cached `MultiPadsBlock` read per thread: `(base, pad_seq, pad_count, pads, claim_mask)`.
    static SEEN_PADS: std::cell::Cell<Option<PadsCache>> = const { std::cell::Cell::new(None) };
}

/// Last `(base, header_seq, pad_seq)` observed by this thread, for skipping redundant
/// seat hashing when neither SHM block changed since the previous `policy()` call.
pub fn snap_stamp() -> (usize, u32, u32) {
    let h = SEEN
        .try_with(std::cell::Cell::get)
        .ok()
        .flatten()
        .map_or((0, 0), |(b, s, _)| (b, s));
    let p = SEEN_PADS
        .try_with(std::cell::Cell::get)
        .ok()
        .flatten()
        .filter(|(b, ..)| *b == h.0)
        .map_or(0, |(_, s, ..)| s);
    (h.0, h.1, p)
}

/// Lightweight KB/M reader for `GetAsyncKeyState` / `GetKeyState`: reads only mode,
/// `INPUT_FLAG_PAD_HELD`, `FastKeyboardBlock`, and `FastMouseBlock` (no 560-byte
/// `VirtualPad[8]` copy, no `MultiPadsBlock` read, and no seat hashing).
pub fn read_kbm_fast() -> Option<(
    InputMode,
    u32,
    peerparty_protocol::input_shm::VirtualKeyboard,
    peerparty_protocol::input_shm::VirtualMouse,
)> {
    if !attached() {
        return None;
    }
    let v = SHM.view.load(Ordering::Acquire);
    if v.is_null() {
        return None;
    }
    // SAFETY: Views are heap-allocated once and never freed during process lifetime.
    let (base, size) = unsafe { ((*v).base, (*v).size) };
    // SAFETY: `open` validated the mapping alignment, size, and magic.
    let header = unsafe { InputHeader::from_raw(base as *const u8, size) }?;
    let mode = header.mode();
    if mode != InputMode::Virtual {
        return Some((mode, 0, Default::default(), Default::default()));
    }
    let flags = header.flags.load(Ordering::Acquire);
    let kb = if size >= FAST_KB_OFFSET + FAST_KB_SIZE
        // SAFETY: Mapping stays live for process lifetime and size covers `FastKeyboardBlock`.
        && let Some(fk) = unsafe { FastKeyboardBlock::from_mapping(base as *const u8, size) }
        && let Some(k) = fk.read()
    {
        k
    } else {
        read_from(header)?.keyboard
    };
    let mouse = if size >= FAST_MOUSE_OFFSET + FAST_MOUSE_SIZE
        // SAFETY: Mapping stays live for process lifetime and size covers `FastMouseBlock`.
        && let Some(fm) = unsafe { FastMouseBlock::from_mapping(base as *const u8, size) }
        && let Some(m) = fm.read()
    {
        m
    } else {
        read_from(header)?.mouse
    };
    Some((mode, flags, kb, mouse))
}

/// Fast lock-free check: whether an input SHM block is mapped.
pub fn attached() -> bool {
    SHM.attached.load(Ordering::Acquire)
}

/// Outcome of attempting to attach an input SHM block by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachOutcome {
    /// Mapped a new input SHM block (first attach or switched to a different block).
    AttachedNew { generation: u64 },
    /// The requested SHM block was already attached; no remapping occurred.
    AlreadyAttached { generation: u64 },
    /// Failed to open or validate the requested SHM block.
    Failed,
}

/// Opens `PEERPARTY_INPUT_SHM` if set in the process environment.
pub fn init_from_env() -> AttachOutcome {
    let Ok(name) = std::env::var(peerparty_protocol::env::INPUT_SHM) else {
        return AttachOutcome::Failed;
    };
    let name = name.trim();
    if name.is_empty() {
        return AttachOutcome::Failed;
    }
    let outcome = attach(name);
    if !matches!(outcome, AttachOutcome::Failed) {
        log!("input: attached virtual input block at process start from PEERPARTY_INPUT_SHM");
    }
    outcome
}

/// Opens and maps `name` (a `ShmBacking` string).
pub fn attach(name: &str) -> AttachOutcome {
    let outcome = SHM.attach_with(name, open);
    if matches!(outcome, AttachOutcome::AttachedNew { .. }) {
        super::cursor::on_shm_attached();
    }
    outcome
}

/// The bidirectional cursor & coalesced-move channel (offset 256 of the 4 KiB block),
/// when the block is mapped read-write and large enough.
pub fn cursor_channel() -> Option<&'static CursorChannel> {
    if !attached() {
        return None;
    }
    let v = SHM.view.load(Ordering::Acquire);
    if v.is_null() {
        return None;
    }
    // SAFETY: Views are heap-allocated once and never freed during process lifetime.
    let (base, size, writable) = unsafe { ((*v).base, (*v).size, (*v).writable) };
    if !writable || size < CURSOR_CHANNEL_OFFSET + CURSOR_CHANNEL_SIZE {
        return None;
    }
    // SAFETY: `open` validated the mapping and views stay mapped for the process lifetime.
    unsafe { CursorChannel::from_mapping(base as *const u8, size) }
}

/// The BGRA cursor bitmap slot (offset 1024 of the 32 KiB block), when the block is
/// mapped read-write and large enough.
pub fn cursor_bitmap() -> Option<&'static CursorBitmapSlot> {
    if !attached() {
        return None;
    }
    let v = SHM.view.load(Ordering::Acquire);
    if v.is_null() {
        return None;
    }
    // SAFETY: Views are heap-allocated once and never freed during process lifetime.
    let (base, size, writable) = unsafe { ((*v).base, (*v).size, (*v).writable) };
    if !writable || size < CURSOR_BITMAP_OFFSET + CURSOR_BITMAP_SLOT_SIZE {
        return None;
    }
    // SAFETY: `open` validated the mapping and views stay mapped for the process lifetime.
    unsafe { CursorBitmapSlot::from_mapping(base as *const u8, size) }
}

/// The lock-free mouse block (offset 512 of the 32 KiB block), when mapped read-write.
pub fn fast_mouse() -> Option<&'static FastMouseBlock> {
    if !attached() {
        return None;
    }
    let v = SHM.view.load(Ordering::Acquire);
    if v.is_null() {
        return None;
    }
    // SAFETY: Views are heap-allocated once and never freed during process lifetime.
    let (base, size, writable) = unsafe { ((*v).base, (*v).size, (*v).writable) };
    if !writable || size < FAST_MOUSE_OFFSET + FAST_MOUSE_SIZE {
        return None;
    }
    // SAFETY: Mapping stays live for process lifetime and size covers `FastMouseBlock`.
    unsafe { FastMouseBlock::from_mapping(base as *const u8, size) }
}

/// The session compositor's HWND from the input block's pane projection (`0` when none).
pub fn compositor_hwnd() -> u64 {
    if !attached() {
        return 0;
    }
    let v = SHM.view.load(Ordering::Acquire);
    if v.is_null() {
        return 0;
    }
    // SAFETY: Views are heap-allocated once and never freed during process lifetime.
    let (base, size) = unsafe { ((*v).base, (*v).size) };
    // SAFETY: `open` validated the mapping alignment, size, and magic.
    let Some(h) = (unsafe { InputHeader::from_raw(base as *const u8, size) }) else {
        return 0;
    };
    u64::from(h.pane.compositor_hwnd_lo.load(Ordering::Acquire))
        | (u64::from(h.pane.compositor_hwnd_hi.load(Ordering::Acquire)) << 32)
}

/// Reads the current snapshot from the mapped input block, if attached.
/// In `PassThrough` or `BlockAll`, completes in a single atomic mode load.
/// In `Virtual`, merges lock-free `FastMouseBlock`, `FastKeyboardBlock`, and
/// `MultiPadsBlock` (when present) so 8000 Hz mouse updates never cause seqlock retries.
pub fn read() -> Option<InputSnapshot> {
    if !attached() {
        return None;
    }
    let v = SHM.view.load(Ordering::Acquire);
    if v.is_null() {
        return None;
    }
    // SAFETY: Views are heap-allocated once and never freed during process lifetime.
    let (base, size) = unsafe { ((*v).base, (*v).size) };
    // SAFETY: `open` validated alignment, size, and magic, and views stay mapped.
    let header = unsafe { InputHeader::from_raw(base as *const u8, size) }?;
    let mut snap = read_from(header)?;
    if snap.mode != InputMode::Virtual {
        return Some(snap);
    }
    if size >= FAST_MOUSE_OFFSET + FAST_MOUSE_SIZE
        // SAFETY: Mapping stays live for process lifetime and size covers `FastMouseBlock`.
        && let Some(fm) = unsafe { FastMouseBlock::from_mapping(base as *const u8, size) }
        && let Some(m) = fm.read()
    {
        snap.mouse = m;
    }
    if size >= FAST_KB_OFFSET + FAST_KB_SIZE
        // SAFETY: Mapping stays live for process lifetime and size covers `FastKeyboardBlock`.
        && let Some(fk) = unsafe { FastKeyboardBlock::from_mapping(base as *const u8, size) }
        && let Some(k) = fk.read()
    {
        snap.keyboard = k;
    }
    if size >= MULTI_PADS_OFFSET + MULTI_PADS_SIZE
        // SAFETY: Mapping stays live for process lifetime and size covers `MultiPadsBlock`.
        && let Some(mp) = unsafe { MultiPadsBlock::from_mapping(base as *const u8, size) }
    {
        let pseq = mp.pad_seq.load(Ordering::Acquire);
        if pseq != 0 {
            let cached = (pseq & 1 == 0)
                .then(|| SEEN_PADS.try_with(std::cell::Cell::get).ok().flatten())
                .flatten()
                .filter(|(b, s, ..)| *b == base && *s == pseq);
            if let Some((_, _, count, pads, claim_mask)) = cached {
                snap.pad_count = count;
                snap.pads = pads;
                snap.pad_claim_mask = claim_mask;
                if count > 0 {
                    snap.pad = pads[0];
                } else {
                    snap.pad = VirtualPad::default();
                }
            } else {
                let mut got = None;
                for i in 0..TRIES {
                    if let Some((s, count, pads, claim_mask)) = mp.read_stable() {
                        let entry = (base, s, count, pads, claim_mask);
                        let _ = SEEN_PADS.try_with(|c| c.set(Some(entry)));
                        if let Some(mut g) = SHM.last_pads.try_lock() {
                            *g = Some(entry);
                        }
                        got = Some((count, pads, claim_mask));
                        break;
                    }
                    if i < SPIN_FIRST {
                        std::hint::spin_loop();
                    } else {
                        std::thread::yield_now();
                    }
                }
                let fallback = got.or_else(|| {
                    SEEN_PADS
                        .try_with(std::cell::Cell::get)
                        .ok()
                        .flatten()
                        .filter(|(b, ..)| *b == base)
                        .or_else(|| (*SHM.last_pads.lock()).filter(|(b, ..)| *b == base))
                        .map(|(_, _, count, pads, claim_mask)| (count, pads, claim_mask))
                });
                match fallback {
                    Some((count, pads, claim_mask)) => {
                        snap.pad_count = count;
                        snap.pads = pads;
                        snap.pad_claim_mask = claim_mask;
                        if count > 0 {
                            snap.pad = pads[0];
                        } else {
                            snap.pad = VirtualPad::default();
                        }
                    }
                    None => {
                        // Never hand back a torn multi-pad read with `pad_count == 0` /
                        // `wgi_id == 0`, which input layers treat as unplugged pads.
                        return Some(InputSnapshot {
                            mode: InputMode::BlockAll,
                            ..Default::default()
                        });
                    }
                }
            }
        }
    }
    Some(snap)
}

/// How many times a read tries for a whole snapshot while the session writes one, and
/// after how many it lets other threads run (the writer may be waiting for this core).
const TRIES: u32 = 64;
const SPIN_FIRST: u32 = 16;

/// Reads a snapshot from `header`. While the session is writing one, the read waits a
/// moment for it; failing that, the last whole one read stands in. With none read yet
/// the copy's controllers are held still for that one call (`BlockAll`): never a made-up
/// snapshot with no controller, which every input layer would take as the copy's seat
/// being empty (and unplug its own controller for good).
pub(super) fn read_from(header: &InputHeader) -> Option<InputSnapshot> {
    let mode = header.mode();
    let mode_u = mode.as_u32();
    if SHM.last_mode.load(Ordering::Relaxed) != mode_u {
        let prev = SHM.last_mode.swap(mode_u, Ordering::Relaxed);
        if prev != mode_u {
            let from = InputMode::from_u32(prev).map_or("Initial", |m| match m {
                InputMode::PassThrough => "PassThrough",
                InputMode::BlockAll => "BlockAll",
                InputMode::Virtual => "Virtual",
            });
            log!("input: mode {from} -> {mode:?}");
        }
    }
    match mode {
        InputMode::PassThrough => Some(InputSnapshot {
            mode: InputMode::PassThrough,
            ..Default::default()
        }),
        InputMode::BlockAll => Some(InputSnapshot {
            mode: InputMode::BlockAll,
            flags: header.flags.load(Ordering::Acquire),
            ..Default::default()
        }),
        InputMode::Virtual => {
            // The session publishes at most a few hundred times a second; the game asks
            // far more often (every key, every API, every thread). The same sequence as
            // this thread's last whole read is that snapshot: one atomic load, no lock.
            let at = header as *const InputHeader as usize;
            let seq = header.seq.load(Ordering::Acquire);
            if seq & 1 == 0
                && let Some((h, s, snap)) = SEEN.try_with(std::cell::Cell::get).ok().flatten()
                && h == at
                && s == seq
            {
                return Some(snap);
            }
            for i in 0..TRIES {
                if let Some(snap) = header.read_stable() {
                    let _ = SEEN.try_with(|c| c.set(Some((at, snap.seq, snap))));
                    if let Some(mut g) = SHM.last.try_lock() {
                        *g = Some((at, snap));
                    }
                    return Some(snap);
                }
                if i < SPIN_FIRST {
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
            }
            let seen = SEEN
                .try_with(std::cell::Cell::get)
                .ok()
                .flatten()
                .filter(|(h, _, _)| *h == at)
                .map(|(_, _, s)| s);
            let shared = (*crate::sys::lock(&SHM.last))
                .filter(|(h, _)| *h == at)
                .map(|(_, s)| s);
            let last = match (seen, shared) {
                (Some(a), Some(b)) => {
                    if a.seq.wrapping_sub(b.seq) < 0x8000_0000 {
                        Some(a)
                    } else {
                        Some(b)
                    }
                }
                (a, b) => a.or(b),
            };
            crate::log_throttled!(1, |n| {
                log!(
                    "input: the session was writing this copy's input for {TRIES} tries ({n} time(s) so far): {}",
                    if last.is_some() {
                        "the last whole snapshot stands in"
                    } else {
                        "none read yet, its controllers held still for that read"
                    }
                );
            });
            Some(last.unwrap_or(InputSnapshot {
                mode: InputMode::BlockAll,
                ..Default::default()
            }))
        }
    }
}

/// Maps an input SHM block (read-write when allowed, so the hook can write `CursorChannel`
/// feedback, falling back to read-only) and verifies its size and `PPIN` magic.
fn open(name: &str) -> Option<(usize, usize, bool)> {
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, MapViewOfFile, OpenFileMappingW,
        VirtualQuery,
    };
    let (base, file_size, writable) = match ShmBacking::parse(name) {
        Some(ShmBacking::FileMmap { path }) => map_file(&path)?,
        Some(ShmBacking::WinMapping { name: mapping }) => open_mapping(&mapping)?,
        None => {
            let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            let (map, access, writable) = {
                // SAFETY: `wide` is NUL-terminated UTF-16.
                let rw =
                    unsafe { OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, wide.as_ptr()) };
                if !rw.is_null() {
                    (rw, FILE_MAP_READ | FILE_MAP_WRITE, true)
                } else {
                    (
                        // SAFETY: `wide` is NUL-terminated UTF-16.
                        unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) },
                        FILE_MAP_READ,
                        false,
                    )
                }
            };
            if map.is_null() {
                return None;
            }
            // SAFETY: `map` is a valid file mapping handle returned by `OpenFileMappingW`.
            let view = unsafe { MapViewOfFile(map, access, 0, 0, 0) };
            // SAFETY: `map` is no longer needed once mapped.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(map) };
            (view.Value as usize, usize::MAX, writable)
        }
    };
    if base == 0 {
        return None;
    }
    // SAFETY: `MEMORY_BASIC_INFORMATION` is a plain Win32 struct where all-zero is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `base` is non-null mapped address and `info` has exact struct size.
    let got = unsafe {
        VirtualQuery(
            base as *const _,
            &mut info,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    let size = if got == 0 {
        0
    } else {
        info.RegionSize.min(file_size)
    };
    // SAFETY: mapped and readable for `size` bytes.
    let header = unsafe { InputHeader::from_raw(base as *const u8, size) };
    if !header.is_some_and(InputHeader::valid_magic) {
        // SAFETY: `base` was mapped by `MapViewOfFile` above and is not yet published.
        unsafe {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: base as *mut _,
                },
            );
        }
        return None;
    }
    Some((base, size, writable))
}

fn open_mapping(name: &str) -> Option<(usize, usize, bool)> {
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, OpenFileMappingW,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let (map, access, writable) = {
        // SAFETY: `wide` is NUL-terminated UTF-16.
        let rw = unsafe { OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, wide.as_ptr()) };
        if !rw.is_null() {
            (rw, FILE_MAP_READ | FILE_MAP_WRITE, true)
        } else {
            (
                // SAFETY: `wide` is NUL-terminated UTF-16.
                unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) },
                FILE_MAP_READ,
                false,
            )
        }
    };
    if map.is_null() {
        return None;
    }
    // SAFETY: `map` is a valid file mapping handle returned by `OpenFileMappingW`.
    let view = unsafe { MapViewOfFile(map, access, 0, 0, 0) };
    // SAFETY: `map` is no longer needed once mapped.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(map) };
    Some((view.Value as usize, usize::MAX, writable))
}

fn map_file(path: &str) -> Option<(usize, usize, bool)> {
    let path = crate::sys::wine::windows_path(path);
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileSizeEx, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READONLY,
        PAGE_READWRITE,
    };
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let (file, writable) = {
        // SAFETY: `wide` is NUL-terminated UTF-16 and all handle/security args are null.
        let rw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if rw != INVALID_HANDLE_VALUE {
            (rw, true)
        } else {
            // SAFETY: `wide` is NUL-terminated UTF-16 and all handle/security args are null.
            let ro = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                )
            };
            (ro, false)
        }
    };
    if file == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut len = 0i64;
    // SAFETY: `file` is a valid file handle and `len` is a writable stack out-pointer.
    let sized = unsafe { GetFileSizeEx(file, &mut len) } != 0 && len >= INPUT_BLOCK_SIZE as i64;
    let map = if sized {
        // SAFETY: `file` is valid and `sized` verified its length covers `INPUT_BLOCK_SIZE`.
        unsafe {
            CreateFileMappingW(
                file,
                std::ptr::null(),
                if writable {
                    PAGE_READWRITE
                } else {
                    PAGE_READONLY
                },
                0,
                0,
                std::ptr::null(),
            )
        }
    } else {
        std::ptr::null_mut()
    };
    // SAFETY: `file` is no longer needed once the mapping is created (or failed).
    unsafe { CloseHandle(file) };
    if map.is_null() {
        return None;
    }
    // SAFETY: `map` is a valid file mapping handle returned by `CreateFileMappingW`.
    let view = unsafe {
        MapViewOfFile(
            map,
            if writable {
                FILE_MAP_READ | FILE_MAP_WRITE
            } else {
                FILE_MAP_READ
            },
            0,
            0,
            0,
        )
    };
    // SAFETY: `map` is no longer needed once mapped.
    unsafe { CloseHandle(map) };
    Some((
        view.Value as usize,
        usize::try_from(len).unwrap_or(usize::MAX),
        writable,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::input_shm::VirtualPad;
    use peerparty_protocol::transport::FileShm;

    #[test]
    fn file_input_block_maps_and_reads_snapshots() {
        let path = FileShm::path_in(
            &std::env::temp_dir(),
            std::process::id(),
            &[0x44, 0x22, 0x99, 0x01],
        );
        let _ = std::fs::remove_file(&path);
        let shm = FileShm::create(&path, INPUT_BLOCK_SIZE as u64).unwrap();
        let writer = InputHeader::new();
        writer.init();
        let want = InputSnapshot {
            mode: InputMode::Virtual,
            pad: VirtualPad {
                connected: true,
                buttons: 0x1000,
                left_trigger: 128,
                right_trigger: 255,
                thumb_lx: 12345,
                thumb_ly: -23456,
                thumb_rx: 500,
                thumb_ry: -500,
                packet_number: 7,
                ..Default::default()
            },
            ..Default::default()
        };
        writer.publish(&want);
        let bytes: Vec<u8> = (0..INPUT_BLOCK_SIZE / 4)
            // SAFETY: `writer` is a live `InputHeader` covering `INPUT_BLOCK_SIZE` bytes of aligned `u32` words.
            .flat_map(|i| unsafe {
                (*(&writer as *const InputHeader as *const u32).add(i)).to_le_bytes()
            })
            .collect();
        {
            use std::io::Write;
            (&shm.file).write_all(&bytes).unwrap();
        }
        let backing = ShmBacking::FileMmap {
            path: path.display().to_string(),
        }
        .to_env_string();
        let (base, size, _writable) = open(&backing).expect("file input block maps");
        assert_eq!(size, INPUT_BLOCK_SIZE);
        // SAFETY: `open` returned a valid mapped `InputHeader` of `INPUT_BLOCK_SIZE` bytes.
        let reader = unsafe { InputHeader::from_raw(base as *const u8, size) }.unwrap();
        let got = read_from(reader).unwrap();
        assert_eq!(got.mode, InputMode::Virtual);
        assert_eq!(got.pad, want.pad);
        // SAFETY: `base` was mapped by `open` above and is no longer referenced.
        unsafe {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: base as *mut _,
                },
            );
        }
        shm.remove().unwrap();
    }

    /// While the session is writing (or keeps rewriting) a copy's input, a read is the
    /// last whole snapshot or controllers held still, never a Virtual one read torn: a
    /// half-written pad reads as unplugged, and the game would drop its player.
    #[test]
    fn contention_never_reads_a_torn_unplugged_pad() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let whole = |s: &InputSnapshot| {
            s.mode == InputMode::BlockAll || (s.mode == InputMode::Virtual && s.pad.connected)
        };
        // Stuck mid-write: the session's writer stopped between its two sequence bumps.
        let stuck = InputHeader::new();
        stuck.init();
        stuck.publish(&InputSnapshot {
            mode: InputMode::Virtual,
            pad: VirtualPad {
                connected: true,
                ..Default::default()
            },
            ..Default::default()
        });
        stuck.seq.fetch_add(1, Ordering::AcqRel);
        for _ in 0..8 {
            let got = read_from(&stuck).unwrap();
            assert!(whole(&got), "stuck writer: {got:?}");
        }
        // A torn read on a different block never inherits `LAST` from an earlier block.
        let other = InputHeader::new();
        other.init();
        other.publish(&InputSnapshot {
            mode: InputMode::Virtual,
            pad: VirtualPad {
                connected: true,
                buttons: 0xBEEF,
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(read_from(&other).unwrap().pad.buttons, 0xBEEF);
        let fresh_stuck = InputHeader::new();
        fresh_stuck.init();
        fresh_stuck.publish(&InputSnapshot {
            mode: InputMode::Virtual,
            pad: VirtualPad {
                connected: true,
                ..Default::default()
            },
            ..Default::default()
        });
        fresh_stuck.seq.fetch_add(1, Ordering::AcqRel);
        assert_eq!(read_from(&fresh_stuck).unwrap().mode, InputMode::BlockAll);
        // A writer that never stops: every read is whole.
        let busy: &'static InputHeader = Box::leak(Box::new(InputHeader::new()));
        busy.init();
        busy.publish(&InputSnapshot {
            mode: InputMode::Virtual,
            pad: VirtualPad {
                connected: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let writer = std::thread::spawn(move || {
            let mut n = 0u32;
            while !stop.load(Ordering::Relaxed) {
                n = n.wrapping_add(1);
                busy.publish(&InputSnapshot {
                    mode: InputMode::Virtual,
                    pad: VirtualPad {
                        connected: true,
                        buttons: n,
                        packet_number: n,
                        ..Default::default()
                    },
                    ..Default::default()
                });
            }
        });
        let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
        let mut reads = 0;
        while std::time::Instant::now() < until {
            let got = read_from(busy).unwrap();
            assert!(whole(&got), "busy writer: {got:?}");
            reads += 1;
        }
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        assert!(reads > 0);
    }

    #[test]
    fn block_all_read_preserves_standby_flag() {
        let header = InputHeader::new();
        header.init();
        header.publish(&InputSnapshot {
            mode: InputMode::BlockAll,
            flags: peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY,
            ..Default::default()
        });
        let got = read_from(&header).unwrap();
        assert_eq!(got.mode, InputMode::BlockAll);
        assert!(
            got.is_pad_standby(),
            "BlockAll must preserve INPUT_FLAG_PAD_STANDBY for startup cloaked standby"
        );
    }

    #[test]
    fn shm_state_generation_advances_on_new_mapping_and_preserves_on_reattach() {
        let shm = ShmState::new();
        assert_eq!(shm.generation(), 0);

        // Failed attach leaves generation untouched.
        assert_eq!(shm.attach_with("block-a", |_| None), AttachOutcome::Failed);
        assert_eq!(shm.generation(), 0);

        // First successful attach stamps generation 1.
        assert_eq!(
            shm.attach_with("block-a", |_| Some((0x1000, INPUT_BLOCK_SIZE, true))),
            AttachOutcome::AttachedNew { generation: 1 }
        );
        assert_eq!(shm.generation(), 1);

        // Seed cached snapshot/mode/pads; idempotent re-attach must preserve them & generation.
        *crate::sys::lock(&shm.last) = Some((0x1000, InputSnapshot::default()));
        shm.last_mode
            .store(InputMode::Virtual.as_u32(), Ordering::Relaxed);
        let mut opens = 0u32;
        assert_eq!(
            shm.attach_with("block-a", |_| {
                opens += 1;
                Some((0x9999, INPUT_BLOCK_SIZE, true))
            }),
            AttachOutcome::AlreadyAttached { generation: 1 }
        );
        assert_eq!(opens, 0, "idempotent re-attach must not re-open SHM");
        assert_eq!(shm.generation(), 1);
        assert!(crate::sys::lock(&shm.last).is_some());
        assert_eq!(
            shm.last_mode.load(Ordering::Relaxed),
            InputMode::Virtual.as_u32()
        );

        // Switching to a different SHM block advances generation to 2 and clears caches.
        assert_eq!(
            shm.attach_with("block-b", |_| Some((0x2000, INPUT_BLOCK_SIZE, true))),
            AttachOutcome::AttachedNew { generation: 2 }
        );
        assert_eq!(shm.generation(), 2);
        assert!(crate::sys::lock(&shm.last).is_none());
        assert!(shm.last_pads.lock().is_none());
        assert_eq!(shm.last_mode.load(Ordering::Relaxed), u32::MAX);

        // Reclaim leaked test View allocations.
        let v = shm.view.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !v.is_null() {
            // SAFETY: `v` was allocated via `Box::into_raw(Box::new(View { .. }))` inside `attach_with`.
            let _ = unsafe { Box::from_raw(v) };
        }
    }

    #[test]
    fn snap_stamp_ignores_stale_pads_from_previous_block() {
        let prev_seen = SEEN.with(std::cell::Cell::get);
        let prev_pads = SEEN_PADS.with(std::cell::Cell::get);

        SEEN.with(|c| c.set(Some((0x2000, 12, InputSnapshot::default()))));
        SEEN_PADS.with(|c| {
            c.set(Some((
                0x1000,
                99,
                1,
                [VirtualPad::default(); MAX_PADS_PER_INSTANCE],
                0,
            )))
        });
        assert_eq!(snap_stamp(), (0x2000, 12, 0));

        SEEN_PADS.with(|c| {
            c.set(Some((
                0x2000,
                42,
                1,
                [VirtualPad::default(); MAX_PADS_PER_INSTANCE],
                0,
            )))
        });
        assert_eq!(snap_stamp(), (0x2000, 12, 42));

        SEEN.with(|c| c.set(prev_seen));
        SEEN_PADS.with(|c| c.set(prev_pads));
    }

    #[test]
    fn read_from_contention_falls_back_to_thread_local_seen() {
        let header = InputHeader::new();
        header.init();
        header.publish(&InputSnapshot {
            mode: InputMode::Virtual,
            pad: VirtualPad {
                connected: true,
                buttons: 0x1000,
                ..Default::default()
            },
            ..Default::default()
        });
        let first = read_from(&header).unwrap();
        assert_eq!(first.mode, InputMode::Virtual);
        assert_eq!(first.pad.buttons, 0x1000);

        // Simulate `SHM.last` missing (e.g. `try_lock` missed or cleared) while the writer
        // holds an odd seqlock sequence; thread-local `SEEN` should still stand in instead
        // of degrading to `BlockAll`.
        *crate::sys::lock(&SHM.last) = None;
        header.seq.fetch_add(1, Ordering::AcqRel);
        let fallback = read_from(&header).unwrap();
        assert_eq!(fallback.mode, InputMode::Virtual);
        assert_eq!(fallback.pad.buttons, 0x1000);
    }
}
