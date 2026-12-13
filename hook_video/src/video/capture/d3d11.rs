//! Direct3D 11 shared-texture capture (`D3d11Ring`, `D3d11Capture`), staging readback
//! (`D3d11Readback`), and PeerParty's private D3D11 device helper for Vulkan/OpenGL.

use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::HANDLE;

use super::super::com::{
    Guid, IID_ID3D11DEVICE5, IID_ID3D11DEVICECONTEXT4, IID_ID3D11FENCE, IID_IDXGIFACTORY1,
    IID_IDXGIRESOURCE1, Mapped, Texture2dDesc, query, release, vcall,
};
use super::super::pixels::CpuFrames;
use super::ring::{has_free_slot, pick_ready, pick_ready_except, publish, report, retire};
use super::{Kind, epoch, next_generation, pixels, typed, typeless};
use crate::log;

/// D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.
const MISC_SHARED_NT: u32 = 0x2 | 0x800;
/// DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE.
const SHARED_READ_WRITE: u32 = 0x8000_0000 | 1;
pub(super) const GENERIC_ALL: u32 = 0x1000_0000;

/// Three shared textures and the two fences of one generation, on a Direct3D 11 device.
pub struct D3d11Ring {
    pub device: usize,
    pub ctx: usize,
    ctx4: usize,
    pub textures: [usize; SLOTS],
    content: usize,
    release_fence: usize,
    pub(super) handles: Vec<HANDLE>,
    pub generation: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    /// How the frames' values are encoded (`frame_ring::COLOR_SPACE_*`).
    pub color_space: u32,
    /// The content fence's last value signalled.
    value: u64,
}

unsafe impl Send for D3d11Ring {}

impl D3d11Ring {
    /// A set on `device` (AddRef'd here) for frames of `width x height` in `format`, with
    /// `bind` flags on the textures. None when the device can't share fences (before
    /// Windows 10 1703, or a driver without them): the copy stays on its window.
    pub fn new(
        device: usize,
        width: u32,
        height: u32,
        format: u32,
        bind: u32,
    ) -> Option<D3d11Ring> {
        let dev5 = query(device, &IID_ID3D11DEVICE5);
        if dev5 == 0 {
            log!(
                "video: this Direct3D 11 device can't share fences; the session shows the copy's window instead"
            );
            return None;
        }
        vcall!(device, 1, fn() -> u32);
        let mut ctx = 0usize;
        vcall!(device, 40, fn(*mut usize) -> (), &mut ctx);
        let ctx4 = query(ctx, &IID_ID3D11DEVICECONTEXT4);
        let mut r = D3d11Ring {
            device,
            ctx,
            ctx4,
            textures: [0; SLOTS],
            content: 0,
            release_fence: 0,
            handles: Vec::new(),
            generation: next_generation(),
            width,
            height,
            format,
            color_space: 0,
            value: 0,
        };
        let ok = r.ctx4 != 0 && r.make(dev5, bind);
        release(dev5);
        ok.then_some(r)
    }

    fn make(&mut self, dev5: usize, bind: u32) -> bool {
        let desc = Texture2dDesc {
            width: self.width,
            height: self.height,
            mip_levels: 1,
            array_size: 1,
            format: self.format,
            sample_count: 1,
            sample_quality: 0,
            usage: 0,
            bind_flags: bind,
            cpu_access: 0,
            misc: MISC_SHARED_NT,
        };
        for i in 0..SLOTS {
            let mut tex = 0usize;
            let hr = vcall!(
                self.device,
                5,
                fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                &desc,
                0,
                &mut tex
            );
            if hr < 0 || tex == 0 {
                log!(
                    "video: a shared {}x{} texture (format {}) couldn't be made ({hr:#x})",
                    self.width,
                    self.height,
                    self.format
                );
                return false;
            }
            self.textures[i] = tex;
            let res = query(tex, &IID_IDXGIRESOURCE1);
            if res == 0 {
                return false;
            }
            let mut h: HANDLE = std::ptr::null_mut();
            // IDXGIResource1::CreateSharedHandle is slot 13.
            let hr = vcall!(
                res,
                13,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                SHARED_READ_WRITE,
                0,
                &mut h
            );
            release(res);
            if hr < 0 || h.is_null() {
                log!("video: a shared texture's handle couldn't be made ({hr:#x})");
                return false;
            }
            self.handles.push(h);
        }
        for fence in [&mut self.content, &mut self.release_fence] {
            // ID3D11Device5::CreateFence is slot 68: initial value, D3D11_FENCE_FLAG_SHARED.
            let hr = vcall!(
                dev5,
                68,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                0x2,
                &IID_ID3D11FENCE,
                fence
            );
            if hr < 0 || *fence == 0 {
                log!("video: a shared fence couldn't be made ({hr:#x})");
                return false;
            }
            let mut h: HANDLE = std::ptr::null_mut();
            // ID3D11Fence::CreateSharedHandle is slot 7.
            if vcall!(
                *fence,
                7,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                GENERIC_ALL,
                0,
                &mut h
            ) < 0
                || h.is_null()
            {
                return false;
            }
            self.handles.push(h);
        }
        true
    }

