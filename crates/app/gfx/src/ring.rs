//! What a split-screen session shares with its copies' hooks for their frames, whichever
//! way the frames come (`peerparty_protocol::frame_ring`):
//!
//! - `RingBlock`: each copy's ring block, which says which of its frames is newest and
//!   which the session's window is drawing. A named mapping on Windows; a file both sides
//!   map (`ShmBacking::FileMmap`) when the frames come as pixels, the only kind a game
//!   under Wine can reach a native Linux window with.
//! - `PixelFrames`: a copy's frames as pixels, in the file its hook writes them into
//!   (`SurfaceMsg::pixels`), mapped here to read.

use std::sync::Arc;

use peerparty_protocol::frame_ring::{
    BLOCK_SIZE, RingHeader, SLOTS, bytes_per_pixel, pixels_size, slot_bytes,
};
use peerparty_protocol::ipc::SurfaceMsg;
use peerparty_protocol::transport::{FileShm, ShmBacking};

/// Whether a session's copies send their frames as pixels, by `PEERPARTY_COMPOSITOR`
/// (`compositor`, the environment's or the game's setting): always off Windows (a native
/// window can't open Windows' shared textures), and on Windows when it is `pixels` (to try
/// that path there).
pub fn pixel_frames(compositor: Option<&str>) -> bool {
    cfg!(unix) || compositor.is_some_and(|v| v.trim().eq_ignore_ascii_case("pixels"))
}

/// A random suffix for the names nothing should guess.
fn token() -> String {
    peerparty_base::random_array::<8>()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What keeps the block mapped (and its file, removed with it).
#[cfg_attr(unix, expect(dead_code, reason = "holds OS mapping handle alive"))]
enum Keep {
    #[cfg(windows)]
    Mapping(windows_sys::Win32::Foundation::HANDLE),
    #[cfg(windows)]
    File(Option<FileShm>, windows_sys::Win32::Foundation::HANDLE),
    #[cfg(unix)]
    File(Option<FileShm>, peerparty_rt::mmap::Mmap),
}

/// One copy's ring block.
pub struct RingBlock {
    /// What the hook is told (`HostMsg::Capture`'s `ring`).
    pub name: String,
    view: *mut u8,
    keep: Keep,
    /// Auto-reset event signalled right after the compositor's `Present(1, 0)` so the
    /// copy can pace its frames to the display refresh (`HostMsg::Capture`'s `pace`).
    #[cfg(windows)]
    pace: Option<(String, windows_sys::Win32::Foundation::HANDLE)>,
}

// SAFETY: `RingBlock` owns its OS mapping/event handles and only exposes atomic header
// access and immutable handle names across threads.
unsafe impl Send for RingBlock {}
// SAFETY: Shared access only reads atomic fields in `RingHeader` and signals the OS event/futex.
unsafe impl Sync for RingBlock {}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    peerparty_base::wide_str(s)
}

#[cfg(windows)]
fn create_pace_event(pid: u32) -> Option<(String, windows_sys::Win32::Foundation::HANDLE)> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::CreateEventW;
    let name = format!(r"Local\peerparty-pace-{pid}-{}", token());
    let wide_name = wide(&name);
    // SAFETY: `wide_name` is NUL-terminated for the duration of `CreateEventW`.
    let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide_name.as_ptr()) };
    if h.is_null() {
        return None;
    }
    // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
    if unsafe { GetLastError() } == 183 {
        // SAFETY: `h` is a valid event handle owned exclusively by this branch.
        unsafe { CloseHandle(h) };
        return None;
    }
    Some((name, h))
}

