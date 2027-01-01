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
    FAST_MOUSE_SIZE, FastKeyboardBlock, FastMouseBlock, InputHeader, InputMode, InputSnapshot,
    MAX_PADS_PER_INSTANCE, MULTI_PADS_OFFSET, MULTI_PADS_SIZE, MultiPadsBlock, VirtualPad,
};

use crate::log;

#[path = "shm_open.rs"]
mod shm_open;
use shm_open::open;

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
    let mut full = None;
    let kb = if size >= FAST_KB_OFFSET + FAST_KB_SIZE
        // SAFETY: Mapping stays live for process lifetime and size covers `FastKeyboardBlock`.
        && let Some(fk) = unsafe { FastKeyboardBlock::from_mapping(base as *const u8, size) }
        && let Some(k) = fk.read()
    {
        k
    } else {
        full.insert(read_from(header)?).keyboard
    };
    let mouse = if size >= FAST_MOUSE_OFFSET + FAST_MOUSE_SIZE
        // SAFETY: Mapping stays live for process lifetime and size covers `FastMouseBlock`.
        && let Some(fm) = unsafe { FastMouseBlock::from_mapping(base as *const u8, size) }
        && let Some(m) = fm.read()
    {
        m
    } else if let Some(ref s) = full {
        s.mouse
    } else {
        read_from(header)?.mouse
    };
    Some((mode, flags, kb, mouse))
}

/// Reads only `flags` and `PaneProjection` from `header` without copying `VirtualPad`,
/// `VirtualKeyboard`, `VirtualWheel`, or `MultiPadsBlock`. Returns `None` if the writer
/// holds or bumps `header.seq` so the caller can fall back to `read_from(header)`.
fn read_flags_and_pane(
    header: &InputHeader,
) -> Option<(u32, peerparty_protocol::input_shm::PaneProjection)> {
    let at = header as *const InputHeader as usize;
    let s0 = header.seq.load(Ordering::Acquire);
    if s0 & 1 != 0 {
        return None;
    }
    if let Some((h, s, snap)) = SEEN.try_with(std::cell::Cell::get).ok().flatten()
        && h == at
        && s == s0
    {
        return Some((snap.flags, snap.pane));
    }
    let flags = header.flags.load(Ordering::Relaxed);
    let pn = &header.pane;
    let [u0, u1, u2, u3] = &pn.uv_bits;
    let pane = peerparty_protocol::input_shm::PaneProjection {
        dest_x: pn.dest_x.load(Ordering::Relaxed) as i32,
        dest_y: pn.dest_y.load(Ordering::Relaxed) as i32,
        dest_w: pn.dest_w.load(Ordering::Relaxed),
        dest_h: pn.dest_h.load(Ordering::Relaxed),
        uv_bits: [
            u0.load(Ordering::Relaxed),
            u1.load(Ordering::Relaxed),
            u2.load(Ordering::Relaxed),
            u3.load(Ordering::Relaxed),
        ],
        compositor_hwnd: u64::from(pn.compositor_hwnd_lo.load(Ordering::Relaxed))
            | (u64::from(pn.compositor_hwnd_hi.load(Ordering::Relaxed)) << 32),
        flags: pn.flags.load(Ordering::Relaxed),
    };
    std::sync::atomic::fence(Ordering::Acquire);
    if header.seq.load(Ordering::Relaxed) == s0 {
        Some((flags, pane))
    } else {
        None
    }
}

/// Lightweight cursor reader for `GetCursorPos` / `on_forwarded_mouse_move`: reads only
/// mode, `flags`, `PaneProjection`, and `FastMouseBlock` (no `VirtualPad[8]` copy, no
/// `MultiPadsBlock` read, no `VirtualKeyboard` copy, and no seat hashing).
pub fn read_cursor_fast() -> Option<(
    InputMode,
    u32,
    peerparty_protocol::input_shm::VirtualMouse,
    peerparty_protocol::input_shm::PaneProjection,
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
    let mut full = None;
    let (mode, flags, pane) = if let Some((flags, pane)) = read_flags_and_pane(header) {
        (mode, flags, pane)
    } else {
        let s = full.insert(read_from(header)?);
        if s.mode != InputMode::Virtual {
            return Some((s.mode, s.flags, Default::default(), Default::default()));
        }
        (s.mode, s.flags, s.pane)
    };
    let mouse = if size >= FAST_MOUSE_OFFSET + FAST_MOUSE_SIZE
        // SAFETY: Mapping stays live for process lifetime and size covers `FastMouseBlock`.
        && let Some(fm) = unsafe { FastMouseBlock::from_mapping(base as *const u8, size) }
        && let Some(m) = fm.read()
    {
        m
    } else if let Some(ref s) = full {
        s.mouse
    } else {
        let s = read_from(header)?;
        if s.mode != InputMode::Virtual {
            return Some((s.mode, s.flags, Default::default(), Default::default()));
        }
        s.mouse
    };
    Some((mode, flags, mouse, pane))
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
    SHM.attach_with(name, open)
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

#[cfg(test)]
#[path = "shm_tests.rs"]
mod tests;