    /// Slot `i`'s texture handle (for importing it into another API).
    pub fn handle(&self, i: usize) -> HANDLE {
        self.handles[i]
    }

    /// The shared content fence's NT handle (for importing it into another API such as Vulkan).
    pub fn content_handle(&self) -> HANDLE {
        self.handles[SLOTS]
    }

    /// The shared release fence's NT handle (for importing it into another API such as Vulkan).
    pub fn release_handle(&self) -> HANDLE {
        self.handles[SLOTS + 1]
    }

    /// Advances and returns the next monotonically increasing content fence value.
    pub fn next_content_value(&mut self) -> u64 {
        self.value += 1;
        self.value
    }

    /// Tells the session about this set.
    pub fn report(&self, api: &str) {
        let k = Kind {
            width: self.width,
            height: self.height,
            format: self.format,
            color_space: self.color_space,
        };
        report(
            self.generation,
            &self.handles[..SLOTS],
            self.handles[SLOTS],
            self.handles[SLOTS + 1],
            k,
            api,
        );
    }

    /// How far the session's GPU got through the textures (its release fence).
    pub fn released(&self) -> u64 {
        // ID3D11Fence::GetCompletedValue is slot 8.
        vcall!(self.release_fence, 8, fn() -> u64)
    }

    /// How far this copy's GPU got through its own shared-texture copies (content fence).
    pub fn content_done(&self) -> u64 {
        // ID3D11Fence::GetCompletedValue is slot 8.
        vcall!(self.content, 8, fn() -> u64)
    }

    /// Read-only check whether a slot is free without claiming it.
    pub fn has_free_slot(&self) -> bool {
        has_free_slot(self.generation, self.released(), self.content_done())
    }

    /// A slot to copy the next frame into, or None to skip this one.
    pub fn pick(&self) -> Option<usize> {
        pick_ready(self.generation, self.released(), self.content_done())
    }

    /// `pick`, never a slot `taken` names.
    pub fn pick_except(&self, taken: impl Fn(usize) -> bool) -> Option<usize> {
        pick_ready_except(self.generation, self.released(), self.content_done(), taken)
    }

    /// The copy into `slot` was queued on this device's context: signal the content fence
    /// after it, send it to the GPU, and publish the slot.
    pub fn finish(&mut self, slot: usize) {
        self.value += 1;
        // ID3D11DeviceContext4::Signal is slot 147; ID3D11DeviceContext::Flush is 111.
        vcall!(
            self.ctx4,
            147,
            fn(usize, u64) -> i32,
            self.content,
            self.value
        );
        vcall!(self.ctx, 111, fn() -> ());
        publish(self.generation, slot, self.value);
    }
}

impl Drop for D3d11Ring {
    fn drop(&mut self) {
        for t in self.textures {
            release(t);
        }
        release(self.content);
        release(self.release_fence);
        release(self.ctx4);
        release(self.ctx);
        release(self.device);
        retire(std::mem::take(&mut self.handles));
    }
}

/// A Direct3D 11 game's frames: copied (or resolved) on its own device and context.
#[derive(Default)]
pub struct D3d11Capture {
    pub(super) ring: Option<D3d11Ring>,
    /// The device, frames and session setup (`epoch`) the last ring was made for, also
    /// when it failed (so a failure isn't retried every frame).
    made_for: (usize, Kind, u64),
    /// Pixel mode's (`pixels`), and what the last one that couldn't be made was for.
    readback: Option<D3d11Readback>,
    readback_failed: Option<(usize, (u32, u32, u32, u32), u32, u64)>,
}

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
pub struct D3d11Readback {
    device: usize,
    ctx: usize,
    src: (u32, u32, u32, u32),
    kind: Kind,
    /// Per staging texture: it, and the order it was filled in (0: free).
    staging: [(usize, u64); 2],
    resolve: usize,
    next: u64,
    frames: CpuFrames,
}