impl RingBlock {
    /// A fresh block for the copy with process id `pid`, in a named mapping.
    #[cfg(windows)]
    pub fn create(pid: u32) -> Option<Arc<RingBlock>> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
        };
        let name = format!(r"Local\peerparty-ring-{pid}-{}", token());
        let wide_name = wide(&name);
        // SAFETY: `wide_name` is NUL-terminated and 4096 bytes fits in the low size dword.
        let map = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                4096,
                wide_name.as_ptr(),
            )
        };
        if map.is_null() {
            return None;
        }
        // ERROR_ALREADY_EXISTS: someone else's block of that name.
        // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
        if unsafe { GetLastError() } == 183 {
            // SAFETY: `map` is a valid handle owned exclusively by this branch.
            unsafe { CloseHandle(map) };
            return None;
        }
        // SAFETY: `map` is a valid 4096-byte file-mapping handle.
        let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 4096) }.Value as *mut u8;
        if view.is_null() {
            // SAFETY: `map` is valid and mapping failed.
            unsafe { CloseHandle(map) };
            return None;
        }
        let b = RingBlock {
            name,
            view,
            keep: Keep::Mapping(map),
            pace: create_pace_event(pid),
        };
        b.header().init();
        Some(Arc::new(b))
    }

    /// A fresh block in a file of its own in `dir` (where the hook makes its pixel files
    /// too), for the copy with process id `pid`.
    pub fn create_file(dir: &std::path::Path, pid: u32) -> Option<Arc<RingBlock>> {
        let file =
            FileShm::create(&dir.join(format!("peerparty-ring-{pid}-{}", token())), 4096).ok()?;
        let name = ShmBacking::FileMmap {
            path: file.path.to_string_lossy().into_owned(),
        }
        .to_env_string();
        #[cfg(windows)]
        let (view, keep) = {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Memory::{
                CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
            };
            // SAFETY: `file.file` is an open read/write file handle valid for this call.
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
            // SAFETY: `map` is a valid 4096-byte file-mapping handle.
            let view =
                unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 4096) }.Value as *mut u8;
            if view.is_null() {
                // SAFETY: `map` is valid and mapping failed.
                unsafe { CloseHandle(map) };
                let _ = file.remove();
                return None;
            }
            (view, Keep::File(Some(file), map))
        };
        #[cfg(unix)]
        let (view, keep) = {
            let Ok(m) = peerparty_rt::mmap::Mmap::shared(&file.file, 4096) else {
                let _ = file.remove();
                return None;
            };
            (m.as_ptr(), Keep::File(Some(file), m))
        };
        let b = RingBlock {
            name,
            view,
            keep,
            #[cfg(windows)]
            pace: create_pace_event(pid),
        };
        b.header().init();
        Some(Arc::new(b))
    }

    /// Returns the mapped [`RingHeader`] shared with the game hook.
    pub fn header(&self) -> &RingHeader {
        #[expect(
            clippy::expect_used,
            reason = "mapped view is page-aligned and sized to BLOCK_SIZE"
        )]
        // SAFETY: `self.view` is a live page-aligned read/write mapping of at least `BLOCK_SIZE` bytes.
        unsafe { RingHeader::from_raw(self.view, BLOCK_SIZE) }.expect("a page-aligned view")
    }

    /// The per-copy pace event's name, if one was created (`HostMsg::Capture`'s `pace`).
    pub fn pace_event_name(&self) -> Option<&str> {
        #[cfg(windows)]
        return self.pace.as_ref().map(|(n, _)| n.as_str());
        #[cfg(not(windows))]
        None
    }

    /// Whether this ring supports cross-process compositor VBlank wakeups (Windows
    /// named pace event or Linux shared-memory `futex` on `RingHeader::pace_seq`).
    pub fn has_pace(&self) -> bool {
        #[cfg(windows)]
        return self.pace.is_some();
        #[cfg(target_os = "linux")]
        return true;
        #[cfg(all(not(windows), not(target_os = "linux")))]
        return false;
    }

    /// Raw file descriptor backing this shared-memory `RingBlock` on Unix (sent over
    /// `SCM_RIGHTS` to `vk_layer` so it can map `RingHeader` across container namespaces).
    #[cfg(unix)]
    pub fn file_raw_fd(&self) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        let Keep::File(file, _) = &self.keep;
        file.as_ref().map(|f| f.file.as_raw_fd())
    }

    /// Wakes the copy if it is waiting on the compositor's refresh boundary.
    pub fn signal_pace(&self) {
        #[cfg(windows)]
        if let Some((_, h)) = &self.pace {
            // SAFETY: `*h` is a valid event handle owned by `self`.
            unsafe { windows_sys::Win32::System::Threading::SetEvent(*h) };
        }
        #[cfg(target_os = "linux")]
        {
            self.header().bump_pace_seq();
            // SAFETY: `pace_seq_ptr()` points to a live, 4-byte-aligned atomic u32 inside `self.view`.
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.header().pace_seq_ptr(),
                    libc::FUTEX_WAKE,
                    i32::MAX,
                    std::ptr::null::<libc::timespec>(),
                    std::ptr::null::<u32>(),
                    0i32,
                );
            }
        }
    }

    /// Whether it's a file (the frames come as pixels).
    pub fn is_file(&self) -> bool {
        matches!(self.keep, Keep::File(..))
    }
}

