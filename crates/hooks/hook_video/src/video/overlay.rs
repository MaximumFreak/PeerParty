//! Inbound overlay frame block (`protocol::shm::FrameHeader`): maps the launcher's
//! shared-memory overlay pixels and reads lock-free complete frames for the graphics
//! backends to composite onto the game's back buffer.

use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::traced;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use peerparty_protocol::shm::{FrameHeader, HEADER_SIZE, fits};
use peerparty_protocol::transport::ShmBacking;

use crate::log;

/// Consolidated shared-memory overlay mapping and staging buffer state.
///
/// Lock discipline:
/// - `view` is a lock-free `AtomicPtr<View>` (`Acquire`/`Release`); replaced blocks stay
///   mapped so concurrent present threads never dangle.
/// - `view_name` serializes `attach` against concurrent mapping attempts and is never
///   acquired while holding `copy`.
/// - `copy` holds the last stable frame pixels (up to 33 MB at 4K) and is guarded on the
///   hidden fast path by `held` (`AtomicBool`, `AcqRel`) so hidden overlays never lock.
struct OverlayState {
    view: AtomicPtr<View>,
    view_name: traced::Mutex<String>,
    copy: traced::Mutex<Vec<u32>>,
    held: AtomicBool,
}

impl OverlayState {
    const fn new() -> Self {
        Self {
            view: AtomicPtr::new(std::ptr::null_mut()),
            view_name: traced::Mutex::new("video.overlay.view_name", String::new()),
            copy: traced::Mutex::new("video.overlay.copy", Vec::new()),
            held: AtomicBool::new(false),
        }
    }

    fn view(&self) -> (usize, usize) {
        let v = self.view.load(Ordering::Acquire);
        if v.is_null() {
            (0, 0)
        } else {
            // SAFETY: `v` is a non-null `Box::into_raw` `View` that is never freed.
            unsafe { ((*v).base, (*v).size) }
        }
    }
}

static STATE: OverlayState = OverlayState::new();

struct View {
    base: usize,
    size: usize,
}

/// Opens and maps `name` (a `ShmBacking` string or Win32 mapping name). Returns true if
/// mapped (or already mapped under `name`).
pub fn attach(name: &str) -> bool {
    let mut known = crate::sys::lock(&STATE.view_name);
    if *known == name && !STATE.view.load(Ordering::Acquire).is_null() {
        return true;
    }
    match open(name) {
        Some((base, size)) => {
            STATE.view.store(
                Box::into_raw(Box::new(View { base, size })),
                Ordering::Release,
            );
            *known = name.to_string();
            true
        }
        None => {
            log!(
                "video: couldn't open the overlay's frame {name}{}",
                crate::sys::wine::tag()
            );
            false
        }
    }
}

/// Clears the attached test overlay block so it cannot leak into subsequent tests in
/// the same process.
#[cfg(test)]
pub(super) fn detach() {
    let mut known = crate::sys::lock(&STATE.view_name);
    STATE.view.store(std::ptr::null_mut(), Ordering::Release);
    known.clear();
    if STATE.held.swap(false, Ordering::AcqRel) {
        *STATE.copy.lock() = Vec::new();
    }
}

/// Maps a frame block, a named mapping or a file (`ShmBacking`): its base and its size as
/// mapped, so a frame can't be read past the block's end whatever its header says.
fn open(name: &str) -> Option<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        OpenFileMappingW, UnmapViewOfFile, VirtualQuery,
    };
    let (base, file_size) = match ShmBacking::parse(name) {
        Some(ShmBacking::FileMmap { path }) => map_file(&path)?,
        Some(ShmBacking::WinMapping { name: mapping }) => open_mapping(&mapping)?,
        None => {
            let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            // SAFETY: `wide` is NUL-terminated and valid for `OpenFileMappingW`.
            let map = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) };
            if map.is_null() {
                return None;
            }
            // SAFETY: `map` is a valid read-only file mapping handle.
            let view = unsafe { MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0) };
            // SAFETY: Closing `map` does not invalidate the mapped view.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(map) };
            (view.Value as usize, usize::MAX)
        }
    };
    if base == 0 {
        return None;
    }
    // SAFETY: `MEMORY_BASIC_INFORMATION` is a plain C struct valid when zeroed.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `base` is a mapped view address and `info` is valid writable storage.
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
    // SAFETY: mapped and readable for `size` bytes, and never unmapped (see VIEW).
    let header = unsafe { FrameHeader::from_raw(base as *const u8, size) };
    if !header.is_some_and(FrameHeader::valid_magic) {
        // Not a frame block (or not one yet): its view goes, or each retry would map
        // another for the game's life.
        // SAFETY: `base` was returned by `MapViewOfFile` and is not stored anywhere else.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: base as *mut _,
            })
        };
        log!(
            "video: overlay frame {name} isn't a frame block ({size} bytes, no PeerParty header); not used"
        );
        return None;
    }
    log!("video: overlay frame {name} mapped ({size} bytes)");
    Some((base, size))
}

