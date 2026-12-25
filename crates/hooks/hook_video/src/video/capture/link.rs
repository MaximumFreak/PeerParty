//! Shared-memory ring block, frame event, and optional pace event mapping (`Link`) plus
//! lock-protected queries against the active `RingHeader`.

use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, RingHeader};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use super::state::STATE;
use super::{enabled, pixels, wide};

/// The session's ring block, frame event, and optional pace event, mapped and opened.
pub(super) struct Link {
    pub(super) map: HANDLE,
    pub(super) view: *mut u8,
    pub(super) event: HANDLE,
    /// Auto-reset event signalled by the compositor right after `Present(1, 0)`.
    pub(super) pace: HANDLE,
    /// A ring in a file (`ShmBacking::FileMmap`): its directory, as the session names it
    /// (where pixel files go).
    pub(super) dir: Option<String>,
}

// SAFETY: `Link` owns valid Win32 handles and a mapped view synchronized via `STATE.link`.
unsafe impl Send for Link {}
// SAFETY: Shared access to `RingHeader` uses atomic operations only.
unsafe impl Sync for Link {}

impl Drop for Link {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        // SAFETY: `self` owns `view`, `map`, and any non-null `event`/`pace` handles.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.cast(),
            });
            CloseHandle(self.map);
            if !self.event.is_null() {
                CloseHandle(self.event);
            }
            if !self.pace.is_null() {
                CloseHandle(self.pace);
            }
        }
    }
}

/// The ring's mapping: a named one (a plain name or `ShmBacking::WinMapping`), or one of
/// the file `ShmBacking::FileMmap` names (a Linux path under Wine).
pub(super) fn open_ring(ring: &str) -> Option<(HANDLE, Option<String>)> {
    use peerparty_protocol::transport::ShmBacking;
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_ALL_ACCESS, OpenFileMappingW, PAGE_READWRITE,
    };
    let Some(ShmBacking::FileMmap { path }) = ShmBacking::parse(ring) else {
        let name = match ShmBacking::parse(ring) {
            Some(ShmBacking::WinMapping { name }) => name,
            _ => ring.to_string(),
        };
        // SAFETY: `wide(&name)` is a NUL-terminated UTF-16 string.
        let map = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, wide(&name).as_ptr()) };
        return (!map.is_null()).then_some((map, None));
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    };
    let local = crate::sys::wine::windows_path(&path).into_owned();
    // SAFETY: `wide(&local)` is a NUL-terminated UTF-16 path string.
    let file = unsafe {
        CreateFileW(
            wide(&local).as_ptr(),
            0x8000_0000 | 0x4000_0000,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if file == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: `file` is a valid open file handle.
    let map = unsafe {
        windows_sys::Win32::System::Memory::CreateFileMappingW(
            file,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            0,
            std::ptr::null(),
        )
    };
    // SAFETY: Closing `file` after creating the file mapping object.
    unsafe { CloseHandle(file) };
    let dir = path
        .rfind(['/', '\\'])
        .map(|i| path[..i].to_string())
        .filter(|d| !d.is_empty());
    (!map.is_null()).then_some((map, dir))
}

pub(super) fn open_link(ring: &str, event: Option<&str>, pace: Option<&str>) -> Option<Link> {
    use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MapViewOfFile};
    use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW};
    let (map, dir) = open_ring(ring)?;
    // SAFETY: `map` is a valid file mapping handle of at least `BLOCK_SIZE` bytes.
    let view = unsafe {
        MapViewOfFile(
            map,
            FILE_MAP_ALL_ACCESS,
            0,
            0,
            peerparty_protocol::frame_ring::BLOCK_SIZE,
        )
    }
    .Value as *mut u8;
    if view.is_null() {
        // SAFETY: Closing `map` on map failure.
        unsafe { CloseHandle(map) };
        return None;
    }
    // SAFETY: `wide(e)` is a NUL-terminated UTF-16 event name.
    let event = event.map_or(std::ptr::null_mut(), |e| unsafe {
        OpenEventW(EVENT_MODIFY_STATE, 0, wide(e).as_ptr())
    });
    // SYNCHRONIZE (0x0010_0000) | EVENT_MODIFY_STATE (0x2) so we can wait and drain.
    // SAFETY: `wide(e)` is a NUL-terminated UTF-16 event name.
    let pace = pace.map_or(std::ptr::null_mut(), |e| unsafe {
        OpenEventW(0x0010_0000 | EVENT_MODIFY_STATE, 0, wide(e).as_ptr())
    });
    let link = Link {
        map,
        view,
        event,
        pace,
        dir,
    };
    // SAFETY: `link.view` is a valid mapped view of `BLOCK_SIZE` bytes.
    let ok = unsafe { RingHeader::from_raw(link.view, peerparty_protocol::frame_ring::BLOCK_SIZE) }
        .is_some_and(|h| h.valid());
    ok.then_some(link)
}

