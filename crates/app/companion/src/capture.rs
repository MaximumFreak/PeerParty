//! Decoupled Companion Screen frame tap for reading game frames off the active pane
//! assigned to the Companion virtual display.
//!
//! - On Windows, opens the copy's shared `ID3D11Texture2D` surfaces and GPU fences on a
//!   dedicated D3D11 device matching the surface's adapter LUID (never touching Monitor 0's
//!   compositor thread), waits on the content fence, copies into a reusable staging texture,
//!   signals the monotonic release fence initialized from `GetCompletedValue()`, and yields
//!   a borrowed BGRA8/RGBA8 slice (zero per-frame 8 MB allocation/clone).
//! - On Unix/Linux/SteamOS, reads directly from `PixelFrames` OR linear `DmabufReceiver`
//!   DMA-BUF fds (negotiating `DRM_FORMAT_MOD_LINEAR` when needed, syncing via
//!   `DMA_BUF_IOCTL_SYNC` + sync fd `poll`, and tone-mapping HDR->SDR via `tonemap::to_bgra`).
//! - Implements `Drop` cleanup (`release_active_ring`) so disconnecting a Companion client
//!   always clears `FLAG_COMPOSITOR_LIVE`, calls `stop_reading()`, and signals pace.

use std::sync::Arc;

use peerparty_gfx::ring::{PixelFrames, RingBlock};
use peerparty_gfx::tonemap;
use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN};

/// Platform-neutral frame source attached to the Companion Screen virtual display.
#[derive(Clone)]
pub struct CompanionSource {
    /// Copy index (`0..MAX_PANES`) currently assigned as the primary companion source.
    pub pane_index: usize,
    /// Shared frame ring header for pacing and slot publishing.
    pub ring: Option<Arc<RingBlock>>,
    /// Windows shared GPU textures / fences (or pixel frames).
    #[cfg(windows)]
    pub surface: Option<Arc<peerparty_gfx::gpu::SharedSurface>>,
    /// Unix CPU shared-memory pixel frames.
    #[cfg(unix)]
    pub pixels: Option<Arc<PixelFrames>>,
    /// Unix zero-copy Vulkan DMA-BUF receiver (Proton DXVK/VKD3D / native Vulkan games).
    #[cfg(unix)]
    pub dmabuf: Option<Arc<peerparty_gfx::dmabuf::DmabufReceiver>>,
    /// True when the companion output is the sole owner of this pane (not mirrored on Monitor 0),
    /// so it should consume `take()` and signal the release fence + pace event.
    pub owns_pane: bool,
}

/// Borrowed BGRA8/RGBA8 frame backed by [`FrameTap`]'s reusable scratch buffer (zero clone).
pub struct CapturedFrameRef<'a> {
    /// Tightly packed 4-bpp pixels (`width * height * 4`).
    pub pixels: &'a [u8],
    /// Row stride in bytes (`width * 4`).
    pub stride: usize,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// True when bytes are `BGRA`, false when `RGBA`.
    pub is_bgra: bool,
}

#[cfg(unix)]
struct CachedDmaBufMap {
    ptr: *mut libc::c_void,
    map_len: usize,
    raw_fd: std::os::fd::RawFd,
    /// Keeps the backing DMA-BUF `OwnedFd` alive for the full lifetime of `ptr` even if
    /// `DmabufReceiver` swaps its active surface set between frames.
    _surface: Arc<peerparty_gfx::dmabuf::DmabufSurfaceSet>,
}

// SAFETY: `CachedDmaBufMap` only exposes read-only `MAP_SHARED` memory mapped from an owned
// DMA-BUF fd kept alive by `_surface`, and `FrameTap` lives on a single capture/encode thread.
#[cfg(unix)]
unsafe impl Send for CachedDmaBufMap {}

#[cfg(unix)]
impl Drop for CachedDmaBufMap {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned by a successful `libc::mmap` with length
        // `self.map_len`, and `_surface` kept the backing DMA-BUF fd open until now.
        unsafe {
            libc::munmap(self.ptr, self.map_len);
        }
    }
}

#[cfg(unix)]
struct DmaBufMapCache {
    surface_epoch: u64,
    slots: Vec<Option<CachedDmaBufMap>>,
}

