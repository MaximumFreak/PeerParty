//! Direct3D 11 frame capture (`D3d11Capture`) and staging readback (`D3d11Readback`).

use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, Texture2dDesc,
};
use peerparty_base::com::{ComPtr, ComRef};

use super::super::pixels::CpuFrames;
use super::d3d11_ring::D3d11Ring;
use super::ring::pick_ready;
use super::state::{Kind, epoch, is_fence_device_removed, pixels, typed, typeless};
use crate::log;

const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;

fn is_device_removed_hr(hr: i32) -> bool {
    matches!(hr, DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET)
}

type ReadbackFailedKey = (usize, (u32, u32, u32, u32), u32, u64);

/// A Direct3D 11 game's frames: copied (or resolved) on its own device and context.
#[derive(Default)]
pub struct D3d11Capture {
    pub(super) ring: Option<D3d11Ring>,
    /// The device, frames and session setup (`epoch`) the last ring was made for, also
    /// when it failed (so a failure isn't retried every frame).
    made_for: (usize, Kind, u64),
    /// Pixel mode's (`pixels`), and what the last one that couldn't be made was for.
    readback: Option<D3d11Readback>,
    readback_failed: Option<ReadbackFailedKey>,
}

// SAFETY: `D3d11Capture` only holds `Send` resources synchronized behind a mutex.
unsafe impl Send for D3d11Capture {}

/// A back buffer format's twin for its pixels: typed (a typeless buffer's bytes are its
/// UNORM ones), and sRGB views hold the same bytes as their UNORM twins.
fn pixel_twin(format: u32) -> u32 {
    match typed(format) {
        29 => 28,
        91 => 87,
        93 => 88,
        f => f,
    }
}

/// Pixel mode for Direct3D 11: two staging textures the back buffer is copied (or
/// resolved, through a texture of its own) into, mapped without waiting once the GPU is
/// done, their rows handed to `CpuFrames`. A frame is skipped while both are in flight.
///
/// Field declaration order ensures textures and context are released before `device`.
pub struct D3d11Readback {
    /// Per staging texture: it, and the order it was filled in (0: free).
    staging: [(ComPtr<ID3D11Texture2D>, u64); 2],
    resolve: Option<ComPtr<ID3D11Texture2D>>,
    ctx: ComPtr<ID3D11DeviceContext>,
    device: ComPtr<ID3D11Device>,
    src: (u32, u32, u32, u32),
    kind: Kind,
    next: u64,
    frames: CpuFrames,
}

// SAFETY: `D3d11Readback` only holds `Send` D3D11 objects synchronized behind a mutex.
unsafe impl Send for D3d11Readback {}

impl D3d11Readback {
    /// For back buffers like `src` on `device` (AddRef'd). None when it can't be read back.
    fn new(device: usize, src: &Texture2dDesc, color_space: u32) -> Option<D3d11Readback> {
        let format = pixel_twin(src.format);
        peerparty_protocol::frame_ring::bytes_per_pixel(format)?;
        // SAFETY: `device` is a live `ID3D11Device` pointer; `from_borrowed` AddRefs it.
        let device = unsafe { ComPtr::<ID3D11Device>::from_borrowed(device) }?;
        let ctx = device.immediate_context()?;
        // STAGING, CPU_ACCESS_READ, in the back buffer's own format.
        let staging_desc = Texture2dDesc {
            width: src.width,
            height: src.height,
            mip_levels: 1,
            array_size: 1,
            format: src.format,
            sample_count: 1,
            sample_quality: 0,
            usage: 3,
            bind_flags: 0,
            cpu_access: 0x20000,
            misc: 0,
        };
        let staging0 = device.create_texture_2d(&staging_desc, None).ok()?;
        let staging1 = device.create_texture_2d(&staging_desc, None).ok()?;
        let resolve = if src.sample_count > 1 {
            let plain = Texture2dDesc {
                usage: 0,
                cpu_access: 0,
                ..staging_desc
            };
            Some(device.create_texture_2d(&plain, None).ok()?)
        } else {
            None
        };
        Some(D3d11Readback {
            staging: [(staging0, 0), (staging1, 0)],
            resolve,
            ctx,
            device,
            src: (src.width, src.height, src.format, src.sample_count),
            kind: Kind {
                width: src.width,
                height: src.height,
                format,
                color_space,
            },
            next: 0,
            frames: CpuFrames::new(None, "d3d11"),
        })
    }

    /// Returns `false` when `Map` reports device removed/reset so the caller drops and resets
    /// this readback state.
    fn capture(&mut self, backbuffer: &ComPtr<ID3D11Texture2D>) -> bool {
        // Hand over what's done, oldest first: D3D11_MAP_READ with DO_NOT_WAIT answers
        // DXGI_ERROR_WAS_STILL_DRAWING until then.
        let order = if self.staging[1].1 < self.staging[0].1 {
            [1, 0]
        } else {
            [0, 1]
        };
        for i in order {
            let Some(slot) = self.staging.get_mut(i) else {
                continue;
            };
            if slot.1 == 0 {
                continue;
            }
            let m = match self.ctx.map(&slot.0, 0, 1, 0x10_0000) {
                Ok(m) => m,
                Err(hr) => {
                    if is_device_removed_hr(hr) {
                        log!(
                            "video: Direct3D 11 readback Map returned {hr:#x} (device removed/reset); resetting readback"
                        );
                        return false;
                    }
                    break;
                }
            };
            // SAFETY: `m.data` is valid for `height * m.row_pitch` bytes while the staging texture is mapped.
            unsafe { self.frames.deliver(self.kind, m.data, m.row_pitch as usize) };
            self.ctx.unmap(&slot.0, 0);
            slot.1 = 0;
        }
        let Some(slot) = self.staging.iter_mut().find(|s| s.1 == 0) else {
            return true;
        };
        if !self.frames.wants(self.kind) {
            return true;
        }
        let dst = &slot.0;
        if let Some(resolve) = self.resolve.as_ref() {
            let format = if typeless(self.src.2) == self.src.2 {
                typed(self.src.2)
            } else {
                self.src.2
            };
            self.ctx
                .resolve_subresource(resolve, 0, backbuffer, 0, format);
            self.ctx.copy_resource(dst, resolve);
        } else {
            self.ctx.copy_resource(dst, backbuffer);
        }
        self.next += 1;
        slot.1 = self.next;
        true
    }
}