impl Drop for RingBlock {
    fn drop(&mut self) {
        self.header()
            .set_flag(peerparty_protocol::frame_ring::FLAG_COMPOSITOR_LIVE, false);
        self.signal_pace();
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            if let Some((_, h)) = self.pace.take() {
                // SAFETY: `h` is owned by `self` and closed once on drop.
                unsafe { CloseHandle(h) };
            }
            // SAFETY: `self.view` is a live mapping owned by `self` and unmapped once on drop.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view.cast(),
                })
            };
            match &mut self.keep {
                // SAFETY: `*map` is owned by `self` and closed once on drop.
                Keep::Mapping(map) => unsafe {
                    CloseHandle(*map);
                },
                Keep::File(file, map) => {
                    // SAFETY: `*map` is owned by `self` and closed once on drop.
                    unsafe { CloseHandle(*map) };
                    if let Some(f) = file.take() {
                        let _ = f.remove();
                    }
                }
            }
        }
        #[cfg(unix)]
        {
            let Keep::File(file, _) = &mut self.keep;
            if let Some(f) = file.take() {
                let _ = f.remove();
            }
        }
    }
}

/// A read-only mapping of a whole file.
struct ReadMap {
    ptr: *const u8,
    len: usize,
    #[cfg(windows)]
    map: windows_sys::Win32::Foundation::HANDLE,
}

impl ReadMap {
    fn open(path: &std::path::Path) -> Option<ReadMap> {
        // Opened sharing reads, writes and deletes: the hook writes it and deletes it
        // when it's done with it.
        let f = FileShm::open(path, false).ok()?;
        let len = usize::try_from(f.size).ok().filter(|l| *l > 0)?;
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Memory::{
                CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
            };
            // SAFETY: `f.file` is an open file handle valid for creating a read-only mapping.
            let map = unsafe {
                CreateFileMappingW(
                    f.file.as_raw_handle(),
                    std::ptr::null(),
                    PAGE_READONLY,
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            if map.is_null() {
                return None;
            }
            // SAFETY: `map` is a valid file-mapping handle covering at least `len` bytes.
            let ptr = unsafe { MapViewOfFile(map, FILE_MAP_READ, 0, 0, len) }.Value as *const u8;
            if ptr.is_null() {
                // SAFETY: `map` is owned by this function and mapping failed.
                unsafe { CloseHandle(map) };
                return None;
            }
            Some(ReadMap { ptr, len, map })
        }
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: `f.file` is an open file descriptor of at least `len > 0` bytes.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    f.file.as_raw_fd(),
                    0,
                )
            };
            (ptr != libc::MAP_FAILED).then(|| ReadMap {
                ptr: ptr as *const u8,
                len,
            })
        }
    }
}