unsafe impl Send for D3d11Readback {}

impl D3d11Readback {
    /// For back buffers like `src` on `device` (AddRef'd). None when it can't be read back.
    fn new(device: usize, src: &Texture2dDesc, color_space: u32) -> Option<D3d11Readback> {
        let format = pixel_twin(src.format);
        peerparty_protocol::frame_ring::bytes_per_pixel(format)?;
        vcall!(device, 1, fn() -> u32);
        let mut ctx = 0usize;
        vcall!(device, 40, fn(*mut usize) -> (), &mut ctx);
        let mut r = D3d11Readback {
            device,
            ctx,
            src: (src.width, src.height, src.format, src.sample_count),
            kind: Kind {
                width: src.width,
                height: src.height,
                format,
                color_space,
            },
            staging: [(0, 0); 2],
            resolve: 0,
            next: 0,
            frames: CpuFrames::new(None, "d3d11"),
        };
        // STAGING, CPU_ACCESS_READ, in the back buffer's own format.
        let staging = Texture2dDesc {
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
        for s in &mut r.staging {
            if vcall!(
                device,
                5,
                fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                &staging,
                0,
                &mut s.0
            ) < 0
            {
                return None;
            }
        }
        if src.sample_count > 1 {
            let plain = Texture2dDesc {
                usage: 0,
                cpu_access: 0,
                ..staging
            };
            if vcall!(
                device,
                5,
                fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                &plain,
                0,
                &mut r.resolve
            ) < 0
            {
                return None;
            }
        }
        Some(r)
    }

    fn capture(&mut self, backbuffer: usize) {
        // Hand over what's done, oldest first: D3D11_MAP_READ with DO_NOT_WAIT answers
        // DXGI_ERROR_WAS_STILL_DRAWING until then.
        let order = if self.staging[1].1 < self.staging[0].1 {
            [1, 0]
        } else {
            [0, 1]
        };
        let busy = order.map(|i| self.staging[i].1 != 0);
        for i in order
            .into_iter()
            .zip(busy)
            .filter_map(|(i, b)| b.then_some(i))
        {
            let mut m = Mapped {
                data: std::ptr::null_mut(),
                row_pitch: 0,
                depth_pitch: 0,
            };
            // ID3D11DeviceContext::Map (14), Unmap (15).
            if vcall!(
                self.ctx,
                14,
                fn(usize, u32, u32, u32, *mut Mapped) -> i32,
                self.staging[i].0,
                0,
                1,
                0x10_0000,
                &mut m
            ) < 0
            {
                break;
            }
            unsafe { self.frames.deliver(self.kind, m.data, m.row_pitch as usize) };
            vcall!(self.ctx, 15, fn(usize, u32) -> (), self.staging[i].0, 0);
            self.staging[i].1 = 0;
        }
        let Some(i) = (0..2).find(|&i| self.staging[i].1 == 0) else {
            return;
        };
        if !self.frames.wants(self.kind) {
            return;
        }
        let dst = self.staging[i].0;
        if self.resolve != 0 {
            let format = if typeless(self.src.2) == self.src.2 {
                typed(self.src.2)
            } else {
                self.src.2
            };
            vcall!(
                self.ctx,
                57,
                fn(usize, u32, usize, u32, u32) -> (),
                self.resolve,
                0,
                backbuffer,
                0,
                format
            );
            vcall!(self.ctx, 47, fn(usize, usize) -> (), dst, self.resolve);
        } else {
            vcall!(self.ctx, 47, fn(usize, usize) -> (), dst, backbuffer);
        }
        self.next += 1;
        self.staging[i].1 = self.next;
    }
}

impl Drop for D3d11Readback {
    fn drop(&mut self) {
        for (t, _) in self.staging {
            release(t);
        }
        release(self.resolve);
        release(self.ctx);
        release(self.device);
    }
}

impl D3d11Capture {
    /// Copies `backbuffer` (an ID3D11Texture2D of `device`, its values in `color_space`)
    /// into a free slot.
    pub fn capture(&mut self, device: usize, backbuffer: usize, color_space: u32) {
        if device == 0 || backbuffer == 0 {
            return;
        }
        let mut src: Texture2dDesc = unsafe { std::mem::zeroed() };
        // ID3D11Texture2D::GetDesc is slot 10.
        vcall!(backbuffer, 10, fn(*mut Texture2dDesc) -> (), &mut src);
        if src.width == 0 || src.height == 0 {
            return;
        }
        if pixels() {
            self.ring = None;
            let shape = (src.width, src.height, src.format, src.sample_count);
            let same = |r: &D3d11Readback| {
                r.device == device && r.src == shape && r.kind.color_space == color_space
            };
            let want = (device, shape, color_space, epoch());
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
            if let Some(r) = self.readback.as_mut() {
                r.capture(backbuffer);
            }
            return;
        }
        self.readback = None;
        let fmt = typeless(src.format);
        let want = (
            device,
            Kind {
                width: src.width,
                height: src.height,
                format: fmt,
                color_space,
            },
            epoch(),
        );
        if self.made_for != want {
            self.ring = None;
            self.made_for = want;
            self.ring = D3d11Ring::new(device, src.width, src.height, fmt, 0x08 | 0x20);
            if let Some(r) = &mut self.ring {
                r.color_space = color_space;
                r.report("d3d11");
            }
        }
        let Some(r) = self.ring.as_mut() else { return };
        let Some(slot) = r.pick() else { return };
        let dst = r.textures[slot];
        if src.sample_count > 1 {
            let resolve = if src.format == fmt {
                typed(fmt)
            } else {
                src.format
            };
            // ID3D11DeviceContext::ResolveSubresource is slot 57.
            vcall!(
                r.ctx,
                57,
                fn(usize, u32, usize, u32, u32) -> (),
                dst,
                0,
                backbuffer,
                0,
                resolve
            );
        } else {
            // ID3D11DeviceContext::CopyResource is slot 47.
            vcall!(r.ctx, 47, fn(usize, usize) -> (), dst, backbuffer);
        }
        r.finish(slot);
    }
}

// --- A device of PeerParty's own, for Vulkan and OpenGL games ---------------------------

#[repr(C)]
struct AdapterDesc {
    description: [u16; 128],
    vendor: u32,
    device: u32,
    subsys: u32,
    revision: u32,
    video_memory: usize,
    system_memory: usize,
    shared_memory: usize,
    luid_low: u32,
    luid_high: i32,
}

/// A Direct3D 11 device (and its immediate context) on the adapter with `luid` (the
/// default one when None or not found).
pub fn private_device(luid: Option<(u32, i32)>) -> Option<(usize, usize)> {
    let m = super::super::com::load("d3d11.dll");
    type Create = unsafe extern "system" fn(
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
    let create: Create =
        unsafe { std::mem::transmute(super::super::com::proc(m, c"D3D11CreateDevice")?) };
    let adapter = luid.and_then(adapter_by_luid).unwrap_or(0);
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    // D3D_DRIVER_TYPE_UNKNOWN with an adapter, HARDWARE without; BGRA_SUPPORT.
    let hr = unsafe {
        create(
            adapter,
            if adapter != 0 { 0 } else { 1 },
            0,
            0x20,
            std::ptr::null(),
            0,
            7,
            &mut dev,
            &mut fl,
            &mut ctx,
        )
    };
    release(adapter);
    if hr < 0 || dev == 0 {
        log!("video: no Direct3D 11 device for sharing frames ({hr:#x})");
        return None;
    }
    Some((dev, ctx))
}

fn adapter_by_luid((low, high): (u32, i32)) -> Option<usize> {
    let m = super::super::com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let create: CreateFactory =
        unsafe { std::mem::transmute(super::super::com::proc(m, c"CreateDXGIFactory1")?) };
    let mut factory = 0usize;
    if unsafe { create(&IID_IDXGIFACTORY1, &mut factory) } < 0 {
        return None;
    }
    let mut found = None;
    for i in 0..16u32 {
        let mut a = 0usize;
        // IDXGIFactory::EnumAdapters (7); IDXGIAdapter::GetDesc (8).
        if vcall!(factory, 7, fn(u32, *mut usize) -> i32, i, &mut a) < 0 {
            break;
        }
        let mut d: AdapterDesc = unsafe { std::mem::zeroed() };
        if vcall!(a, 8, fn(*mut AdapterDesc) -> i32, &mut d) >= 0
            && d.luid_low == low
            && d.luid_high == high
        {
            found = Some(a);
            break;
        }
        release(a);
    }
    release(factory);
    found
}