impl D3d11Capture {
    /// Active generation of this capture's ring or pixel readback, if any.
    pub(in crate::video) fn generation(&self) -> Option<u32> {
        self.ring
            .as_ref()
            .map(|r| r.generation)
            .or_else(|| self.readback.as_ref().and_then(|r| r.frames.generation()))
    }

    /// Copies `backbuffer` (an ID3D11Texture2D of `device`, its values in `color_space`)
    /// into a free slot.
    #[cfg(test)]
    pub fn capture(&mut self, device: usize, backbuffer: usize, color_space: u32) {
        self.capture_with_hint(device, backbuffer, color_space, None);
    }

    /// Like [`Self::capture`], optionally accepting `(width, height, format, sample_count)` from
    /// `DXGI_SWAP_CHAIN_DESC` so steady-state GPU captures can skip `backbuffer.desc()`.
    pub fn capture_with_hint(
        &mut self,
        device: usize,
        backbuffer: usize,
        color_space: u32,
        hint: Option<(u32, u32, u32, u32)>,
    ) {
        if device == 0 {
            return;
        }
        // SAFETY: `backbuffer` is a live `ID3D11Texture2D` pointer borrowed for this call.
        let Some(backbuffer) = (unsafe { ComRef::<ID3D11Texture2D>::from_raw(backbuffer) }) else {
            return;
        };
        let cur_epoch = epoch();
        let is_pixels = pixels();
        let (width, height, raw_format, sample_count, full_desc) =
            if !is_pixels && let Some((w, h, fmt, sc)) = hint {
                (w, h, fmt, sc, None)
            } else {
                let desc = backbuffer.desc();
                (
                    desc.width,
                    desc.height,
                    desc.format,
                    desc.sample_count,
                    Some(desc),
                )
            };
        if width == 0 || height == 0 {
            return;
        }
        if is_pixels {
            self.ring = None;
            let src = match full_desc {
                Some(d) => d,
                None => backbuffer.desc(),
            };
            let shape = (src.width, src.height, src.format, src.sample_count);
            let same = |r: &D3d11Readback| {
                r.device.as_raw() == device && r.src == shape && r.kind.color_space == color_space
            };
            let want = (device, shape, color_space, cur_epoch);
            if !self.readback.as_ref().is_some_and(same) && self.readback_failed != Some(want) {
                self.readback = D3d11Readback::new(device, &src, color_space);
                if self.readback.is_none() {
                    log!(
                        "video: this Direct3D 11 game's frames (format {}) can't be read back; not tried again until they change",
                        src.format
                    );
                    self.readback_failed = Some(want);
                }
            }
            if let Some(r) = self.readback.as_mut()
                && !r.capture(&backbuffer)
            {
                self.readback = None;
                self.readback_failed = None;
            }
            return;
        }
        self.readback = None;
        let fmt = typeless(raw_format);
        let want = (
            device,
            Kind {
                width,
                height,
                format: fmt,
                color_space,
            },
            cur_epoch,
        );
        if self.made_for != want {
            let prev_gen = self.generation();
            self.ring = None;
            self.made_for = want;
            self.ring = D3d11Ring::new(device, width, height, fmt, 0x08 | 0x20);
            if let Some(r) = &mut self.ring {
                r.color_space = color_space;
                r.report_replacing(prev_gen, "d3d11");
            }
        }
        let Some(r) = self.ring.as_mut() else { return };
        let released = r.released();
        let removed = is_fence_device_removed(released);
        let content = if removed {
            u64::MAX
        } else if r.has_submitted() {
            r.content_done()
        } else {
            0
        };
        if removed || is_fence_device_removed(content) {
            log!(
                "video: Direct3D 11 fence reported device removed (u64::MAX); tearing down capture ring"
            );
            self.ring = None;
            self.made_for = (
                0,
                Kind {
                    width: 0,
                    height: 0,
                    format: 0,
                    color_space: 0,
                },
                0,
            );
            return;
        }
        let Some(slot) = pick_ready(r.generation, released, content) else {
            return;
        };
        let Some(dst) = r.textures.get(slot) else {
            return;
        };
        if sample_count > 1 {
            let resolve = if raw_format == fmt {
                typed(fmt)
            } else {
                raw_format
            };
            r.ctx.resolve_subresource(dst, 0, &backbuffer, 0, resolve);
        } else {
            r.ctx.copy_resource(dst, &backbuffer);
        }
        r.finish(slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_detects_device_removed_hresults() {
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_REMOVED));
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_RESET));
        assert!(!is_device_removed_hr(0));
        // DXGI_ERROR_WAS_STILL_DRAWING
        assert!(!is_device_removed_hr(0x887A_000Au32 as i32));
    }
}