fn open_mapping(name: &str) -> Option<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{FILE_MAP_READ, MapViewOfFile, OpenFileMappingW};
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and valid for `OpenFileMappingW`.
    let map = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) };
    if map.is_null() {
        return None;
    }
    // SAFETY: `map` is a valid read-only file mapping handle.
    let view = unsafe { MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0) };
    // SAFETY: Closing `map` does not invalidate the mapped view.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(map) };
    Some((view.Value as usize, usize::MAX))
}

fn map_file(path: &str) -> Option<(usize, usize)> {
    let path = crate::sys::wine::windows_path(path);
    let path: &str = &path;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileSizeEx, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
    };
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and flags match Win32 `CreateFileW`.
    let file = unsafe {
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
    if file == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut len = 0i64;
    // SAFETY: `file` is a valid open handle and `len` is writable stack storage.
    let sized = unsafe { GetFileSizeEx(file, &mut len) } != 0 && len >= HEADER_SIZE as i64;
    let map = if sized {
        // SAFETY: `file` is a valid open file handle of at least `HEADER_SIZE` bytes.
        unsafe {
            CreateFileMappingW(
                file,
                std::ptr::null(),
                PAGE_READONLY,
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
    // SAFETY: `map` is a valid read-only file mapping handle.
    let view = unsafe { MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0) };
    // SAFETY: Closing `map` does not invalidate the mapped view.
    unsafe { CloseHandle(map) };
    Some((
        view.Value as usize,
        usize::try_from(len).unwrap_or(usize::MAX),
    ))
}

fn header() -> Option<(&'static FrameHeader, usize)> {
    let (base, size) = STATE.view();
    // SAFETY: `STATE.view()` returns a mapped region kept alive for the process lifetime.
    let h = unsafe { FrameHeader::from_raw(base as *const u8, size) }?;
    Some((h, size))
}

/// A complete frame to draw: its sequence number, size and pixels (premultiplied BGRA).
pub struct Frame {
    pub seq: u32,
    pub w: u32,
    pub h: u32,
    pub px: *const u32,
    /// The block it is in (None: pixels that aren't in shared memory, a test's).
    pub(super) header: Option<&'static FrameHeader>,
}

/// The current frame if the overlay (or a notification) is showing, else None.
pub fn frame() -> Option<Frame> {
    let (header, size) = header()?;
    if !header.is_visible() {
        if STATE.held.swap(false, Ordering::AcqRel) {
            *STATE.copy.lock() = Vec::new();
        }
        return None;
    }
    let (seq, w, h) = header.read_dims();
    if !fits(w, h, size) {
        return None;
    }
    let px = (header as *const FrameHeader as usize + HEADER_SIZE) as *const u32;
    Some(Frame {
        seq,
        w,
        h,
        px,
        header: Some(header),
    })
}

impl Frame {
    /// Whether the launcher is writing this frame right now (its sequence is odd).
    pub fn writing(&self) -> bool {
        self.seq & 1 == 1
    }

    /// Copies the frame out of shared memory and checks afterwards that the launcher
    /// didn't rewrite it meanwhile.
    pub fn stable(&self) -> Option<traced::MutexGuard<'static, Vec<u32>>> {
        if self.writing() {
            return None;
        }
        let n = self.w as usize * self.h as usize;
        let mut copy = STATE.copy.lock();
        STATE.held.store(true, Ordering::Release);
        copy.clear();
        copy.reserve(n);
        // SAFETY: `copy` has reserved `n` elements and `self.px` points to `n` valid `u32` pixels per `fits`.
        unsafe {
            std::ptr::copy_nonoverlapping(self.px, copy.as_mut_ptr(), n);
            copy.set_len(n);
        }
        let unchanged = self
            .header
            .is_none_or(|h| SeqLock::new(&h.seq).unchanged(self.seq));
        unchanged.then_some(copy)
    }

    /// Copies the frame into `dst` (rows `pitch` bytes apart) if read whole (`stable`).
    ///
    /// # Safety
    /// `dst` must hold `h` rows of `pitch` bytes, `pitch >= w * 4`.
    pub unsafe fn copy_to(&self, dst: *mut u8, pitch: usize) -> bool {
        let Some(px) = self.stable() else {
            return false;
        };
        // SAFETY: Caller satisfies `write_rows` preconditions and `px` is this frame's stable copy.
        unsafe { self.write_rows(&px, dst, pitch) };
        true
    }

    /// Writes a `stable` copy of this frame into `dst` (rows `pitch` bytes apart). For a
    /// texture mapped with DISCARD, take the copy first: a mapping left unwritten holds
    /// garbage, which would be drawn.
    ///
    /// # Safety
    /// As `copy_to`; `px` must be this frame's `stable` copy.
    pub unsafe fn write_rows(&self, px: &[u32], dst: *mut u8, pitch: usize) {
        let Some(row) = (self.w as usize).checked_mul(4) else {
            return;
        };
        let Some(need) = (self.w as usize).checked_mul(self.h as usize) else {
            return;
        };
        if dst.is_null() || pitch < row || px.len() < need {
            return;
        }
        // Rows back to back (a texture as wide as the frame): one copy.
        if pitch == row {
            // SAFETY: Caller guarantees `dst` holds `h` rows of `row` bytes and `px.len() >= need`.
            unsafe {
                std::ptr::copy_nonoverlapping(px.as_ptr() as *const u8, dst, row * self.h as usize)
            };
            return;
        }
        for y in 0..self.h as usize {
            // SAFETY: Row `y` is in bounds of both `px` and `dst` per checks and caller contract.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (px.as_ptr() as *const u8).add(y * row),
                    dst.add(y * pitch),
                    row,
                )
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::shm::{FrameWrite, block_size};
    use peerparty_protocol::transport::FileShm;

    #[test]
    fn a_file_block_maps_at_its_size() {
        let path = FileShm::path_in(
            &std::env::temp_dir(),
            std::process::id(),
            &[0x5a, 0x11, 0x77, 0x02],
        );
        let _ = std::fs::remove_file(&path);
        let (w, h) = (4u32, 2u32);
        let size = block_size((w * h) as usize).unwrap();
        let shm = FileShm::create(&path, size as u64).unwrap();
        let writer = FrameHeader::new();
        writer.init(w * h);
        writer.publish(
            &FrameWrite {
                visible: true,
                w,
                h,
                ..Default::default()
            },
            || {},
        );
        let header: Vec<u8> = (0..HEADER_SIZE / 4)
            .flat_map(|i| {
                // SAFETY: `i` ranges over `0..HEADER_SIZE / 4` within `FrameHeader`.
                unsafe { (*(&writer as *const FrameHeader as *const u32).add(i)).to_le_bytes() }
            })
            .collect();
        {
            use std::io::Write;
            (&shm.file).write_all(&header).unwrap();
        }
        let name = ShmBacking::FileMmap {
            path: path.display().to_string(),
        }
        .to_env_string();
        let (base, mapped) = open(&name).expect("the file block maps");
        assert_eq!(mapped, size, "the file's bytes, not the view's whole pages");
        // SAFETY: `base` is mapped and readable for `mapped` bytes as returned by `open`.
        let read = unsafe { FrameHeader::from_raw(base as *const u8, mapped) }
            .unwrap()
            .read();
        assert!(read.visible && !read.writing());
        assert_eq!((read.w, read.h), (w, h));
        assert!(fits(read.w, read.h, mapped) && !fits(w, h + 1, mapped));
        assert_eq!(open(&format!("file:{}.missing", path.display())), None);
        // SAFETY: `base` was mapped by `open` and is no longer referenced after this call.
        unsafe {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: base as *mut _,
                },
            )
        };
        shm.remove().unwrap();
    }

    /// Rows land `pitch` apart, in one copy when that is the frame's own width, and the
    /// padding past each row is left alone.
    #[test]
    fn rows_are_written_at_the_pitch() {
        let px: Vec<u32> = (1..=6).collect();
        let f = Frame {
            seq: 2,
            w: 3,
            h: 2,
            px: px.as_ptr(),
            header: None,
        };
        let copy = f.stable().expect("a frame not in shared memory is whole");
        assert_eq!(&copy[..], &px[..]);
        let mut tight = [0u32; 6];
        // SAFETY: `tight` holds 2 rows of 12 bytes (3 `u32`s each).
        unsafe { f.write_rows(&copy, tight.as_mut_ptr() as *mut u8, 12) };
        assert_eq!(tight, [1, 2, 3, 4, 5, 6]);
        let mut padded = [9u32; 8];
        // SAFETY: `padded` holds 2 rows of 16 bytes (4 `u32`s each).
        unsafe { f.write_rows(&copy, padded.as_mut_ptr() as *mut u8, 16) };
        assert_eq!(padded, [1, 2, 3, 9, 4, 5, 6, 9]);
        // Short pitch or null destination must be a safe no-op.
        let mut untouched = [7u32; 6];
        // SAFETY: `write_rows` returns early when `pitch < row` without writing to `untouched`.
        unsafe { f.write_rows(&copy, untouched.as_mut_ptr() as *mut u8, 8) };
        assert_eq!(untouched, [7u32; 6]);
        // SAFETY: `write_rows` returns early when `dst` is null.
        unsafe { f.write_rows(&copy, std::ptr::null_mut(), 12) };
        drop(copy);
        assert!(STATE.held.load(Ordering::Acquire));
    }

    /// A block without a frame header isn't used (and its view is let go).
    #[test]
    fn a_block_with_no_header_is_let_go() {
        let path = FileShm::path_in(
            &std::env::temp_dir(),
            std::process::id(),
            &[0x5a, 0x11, 0x77, 0x03],
        );
        let _ = std::fs::remove_file(&path);
        let size = block_size(8).unwrap();
        let shm = FileShm::create(&path, size as u64).unwrap();
        {
            use std::io::Write;
            (&shm.file).write_all(&vec![0xAB; HEADER_SIZE]).unwrap();
        }
        let name = ShmBacking::FileMmap {
            path: path.display().to_string(),
        }
        .to_env_string();
        assert_eq!(open(&name), None);
        shm.remove().unwrap();
    }
}