#[cfg(unix)]
impl DmaBufMapCache {
    fn new() -> Self {
        Self {
            surface_epoch: 0,
            slots: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.surface_epoch = 0;
        self.slots.clear();
    }

    fn get_or_map(
        &mut self,
        set: &Arc<peerparty_gfx::dmabuf::DmabufSurfaceSet>,
        slot: usize,
        raw_fd: std::os::fd::RawFd,
        map_len: usize,
    ) -> Option<*mut libc::c_void> {
        if self.surface_epoch != set.surface_epoch {
            self.surface_epoch = set.surface_epoch;
            self.slots.clear();
        }
        if self.slots.len() <= slot {
            self.slots.resize_with(slot + 1, || None);
        }
        let entry = self.slots.get_mut(slot)?;
        if let Some(existing) = entry.as_ref() {
            if existing.raw_fd == raw_fd && existing.map_len == map_len {
                return Some(existing.ptr);
            }
            *entry = None;
        }
        #[cfg(target_os = "linux")]
        if let Some(fd_size) = dmabuf_fd_size(raw_fd)
            && fd_size < map_len
        {
            return None;
        }
        // SAFETY: `raw_fd` is a valid owned DMA-BUF fd kept alive inside `_surface` for the
        // lifetime of `CachedDmaBufMap`; `map_len` bytes are mapped read-only and unmapped on Drop.
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                raw_fd,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return None;
        }
        *entry = Some(CachedDmaBufMap {
            ptr: mapped,
            map_len,
            raw_fd,
            _surface: Arc::clone(set),
        });
        Some(mapped)
    }
}

/// Stateful per-thread frame reader caching GPU staging textures and scratch buffers.
pub struct FrameTap {
    last_seq: u32,
    last_generation: u32,
    scratch: Vec<u8>,
    active_ring: Option<Arc<RingBlock>>,
    active_owns: bool,
    #[cfg(windows)]
    d3d: Option<win_d3d::D3dCapture>,
    #[cfg(unix)]
    active_dmabuf: Option<(Arc<peerparty_gfx::dmabuf::DmabufReceiver>, u64)>,
    #[cfg(unix)]
    dmabuf_rejected_epoch: u64,
    #[cfg(unix)]
    dmabuf_maps: DmaBufMapCache,
}

impl Default for FrameTap {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for FrameTap {
    fn drop(&mut self) {
        self.release_active_ring();
    }
}

impl FrameTap {
    /// Creates a fresh frame tap for the Companion encoder thread.
    pub fn new() -> Self {
        Self {
            last_seq: 0,
            last_generation: 0,
            scratch: Vec::new(),
            active_ring: None,
            active_owns: false,
            #[cfg(windows)]
            d3d: None,
            #[cfg(unix)]
            active_dmabuf: None,
            #[cfg(unix)]
            dmabuf_rejected_epoch: 0,
            #[cfg(unix)]
            dmabuf_maps: DmaBufMapCache::new(),
        }
    }

    /// Releases `FLAG_COMPOSITOR_LIVE`, clears any latched ring read, wakes the game's
    /// pace event, and drops any Linux DMA-BUF import reference.
    pub fn release_active_ring(&mut self) {
        if let Some(ring) = self.active_ring.take()
            && self.active_owns
        {
            let hdr = ring.header();
            hdr.set_flag(FLAG_COMPOSITOR_LIVE, false);
            hdr.stop_reading();
            ring.signal_pace();
        }
        self.active_owns = false;
        #[cfg(unix)]
        {
            self.dmabuf_maps.clear();
            if let Some((dmabuf, peer_id)) = self.active_dmabuf.take() {
                dmabuf.release_import(peer_id);
            }
        }
    }

    /// Resets cached GPU resources and frame counters (e.g. when the pane source changes).
    pub fn reset(&mut self) {
        self.last_seq = 0;
        self.last_generation = 0;
        #[cfg(windows)]
        if let Some(d) = self.d3d.as_mut() {
            d.drop_surface();
        }
        #[cfg(unix)]
        {
            self.dmabuf_rejected_epoch = 0;
            self.dmabuf_maps.clear();
        }
    }

