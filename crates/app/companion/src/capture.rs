//! Decoupled Companion Screen frame tap for reading game frames off the active pane
//! assigned to the Companion virtual display.
//!
//! - On Windows, opens the copy's shared `ID3D11Texture2D` surfaces and GPU fences on a
//!   dedicated D3D11 device (never touching Monitor 0's compositor thread), waits on the
//!   content fence, copies into a reusable staging texture, signals the release fence, and
//!   returns a tightly packed BGRA8/RGBA8 frame (also supports `PixelFrames` directly).
//! - On Unix/Linux/SteamOS, reads directly from `PixelFrames` (with HDR->SDR tone mapping
//!   through `peerparty_gfx::tonemap::to_bgra`) and signals `RingHeader::stop_reading` /
//!   pace cleanly so the game copy never stalls.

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
    /// True when the companion output is the sole owner of this pane (not mirrored on Monitor 0),
    /// so it should consume `take()` and signal the release fence + pace event.
    pub owns_pane: bool,
}

/// Captured BGRA8/RGBA8 frame ready for hardware H.264/HEVC or dirty-tile JPEG encoding.
pub struct CapturedFrame {
    /// Tightly packed 4-bpp pixels (`width * height * 4`).
    pub pixels: Vec<u8>,
    /// Row stride in bytes (`width * 4`).
    pub stride: usize,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// True when bytes are `BGRA`, false when `RGBA`.
    pub is_bgra: bool,
}

/// Stateful per-thread frame reader caching GPU staging textures and scratch buffers.
pub struct FrameTap {
    last_seq: u32,
    last_generation: u32,
    scratch: Vec<u8>,
    #[cfg(windows)]
    d3d: Option<win_d3d::D3dCapture>,
}

impl Default for FrameTap {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameTap {
    /// Creates a fresh frame tap for the Companion encoder thread.
    pub fn new() -> Self {
        Self {
            last_seq: 0,
            last_generation: 0,
            scratch: Vec::new(),
            #[cfg(windows)]
            d3d: None,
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
    }

    /// Attempts to grab a newer frame from `source`. Returns `None` if no new frame has been
    /// published since the previous capture.
    pub fn grab(&mut self, source: &CompanionSource) -> Option<CapturedFrame> {
        let ring = source.ring.as_ref()?;
        let hdr = ring.header();
        if source.owns_pane {
            hdr.set_flag(FLAG_COMPOSITOR_LIVE, true);
            hdr.set_flag(FLAG_HIDDEN, false);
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
                return None;
            }
            self.last_seq = pub_frame.seq;
            if self.d3d.is_none() {
                self.d3d = win_d3d::D3dCapture::new();
            }
            let d3d = self.d3d.as_mut()?;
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
                }
                hdr.presented();
                ring.signal_pace();
            }
            res.map(|(w, h, is_bgra, _)| CapturedFrame {
                pixels: self.scratch.clone(),
                stride: w as usize * 4,
                width: w,
                height: h,
                is_bgra,
            })
        }

        #[cfg(unix)]
        {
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
    ) -> Option<CapturedFrame> {
        let hdr = ring.header();
        let pub_frame = if owns_pane {
            hdr.take(pf.generation)?
        } else {
            hdr.peek_published(pf.generation)?
        };
        if pub_frame.seq == self.last_seq {
            return None;
        }
        self.last_seq = pub_frame.seq;
        let w = pf.width as usize;
        let h = pf.height as usize;
        if w == 0 || h == 0 || !tonemap::supported(pf.format) {
            return None;
        }
        let needed = w * h * 4;
        if self.scratch.len() != needed {
            self.scratch.resize(needed, 0);
        }
        tonemap::to_bgra(
            pf.format,
            pf.color_space,
            pf.slot(pub_frame.slot),
            pf.stride as usize,
            w,
            h,
            &mut self.scratch,
        );
        if owns_pane {
            hdr.stop_reading();
            hdr.presented();
            ring.signal_pace();
        }
        Some(CapturedFrame {
            pixels: self.scratch.clone(),
            stride: w * 4,
            width: pf.width,
            height: pf.height,
            is_bgra: true,
        })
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
    use peerparty_gfx::gpu::{SharedSurface, system_proc_pub};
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
        pub(super) fn new() -> Option<Self> {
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
            let (mut dev_raw, mut ctx_raw, mut fl) = (0usize, 0usize, 0u32);
            // DriverType::Hardware = 1, Flags = BGRA_SUPPORT (0x20), SDK_VERSION = 7.
            // SAFETY: Out-pointers refer to initialized stack locals.
            let hr = unsafe {
                create(
                    0,
                    1,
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
            // SAFETY: Vtable slot 47 of `ID3D11DeviceContext` is `CopyResource`.
            unsafe {
                let vtbl = *(self.ctx.as_raw() as *const *const usize);
                let copy_fn: CopyFn = std::mem::transmute::<usize, CopyFn>(*vtbl.add(47));
                copy_fn(
                    self.ctx.as_raw(),
                    o.staging.as_raw(),
                    o.textures[slot].as_raw(),
                );
            }
            let rel_val = if signal_release {
                self.release_val = self.release_val.wrapping_add(1);
                self.ctx4.signal(&o.release, self.release_val);
                self.release_val
            } else {
                0
            };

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
            // SAFETY: Vtable slot 14 of `ID3D11DeviceContext` is `Map`, slot 15 is `Unmap`.
            let hr = unsafe {
                let vtbl = *(self.ctx.as_raw() as *const *const usize);
                let map_fn: MapFn = std::mem::transmute::<usize, MapFn>(*vtbl.add(14));
                map_fn(
                    self.ctx.as_raw(),
                    o.staging.as_raw(),
                    0,
                    1, // D3D11_MAP_READ
                    0,
                    &mut mapped,
                )
            };
            if hr < 0 || mapped.data.is_null() {
                return None;
            }
            let w = o.width as usize;
            let h = o.height as usize;
            let pitch = mapped.row_pitch as usize;
            let out_len = w * h * 4;
            if dst.len() != out_len {
                dst.resize(out_len, 0);
            }
            let src_len = pitch.saturating_mul(h);
            // SAFETY: `mapped.data` is valid for `pitch * h` bytes until `Unmap`.
            let src = unsafe { std::slice::from_raw_parts(mapped.data, src_len) };
            let ok = if peerparty_gfx::tonemap::supported(o.format) {
                peerparty_gfx::tonemap::to_bgra(o.format, o.color_space, src, pitch, w, h, dst);
                true
            } else {
                false
            };
            // SAFETY: Balances the successful `Map` call above.
            unsafe {
                let vtbl = *(self.ctx.as_raw() as *const *const usize);
                let unmap_fn: UnmapFn = std::mem::transmute::<usize, UnmapFn>(*vtbl.add(15));
                unmap_fn(self.ctx.as_raw(), o.staging.as_raw(), 0);
            }
            ok.then_some((o.width, o.height, true, rel_val))
        }
    }
}