/// Runs `f` on the ring block, if the session gave one.
pub(super) fn with_ring<T>(f: impl FnOnce(&RingHeader) -> T) -> Option<T> {
    let guard = crate::sys::lock(&STATE.link);
    let link = guard.link.as_ref()?;
    // SAFETY: `link.view` stays mapped for the duration of `guard`.
    let h = unsafe { RingHeader::from_raw(link.view, peerparty_protocol::frame_ring::BLOCK_SIZE) }?;
    Some(f(h))
}

/// Where pixel files go: the ring file's directory, as the session names it (None when
/// the ring is a named mapping).
pub fn pixel_dir() -> Option<String> {
    crate::sys::lock(&STATE.link).link.as_ref()?.dir.clone()
}

/// Whether compositor-locked frame pacing is active for this copy right now.
#[cfg(test)]
pub fn sync_active() -> bool {
    if !enabled() {
        return false;
    }
    let guard = crate::sys::lock(&STATE.link);
    let Some(link) = guard.link.as_ref() else {
        return false;
    };
    !link.pace.is_null()
        // SAFETY: `link.view` stays mapped for the duration of `guard`.
        && unsafe { RingHeader::from_raw(link.view, peerparty_protocol::frame_ring::BLOCK_SIZE) }
            .is_some_and(|h| h.sync_active())
}

/// Whether any form of frame pacing is active (compositor sync, hidden-pane throttle, or
/// an explicit split-screen FPS cap).
pub fn pace_active() -> bool {
    if !enabled() {
        return false;
    }
    let guard = crate::sys::lock(&STATE.link);
    let Some(link) = guard.link.as_ref() else {
        return false;
    };
    // SAFETY: `link.view` stays mapped for the duration of `guard`.
    unsafe { RingHeader::from_raw(link.view, peerparty_protocol::frame_ring::BLOCK_SIZE) }
        .is_some_and(|h| h.pace_active())
}

/// Whether either compositor-locked sync or any other frame pacing is active, checked
/// under a single `STATE.link` lock without cloning `Arc<Link>`.
pub fn pacing_wanted() -> bool {
    if !enabled() {
        return false;
    }
    let guard = crate::sys::lock(&STATE.link);
    let Some(link) = guard.link.as_ref() else {
        return false;
    };
    // SAFETY: `link.view` stays mapped for the duration of `guard`.
    unsafe { RingHeader::from_raw(link.view, peerparty_protocol::frame_ring::BLOCK_SIZE) }
        .is_some_and(|h| (!link.pace.is_null() && h.sync_active()) || h.pace_active())
}

/// Whether the Linux compositor currently has a zero-copy DMA-BUF surface actively
/// imported for this slot (so the Wine/Proton Vulkan hook can skip CPU pixel readback).
pub fn dmabuf_active() -> bool {
    if !enabled() {
        return false;
    }
    with_ring(|h| h.dmabuf_active()).unwrap_or(false)
}

/// Whether the Windows GPU compositor is currently presenting this copy's shared textures.
pub fn compositor_live() -> bool {
    if !enabled() || pixels() {
        return false;
    }
    with_ring(|h| (h.flags.load(Ordering::Acquire) & FLAG_COMPOSITOR_LIVE) != 0).unwrap_or(false)
}

/// The newest frame published (tests).
#[cfg(test)]
pub fn published() -> Option<peerparty_protocol::frame_ring::Published> {
    with_ring(|r| r.published()).flatten()
}