    /// Attempts to grab a newer frame from `source` into the internal scratch buffer without
    /// cloning the 4-bpp framebuffer. Returns `None` if no newer frame is ready.
    pub fn grab_ref(&mut self, source: &CompanionSource) -> Option<CapturedFrameRef<'_>> {
        let ring = source.ring.as_ref()?;
        let hdr = ring.header();
        if source.owns_pane {
            let switched = self
                .active_ring
                .as_ref()
                .is_none_or(|prev| !Arc::ptr_eq(prev, ring))
                || !self.active_owns;
            if switched {
                self.release_active_ring();
                self.active_ring = Some(Arc::clone(ring));
                self.active_owns = true;
                hdr.set_flag(FLAG_COMPOSITOR_LIVE, true);
                hdr.set_flag(FLAG_HIDDEN, false);
            }
        } else if self.active_owns {
            self.release_active_ring();
        }

        #[cfg(windows)]
        {
            let surf = source.surface.as_ref()?;
            if surf.generation != self.last_generation {
                self.last_generation = surf.generation;
                self.last_seq = 0;
                if let Some(d) = self.d3d.as_mut() {
                    d.drop_surface();
                }
            }
            if let Some(pf) = surf.pixel_frames() {
                return self.grab_pixel_frames(ring, pf, source.owns_pane);
            }
            let pub_frame = if source.owns_pane {
                hdr.take(surf.generation)?
            } else {
                hdr.peek_published(surf.generation)?
            };
            if pub_frame.seq == self.last_seq {
                if source.owns_pane {
                    hdr.stop_reading();
                }
                return None;
            }
            self.last_seq = pub_frame.seq;

            let target_luid = peerparty_gfx::gpu::shared_surface_luid(surf);
            if self.d3d.as_ref().is_none_or(|d| d.luid != target_luid) {
                self.d3d = win_d3d::D3dCapture::new_for_luid(target_luid);
            }
            let Some(d3d) = self.d3d.as_mut() else {
                if source.owns_pane {
                    hdr.stop_reading();
                    ring.signal_pace();
                }
                return None;
            };
            let res = d3d.capture_slot(
                surf,
                pub_frame.slot,
                pub_frame.ready,
                source.owns_pane,
                &mut self.scratch,
            );
            if source.owns_pane {
                if let Some((_, _, _, rel_val)) = res {
                    hdr.release(surf.generation, pub_frame.slot, rel_val);
                    hdr.presented();
                } else {
                    hdr.stop_reading();
                }
                ring.signal_pace();
            }
            let (w, h, is_bgra, _) = res?;
            let stride = w as usize * 4;
            let needed = stride.checked_mul(h as usize)?;
            Some(CapturedFrameRef {
                pixels: self.scratch.get(..needed)?,
                stride,
                width: w,
                height: h,
                is_bgra,
            })
        }

        #[cfg(unix)]
        {
            if let Some(dmabuf) = source.dmabuf.as_ref()
                && dmabuf.surface().is_some()
                && let Some((width, height, is_bgra)) =
                    self.grab_dmabuf(ring, dmabuf, source.owns_pane)
            {
                let stride = width as usize * 4;
                let needed = stride.checked_mul(height as usize)?;
                return Some(CapturedFrameRef {
                    pixels: self.scratch.get(..needed)?,
                    stride,
                    width,
                    height,
                    is_bgra,
                });
            }
            let pf = source.pixels.as_ref()?;
            if pf.generation != self.last_generation {
                self.last_generation = pf.generation;
                self.last_seq = 0;
            }
            self.grab_pixel_frames(ring, pf, source.owns_pane)
        }

        #[cfg(not(any(windows, unix)))]
        {
            let _ = hdr;
            None
        }
    }