impl Drop for ReadMap {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.map` are owned by `self` and released once on drop.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr as *mut _,
            });
            windows_sys::Win32::Foundation::CloseHandle(self.map);
        }
        // SAFETY: `self.ptr` was returned by `mmap` with length `self.len` and is unmapped once.
        #[cfg(unix)]
        unsafe {
            libc::munmap(self.ptr as *mut _, self.len);
        }
    }
}

/// One generation of a copy's frames as pixels.
pub struct PixelFrames {
    /// Surface generation counter from the hook.
    pub generation: u32,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// A typed `DXGI_FORMAT` (`frame_ring::bytes_per_pixel` knows it).
    pub format: u32,
    /// DXGI color space identifier.
    pub color_space: u32,
    /// Row stride in bytes.
    pub stride: u32,
    slot: usize,
    map: ReadMap,
}

// SAFETY: `PixelFrames` only exposes immutable reads from its owned read-only mapping.
unsafe impl Send for PixelFrames {}
// SAFETY: Shared references only read immutable mapped bytes via `slot()`.
unsafe impl Sync for PixelFrames {}

impl PixelFrames {
    /// The file a `surface` of pixels names, mapped. None when it isn't one, is gone, or
    /// is smaller than its frames.
    pub fn open(m: &SurfaceMsg) -> Option<PixelFrames> {
        let path = m.pixels.as_ref()?;
        let bpp = bytes_per_pixel(m.format)?;
        if m.width == 0
            || m.height == 0
            || u64::from(m.stride) < u64::from(m.width) * u64::from(bpp)
        {
            eprintln!(
                "peerparty: session: a copy's pixel frames ({}x{}, stride {}) don't add up; its pane stays on its window",
                m.width, m.height, m.stride
            );
            return None;
        }
        let (Some(size), Some(slot)) = (
            pixels_size(m.stride, m.height),
            slot_bytes(m.stride, m.height),
        ) else {
            return None;
        };
        let map = ReadMap::open(std::path::Path::new(path))?;
        if map.len < size {
            eprintln!(
                "peerparty: session: a copy's pixel file is {} bytes, smaller than its {size} bytes of frames",
                map.len
            );
            return None;
        }
        Some(PixelFrames {
            generation: m.generation,
            width: m.width,
            height: m.height,
            format: m.format,
            color_space: m.color_space,
            stride: m.stride,
            slot,
            map,
        })
    }

    /// Slot `i`'s rows (`stride` bytes each, `height` of them).
    pub fn slot(&self, i: usize) -> &[u8] {
        let i = i % SLOTS;
        // SAFETY: `open()` verified `map.len >= pixels_size(stride, height)` which covers all `SLOTS`.
        unsafe {
            std::slice::from_raw_parts(
                self.map.ptr.add(i * self.slot),
                self.stride as usize * self.height as usize,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pixel file as a hook writes one (three slots, each a frame's rows), mapped
    /// through its `surface`; a ring block in a file the hook would map by its name.
    #[test]
    fn pixel_files_and_file_rings_map() {
        let dir = std::env::temp_dir().join(format!("peerparty-ring-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h, stride) = (4u32, 3u32, 16u32);
        let path = dir.join("pixels-1-2");
        let mut bytes = vec![0u8; pixels_size(stride, h).unwrap()];
        bytes[slot_bytes(stride, h).unwrap()] = 0xab;
        std::fs::write(&path, &bytes).unwrap();
        let m = SurfaceMsg {
            pid: 1,
            generation: 2,
            textures: Vec::new(),
            content: 0,
            release: 0,
            width: w,
            height: h,
            format: 87,
            api: "vulkan".into(),
            color_space: 0,
            pixels: Some(path.to_string_lossy().into_owned()),
            stride,
        };
        let p = PixelFrames::open(&m).expect("mapped");
        assert_eq!(p.slot(1)[0], 0xab);
        assert_eq!(p.slot(0).len(), (stride * h) as usize);
        assert!(
            PixelFrames::open(&SurfaceMsg {
                height: 4000,
                ..m.clone()
            })
            .is_none(),
            "a file too small for its frames"
        );
        assert!(
            PixelFrames::open(&SurfaceMsg {
                width: 0,
                ..m.clone()
            })
            .is_none(),
            "an empty frame"
        );
        assert!(
            PixelFrames::open(&SurfaceMsg {
                height: 0,
                ..m.clone()
            })
            .is_none(),
            "an empty frame"
        );
        assert!(
            PixelFrames::open(&SurfaceMsg {
                pixels: None,
                ..m.clone()
            })
            .is_none()
        );
        drop(p);

        let ring = RingBlock::create_file(&dir, 1).expect("a ring file");
        assert!(ring.is_file() && ring.header().valid());
        let Some(ShmBacking::FileMmap { path: rp }) = ShmBacking::parse(&ring.name) else {
            panic!("{}", ring.name)
        };
        assert!(std::path::Path::new(&rp).is_file());
        drop(ring);
        assert!(
            !std::path::Path::new(&rp).exists(),
            "removed with the block"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_signal_pace_wakes_futex_waiter() {
        let dir = std::env::temp_dir().join(format!("peerparty-ring-futex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ring = RingBlock::create_file(&dir, 99).expect("ring file");
        assert!(ring.has_pace());
        assert!(ring.file_raw_fd().is_some());

        let seq0 = ring.header().pace_seq();
        let wake_ring = ring.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(15));
            wake_ring.signal_pace();
        });

        let ts = libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        };
        let start = std::time::Instant::now();
        // SAFETY: `pace_seq_ptr()` points to a live, 4-byte-aligned atomic u32 inside `ring`.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_futex,
                ring.header().pace_seq_ptr(),
                libc::FUTEX_WAIT,
                seq0,
                &ts as *const libc::timespec,
                std::ptr::null::<u32>(),
                0i32,
            )
        };
        t.join().unwrap();
        assert!(rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN));
        assert!(start.elapsed() < std::time::Duration::from_millis(500));
        assert_eq!(ring.header().pace_seq(), seq0.wrapping_add(1));

        drop(ring);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