    fn grab_pixel_frames(
        &mut self,
        ring: &RingBlock,
        pf: &PixelFrames,
        owns_pane: bool,
    ) -> Option<CapturedFrameRef<'_>> {
        let hdr = ring.header();
        let pub_frame = if owns_pane {
            hdr.take(pf.generation)?
        } else {
            hdr.peek_published(pf.generation)?
        };
        if pub_frame.seq == self.last_seq {
            if owns_pane {
                hdr.stop_reading();
            }
            return None;
        }
        self.last_seq = pub_frame.seq;
        let w = pf.width as usize;
        let h = pf.height as usize;
        if w == 0 || h == 0 || !tonemap::supported(pf.format) {
            if owns_pane {
                hdr.stop_reading();
                ring.signal_pace();
            }
            return None;
        }
        let Some(needed) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
            if owns_pane {
                hdr.stop_reading();
                ring.signal_pace();
            }
            return None;
        };
        if self.scratch.len() < needed {
            self.scratch.resize(needed, 0);
        }
        let Some(dst) = self.scratch.get_mut(..needed) else {
            if owns_pane {
                hdr.stop_reading();
                ring.signal_pace();
            }
            return None;
        };
        let src = pf.slot(pub_frame.slot);
        let is_bgra =
            if is_sdr_4bpp(pf.format) && copy_rows_4bpp(src, pf.stride as usize, w, h, dst) {
                is_bgra_4bpp(pf.format)
            } else {
                tonemap::to_bgra(
                    pf.format,
                    pf.color_space,
                    src,
                    pf.stride as usize,
                    w,
                    h,
                    dst,
                );
                true
            };
        if owns_pane {
            hdr.stop_reading();
            hdr.presented();
            ring.signal_pace();
        }
        Some(CapturedFrameRef {
            pixels: dst,
            stride: w * 4,
            width: pf.width,
            height: pf.height,
            is_bgra,
        })
    }

    #[cfg(unix)]
    fn grab_dmabuf(
        &mut self,
        ring: &Arc<RingBlock>,
        dmabuf: &Arc<peerparty_gfx::dmabuf::DmabufReceiver>,
        owns_pane: bool,
    ) -> Option<(u32, u32, bool)> {
        use std::os::fd::AsRawFd;

        if !owns_pane {
            return None;
        }
        let set = dmabuf.surface()?;
        let s = &set.surface;
        let w = s.width as usize;
        let h = s.height as usize;
        if w == 0 || h == 0 || !tonemap::supported(s.dxgi_format) {
            return None;
        }
        // Only linear DMA-BUF buffers (`DRM_FORMAT_MOD_LINEAR == 0`) can be CPU-mapped
        // cleanly. If tiled and we own the pane, ask the Vulkan capture layer for linear.
        if s.drm_modifier != 0 {
            if self.dmabuf_rejected_epoch != set.surface_epoch {
                self.dmabuf_rejected_epoch = set.surface_epoch;
                dmabuf.send_surface_reject_for_peer(set.peer_id, s.generation, true);
            }
            return None;
        }

        // Bind `RingBlock` so `acquire_import` sets `FLAG_DMABUF_ACTIVE` and sends `PaceRing`
        // even when no physical LinuxWindow currently hosts this pane.
        let need_import = self
            .active_dmabuf
            .as_ref()
            .is_none_or(|(prev, pid)| !Arc::ptr_eq(prev, dmabuf) || *pid != set.peer_id);
        if need_import {
            if let Some((prev, pid)) = self.active_dmabuf.take() {
                prev.release_import(pid);
            }
            dmabuf.bind_ring(Some(Arc::clone(ring)));
            dmabuf.acquire_import(set.peer_id);
            self.active_dmabuf = Some((Arc::clone(dmabuf), set.peer_id));
        }

        let (frame, sync_fd) = dmabuf.take_frame_for_epoch(set.surface_epoch)?;
        if let Some(sfd) = sync_fd {
            let mut pfd = libc::pollfd {
                fd: sfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            const DMABUF_SYNC_TIMEOUT_MS: libc::c_int = 8;
            let rc = loop {
                // SAFETY: `pfd` points to a single valid `pollfd` struct.
                let rc = unsafe { libc::poll(&mut pfd, 1, DMABUF_SYNC_TIMEOUT_MS) };
                if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break rc;
            };
            if rc <= 0 || (pfd.revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
                dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
                return None;
            }
        }

        let slot = usize::from(frame.slot);
        let Some(fd) = set.fds.get(slot) else {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        };
        let plane = s.planes[0];
        let stride = plane.stride as usize;
        let offset = plane.offset as usize;
        let Some(src_len) = stride.checked_mul(h) else {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        };
        let Some(map_len) = offset.checked_add(src_len) else {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        };
        let Some(bpp) = peerparty_protocol::frame_ring::bytes_per_pixel(s.dxgi_format)
            .and_then(|b| usize::try_from(b).ok())
        else {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        };
        let Some(min_stride) = w.checked_mul(bpp) else {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        };
        if map_len == 0 || stride < min_stride {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        }

        let raw_fd = fd.as_raw_fd();
        let Some(needed) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        };
        let Some(mapped) = self.dmabuf_maps.get_or_map(&set, slot, raw_fd, map_len) else {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        };
        if self.scratch.len() < needed {
            self.scratch.resize(needed, 0);
        }
        let Some(dst) = self.scratch.get_mut(..needed) else {
            dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
            return None;
        };
        #[cfg(target_os = "linux")]
        dmabuf_sync(raw_fd, true);
        // SAFETY: `mapped` is valid for `map_len` bytes for the lifetime of `self.dmabuf_maps`
        // (not mutated while `src` is live), and `offset + src_len == map_len`.
        let src = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>().add(offset), src_len) };
        let is_bgra = if s.y_flip {
            tonemap::to_bgra_y_flip(s.dxgi_format, s.color_space, src, stride, w, h, dst);
            true
        } else if is_sdr_4bpp(s.dxgi_format) && copy_rows_4bpp(src, stride, w, h, dst) {
            is_bgra_4bpp(s.dxgi_format)
        } else {
            tonemap::to_bgra(s.dxgi_format, s.color_space, src, stride, w, h, dst);
            true
        };
        #[cfg(target_os = "linux")]
        dmabuf_sync(raw_fd, false);

        dmabuf.send_release_for_peer(set.peer_id, frame.generation, frame.slot);
        ring.header().presented();
        ring.signal_pace();
        Some((s.width, s.height, is_bgra))
    }
}

fn is_sdr_4bpp(format: u32) -> bool {
    matches!(format, 87 | 91 | 88 | 93 | 28 | 29)
}

fn is_bgra_4bpp(format: u32) -> bool {
    matches!(format, 87 | 91 | 88 | 93)
}

/// Copies `h` rows of `w * 4` bytes from `src` (row pitch `stride`) tightly into `dst`,
/// skipping per-pixel alpha-forcing/channel-swapping for 8-bit SDR formats.
fn copy_rows_4bpp(src: &[u8], stride: usize, w: usize, h: usize, dst: &mut [u8]) -> bool {
    let Some(row_bytes) = w.checked_mul(4) else {
        return false;
    };
    let Some(needed) = row_bytes.checked_mul(h) else {
        return false;
    };
    if stride < row_bytes || dst.len() < needed {
        return false;
    }
    if stride == row_bytes {
        let (Some(src_slice), Some(dst_slice)) = (src.get(..needed), dst.get_mut(..needed)) else {
            return false;
        };
        dst_slice.copy_from_slice(src_slice);
        return true;
    }
    for y in 0..h {
        let (Some(src_off), Some(dst_off)) = (y.checked_mul(stride), y.checked_mul(row_bytes))
        else {
            return false;
        };
        let (Some(src_row), Some(dst_row)) = (
            src.get(src_off..src_off + row_bytes),
            dst.get_mut(dst_off..dst_off + row_bytes),
        ) else {
            return false;
        };
        dst_row.copy_from_slice(src_row);
    }
    true
}

#[cfg(target_os = "linux")]
fn dmabuf_fd_size(fd: std::os::fd::RawFd) -> Option<usize> {
    // Standard Linux DMA-BUF size query: `lseek(fd, 0, SEEK_END)`.
    // SAFETY: `fd` is a valid open descriptor; `lseek` does not dereference pointers.
    let end = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
    if end >= 0 {
        return usize::try_from(end).ok();
    }
    // Fallback to `fstat` if `lseek` is unsupported on this descriptor.
    // SAFETY: `libc::stat` is plain-old-data and initialized by `fstat` on success.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is valid and `st` is a valid writable pointer.
    let rc = unsafe { libc::fstat(fd, &mut st) };
    if rc == 0 && st.st_size >= 0 {
        return usize::try_from(st.st_size).ok();
    }
    None
}

#[cfg(target_os = "linux")]
fn dmabuf_sync(fd: std::os::fd::RawFd, start: bool) {
    #[repr(C)]
    struct DmaBufSync {
        flags: u64,
    }
    // _IOW('b', 0, struct dma_buf_sync) = 0x40086200 on Linux x86_64/aarch64.
    const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
    const DMA_BUF_SYNC_READ: u64 = 1 << 0;
    const DMA_BUF_SYNC_END: u64 = 1 << 2;
    let mut arg = DmaBufSync {
        flags: if start {
            DMA_BUF_SYNC_READ
        } else {
            DMA_BUF_SYNC_READ | DMA_BUF_SYNC_END
        },
    };
    // SAFETY: `fd` is a valid DMA-BUF descriptor and `arg` matches Linux `struct dma_buf_sync`.
    unsafe {
        let _ = libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as _, &mut arg);
    }
}

#[cfg(windows)]
mod win_d3d {
    use std::ptr;

    use peerparty_base::com::ComPtr;
    use peerparty_base::com::d3d11::{
        ID3D11Device, ID3D11Device1, ID3D11Device5, ID3D11Device5Ext, ID3D11DeviceContext,
        ID3D11DeviceContext4, ID3D11Fence, ID3D11Texture2D, Texture2dDesc,
    };
    use peerparty_base::com::dxgi::{IDXGIFactory4, Luid};
    use peerparty_gfx::gpu::{SharedSurface, dxgi_factory_pub, system_proc_pub};
    use peerparty_protocol::frame_ring::SLOTS;

    struct OpenedSurface {
        generation: u32,
        textures: [ComPtr<ID3D11Texture2D>; SLOTS],
        content: ComPtr<ID3D11Fence>,
        release: ComPtr<ID3D11Fence>,
        staging: ComPtr<ID3D11Texture2D>,
        width: u32,
        height: u32,
        format: u32,
        color_space: u32,
    }

    pub(super) struct D3dCapture {
        pub(super) luid: Option<Luid>,
        dev: ComPtr<ID3D11Device>,
        dev1: ComPtr<ID3D11Device1>,
        dev5: ComPtr<ID3D11Device5>,
        ctx: ComPtr<ID3D11DeviceContext>,
        ctx4: ComPtr<ID3D11DeviceContext4>,
        opened: Option<OpenedSurface>,
        release_val: u64,
    }

    // SAFETY: `D3dCapture` lives exclusively on the single Companion capture/encode thread.
    unsafe impl Send for D3dCapture {}

    impl D3dCapture {
        pub(super) fn new_for_luid(luid: Option<Luid>) -> Option<Self> {
            type CreateFn = unsafe extern "system" fn(
                usize,
                u32,
                usize,
                u32,
                *const u32,
                u32,
                u32,
                *mut usize,
                *mut u32,
                *mut usize,
            ) -> i32;
            let sym = system_proc_pub("d3d11.dll", c"D3D11CreateDevice")?;
            // SAFETY: `D3D11CreateDevice` from System32 matches `CreateFn`.
            let create: CreateFn = unsafe { std::mem::transmute::<usize, CreateFn>(sym) };

            let adapter = luid.and_then(|id| {
                let f = dxgi_factory_pub()?;
                let f4 = f.query::<IDXGIFactory4>()?;
                f4.enum_adapter_by_luid(id)
            });
            let (adapter_raw, driver_type) = match adapter.as_ref() {
                Some(a) => (a.as_raw(), 0u32), // D3D_DRIVER_TYPE_UNKNOWN when adapter != NULL
                None => (0usize, 1u32),        // D3D_DRIVER_TYPE_HARDWARE
            };

            let (mut dev_raw, mut ctx_raw, mut fl) = (0usize, 0usize, 0u32);
            // Flags = BGRA_SUPPORT (0x20), SDK_VERSION = 7.
            // SAFETY: `adapter_raw` is valid (or null with driver_type=1) and out-ptrs are stack locals.
            let hr = unsafe {
                create(
                    adapter_raw,
                    driver_type,
                    0,
                    0x20,
                    ptr::null(),
                    0,
                    7,
                    &mut dev_raw,
                    &mut fl,
                    &mut ctx_raw,
                )
            };
            if hr < 0 || dev_raw == 0 || ctx_raw == 0 {
                return None;
            }
            // SAFETY: `D3D11CreateDevice` succeeded and transferred owning COM refs.
            let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) }?;
            // SAFETY: `D3D11CreateDevice` succeeded and transferred owning COM refs.
            let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) }?;
            let dev1 = dev.query::<ID3D11Device1>()?;
            let dev5 = dev.query::<ID3D11Device5>()?;
            let ctx4 = ctx.query::<ID3D11DeviceContext4>()?;
            Some(Self {
                luid,
                dev,
                dev1,
                dev5,
                ctx,
                ctx4,
                opened: None,
                release_val: 0,
            })
        }

        pub(super) fn drop_surface(&mut self) {
            self.opened = None;
        }

        fn ensure_opened(&mut self, surf: &SharedSurface) -> Option<&OpenedSurface> {
            let need = self
                .opened
                .as_ref()
                .is_none_or(|o| o.generation != surf.generation);
            if need {
                self.opened = None;
                let handles = surf.texture_handles();
                let mut texs: Vec<ComPtr<ID3D11Texture2D>> = Vec::with_capacity(SLOTS);
                for &h in handles {
                    if h.is_null() {
                        return None;
                    }
                    texs.push(self.dev1.open_shared_resource1(h).ok()?);
                }
                let textures: [ComPtr<ID3D11Texture2D>; SLOTS] = texs.try_into().ok()?;
                let (c_h, r_h) = surf.fence_handles();
                if c_h.is_null() || r_h.is_null() {
                    return None;
                }
                let content = self.dev5.open_shared_fence(c_h).ok()?;
                let release = self.dev5.open_shared_fence(r_h).ok()?;
                // Seed monotonic release counter from the fence's current completed value so
                // moving a pane off Monitor 0 never signals a stale/lower value.
                let completed = release.completed_value();
                if completed != u64::MAX {
                    self.release_val = self.release_val.max(completed);
                }
                let (w, h) = surf.size;
                if w == 0 || h == 0 {
                    return None;
                }
                let desc = Texture2dDesc {
                    width: w,
                    height: h,
                    mip_levels: 1,
                    array_size: 1,
                    format: surf.format,
                    sample_count: 1,
                    sample_quality: 0,
                    usage: 3, // D3D11_USAGE_STAGING
                    bind_flags: 0,
                    cpu_access: 0x20000, // D3D11_CPU_ACCESS_READ
                    misc: 0,
                };
                let staging = self.dev.create_texture_2d(&desc, None).ok()?;
                self.opened = Some(OpenedSurface {
                    generation: surf.generation,
                    textures,
                    content,
                    release,
                    staging,
                    width: w,
                    height: h,
                    format: surf.format,
                    color_space: surf.color_space,
                });
            }
            self.opened.as_ref()
        }

        pub(super) fn capture_slot(
            &mut self,
            surf: &SharedSurface,
            slot: usize,
            ready: u64,
            signal_release: bool,
            dst: &mut Vec<u8>,
        ) -> Option<(u32, u32, bool, u64)> {
            self.ensure_opened(surf)?;
            let o = self.opened.as_ref()?;
            if slot >= SLOTS {
                return None;
            }
            if ready > 0 {
                self.ctx4.wait(&o.content, ready);
            }
            // ID3D11DeviceContext::CopyResource = slot 47.
            type CopyFn = unsafe extern "system" fn(usize, usize, usize);
            let src_tex = o.textures.get(slot)?;
            // SAFETY: Vtable slot 47 of `ID3D11DeviceContext` is `CopyResource`.
            unsafe {
                let vtbl = *(self.ctx.as_raw() as *const *const usize);
                let copy_fn: CopyFn = std::mem::transmute::<usize, CopyFn>(*vtbl.add(47));
                copy_fn(self.ctx.as_raw(), o.staging.as_raw(), src_tex.as_raw());
            }
            // Map staging texture (ID3D11DeviceContext::Map = slot 14, Unmap = slot 15).
            #[repr(C)]
            struct MappedSubresource {
                data: *const u8,
                row_pitch: u32,
                depth_pitch: u32,
            }
            type MapFn = unsafe extern "system" fn(
                usize,
                usize,
                u32,
                u32,
                u32,
                *mut MappedSubresource,
            ) -> i32;
            type UnmapFn = unsafe extern "system" fn(usize, usize, u32);
            let mut mapped = MappedSubresource {
                data: ptr::null(),
                row_pitch: 0,
                depth_pitch: 0,
            };
            // D3D11_MAP_READ = 1
            // SAFETY: Slot 14 of `ID3D11DeviceContext` is `Map`.
            let hr = unsafe {
                let vtbl = *(self.ctx.as_raw() as *const *const usize);
                let map_fn: MapFn = std::mem::transmute::<usize, MapFn>(*vtbl.add(14));
                map_fn(self.ctx.as_raw(), o.staging.as_raw(), 0, 1, 0, &mut mapped)
            };
            if hr < 0 || mapped.data.is_null() {
                return None;
            }
            struct UnmapGuard {
                ctx: usize,
                staging: usize,
            }
            impl Drop for UnmapGuard {
                fn drop(&mut self) {
                    // SAFETY: Slot 15 of `ID3D11DeviceContext` is `Unmap`. `ctx` and `staging`
                    // remain valid for the duration of this guard after `Map` succeeded.
                    unsafe {
                        let vtbl = *(self.ctx as *const *const usize);
                        let unmap_fn: UnmapFn =
                            std::mem::transmute::<usize, UnmapFn>(*vtbl.add(15));
                        unmap_fn(self.ctx, self.staging, 0);
                    }
                }
            }
            let _unmap = UnmapGuard {
                ctx: self.ctx.as_raw(),
                staging: o.staging.as_raw(),
            };
            let w = o.width as usize;
            let h = o.height as usize;
            let pitch = mapped.row_pitch as usize;
            let src_len = pitch.checked_mul(h)?;
            let needed = w.checked_mul(h)?.checked_mul(4)?;
            let row_bytes = w.checked_mul(4)?;
            if dst.len() < needed {
                dst.resize(needed, 0);
            }
            let dst_slice = dst.get_mut(..needed)?;
            let is_bgra =
                if peerparty_gfx::tonemap::supported(o.format) && !super::is_sdr_4bpp(o.format) {
                    // SAFETY: `mapped.data` is valid for `pitch * h` bytes while mapped.
                    let src = unsafe { std::slice::from_raw_parts(mapped.data, src_len) };
                    peerparty_gfx::tonemap::to_bgra(
                        o.format,
                        o.color_space,
                        src,
                        pitch,
                        w,
                        h,
                        dst_slice,
                    );
                    true
                } else {
                    if peerparty_protocol::frame_ring::bytes_per_pixel(o.format) != Some(4)
                        || pitch < row_bytes
                    {
                        return None;
                    }
                    if pitch == row_bytes {
                        // SAFETY: `mapped.data` is valid for `pitch * h == needed` bytes while mapped.
                        let src = unsafe { std::slice::from_raw_parts(mapped.data, needed) };
                        dst_slice.copy_from_slice(src);
                    } else {
                        for y in 0..h {
                            let src_off = y.checked_mul(pitch)?;
                            let dst_off = y.checked_mul(row_bytes)?;
                            // SAFETY: `src_off + row_bytes <= src_len` since `pitch >= row_bytes`.
                            let row = unsafe {
                                std::slice::from_raw_parts(mapped.data.add(src_off), row_bytes)
                            };
                            let dst_row = dst_slice.get_mut(dst_off..dst_off + row_bytes)?;
                            dst_row.copy_from_slice(row);
                        }
                    }
                    super::is_bgra_4bpp(o.format)
                };
            drop(_unmap);
            // Signal the release fence only after all validation checks and copy/tonemap
            // succeed so returning `None` never desynchronizes `hdr.release(...)` from
            // `hdr.stop_reading()`.
            let rel_val = if signal_release {
                // `ensure_opened` seeds `release_val` from `completed_value()` on open and
                // generation switch; skip the redundant per-frame COM read once seeded.
                if self.release_val == 0 {
                    let completed = o.release.completed_value();
                    if completed != u64::MAX {
                        self.release_val = completed;
                    }
                }
                self.release_val = self.release_val.wrapping_add(1);
                self.ctx4.signal(&o.release, self.release_val);
                self.release_val
            } else {
                0
            };
            Some((o.width, o.height, is_bgra, rel_val))
        }
    }
}
