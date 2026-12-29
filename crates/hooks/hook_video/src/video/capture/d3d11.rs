//! Direct3D 11 shared-texture capture (`D3d11Ring`, `D3d11Capture`), staging readback
//! (`D3d11Readback`), and PeerParty's private D3D11 device helper for Vulkan/OpenGL.

use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence,
    ID3D11Texture2D, IDXGIAdapter, IDXGIFactory1, IDXGIResource1, Texture2dDesc,
};
use peerparty_base::com::{ComIid, ComPtr, ComRef, Guid};
use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::HANDLE;

use super::super::pixels::CpuFrames;
use super::ring::{
    has_free_slot, pick_ready, pick_ready_except, publish, report_replacing, retire,
};
use super::state::{
    GENERIC_ALL, Kind, epoch, is_fence_device_removed, next_generation, pixels, typed, typeless,
};
use crate::log;

/// D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.
const MISC_SHARED_NT: u32 = 0x2 | 0x800;
/// DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE.
const SHARED_READ_WRITE: u32 = 0x8000_0000 | 1;

/// Retires partially created NT handles if `D3d11Ring::new` bails out mid-construction.
struct HandlesGuard(Vec<HANDLE>);

impl Drop for HandlesGuard {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            retire(std::mem::take(&mut self.0));
        }
    }
}

/// Snapshot of a `D3d11Ring`'s shared handles and metadata so callers can invoke
/// `report_replacing` after dropping their mutex guard.
pub(in crate::video) struct DeferredRingReport {
    replacing: Option<u32>,
    generation: u32,
    handles: Vec<HANDLE>,
    kind: Kind,
}

impl DeferredRingReport {
    pub(in crate::video) fn report(&self, api: &str) {
        report_replacing(
            self.replacing,
            self.generation,
            &self.handles[..SLOTS],
            self.handles[SLOTS],
            self.handles[SLOTS + 1],
            self.kind,
            api,
        );
    }
}

/// Three shared textures and the two fences of one generation, on a Direct3D 11 device.
///
/// Field declaration order ensures child resources and contexts are released before `device`.
pub struct D3d11Ring {
    pub textures: [ComPtr<ID3D11Texture2D>; SLOTS],
    content: ComPtr<ID3D11Fence>,
    release_fence: ComPtr<ID3D11Fence>,
    ctx4: ComPtr<ID3D11DeviceContext4>,
    pub ctx: ComPtr<ID3D11DeviceContext>,
    /// Keeps the device alive until all child textures, fences, and contexts drop.
    _device: ComPtr<ID3D11Device>,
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

// SAFETY: D3D11 textures, fences, devices, and contexts held here are moved under lock protection.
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
        // SAFETY: `device` is a live `ID3D11Device` pointer passed by the D3D11 hook caller.
        let dev_ref = unsafe { ComRef::<ID3D11Device>::from_raw(device) }?;
        let Some(dev5) = dev_ref.query::<ID3D11Device5>() else {
            log!(
                "video: this Direct3D 11 device can't share fences; the session shows the copy's window instead"
            );
            return None;
        };
        let device = dev_ref.to_owned_ptr();
        let ctx = device.immediate_context()?;
        let ctx4 = ctx.query::<ID3D11DeviceContext4>()?;

        let desc = Texture2dDesc {
            width,
            height,
            mip_levels: 1,
            array_size: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            usage: 0,
            bind_flags: bind,
            cpu_access: 0,
            misc: MISC_SHARED_NT,
        };
        let mut handles = HandlesGuard(Vec::with_capacity(SLOTS + 2));
        let mut textures_vec = Vec::with_capacity(SLOTS);
        for _ in 0..SLOTS {
            let tex = match device.create_texture_2d(&desc, None) {
                Ok(t) => t,
                Err(hr) => {
                    log!(
                        "video: a shared {width}x{height} texture (format {format}) couldn't be made ({hr:#x})"
                    );
                    return None;
                }
            };
            let res = tex.query::<IDXGIResource1>()?;
            let h = match res.create_shared_handle(SHARED_READ_WRITE) {
                Ok(h) => h,
                Err(hr) => {
                    log!("video: a shared texture's handle couldn't be made ({hr:#x})");
                    return None;
                }
            };
            handles.0.push(h);
            textures_vec.push(tex);
        }
        let textures: [ComPtr<ID3D11Texture2D>; SLOTS] = textures_vec.try_into().ok()?;

        // D3D11_FENCE_FLAG_SHARED = 0x2.
        let mut make_fence = || -> Option<ComPtr<ID3D11Fence>> {
            let fence = match dev5.create_fence(0, 0x2) {
                Ok(f) => f,
                Err(hr) => {
                    log!("video: a shared fence couldn't be made ({hr:#x})");
                    return None;
                }
            };
            let h = fence.create_shared_handle(GENERIC_ALL).ok()?;
            handles.0.push(h);
            Some(fence)
        };
        let content = make_fence()?;
        let release_fence = make_fence()?;

        Some(D3d11Ring {
            textures,
            content,
            release_fence,
            ctx4,
            ctx,
            _device: device,
            handles: std::mem::take(&mut handles.0),
            generation: next_generation(),
            width,
            height,
            format,
            color_space: 0,
            value: 0,
        })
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
        self.report_replacing(None, api);
    }

    pub(in crate::video) fn report_replacing(&self, replacing: Option<u32>, api: &str) {
        let k = Kind {
            width: self.width,
            height: self.height,
            format: self.format,
            color_space: self.color_space,
        };
        report_replacing(
            replacing,
            self.generation,
            &self.handles[..SLOTS],
            self.handles[SLOTS],
            self.handles[SLOTS + 1],
            k,
            api,
        );
    }

    /// Snapshots handles and metadata so callers can invoke `report_replacing` after
    /// dropping their mutex guard.
    pub(in crate::video) fn deferred_report(&self, replacing: Option<u32>) -> DeferredRingReport {
        DeferredRingReport {
            replacing,
            generation: self.generation,
            handles: self.handles.clone(),
            kind: Kind {
                width: self.width,
                height: self.height,
                format: self.format,
                color_space: self.color_space,
            },
        }
    }

    /// How far the session's GPU got through the textures (its release fence).
    pub fn released(&self) -> u64 {
        self.release_fence.completed_value()
    }

    /// How far this copy's GPU got through its own shared-texture copies (content fence).
    pub fn content_done(&self) -> u64 {
        self.content.completed_value()
    }

    /// Whether either shared fence reports device removal (`GetCompletedValue() == u64::MAX`).
    pub fn is_device_removed(&self) -> bool {
        is_fence_device_removed(self.released()) || is_fence_device_removed(self.content_done())
    }

    /// Read-only check whether a slot is free without claiming it.
    pub fn has_free_slot(&self) -> bool {
        let released = self.released();
        let content = self.content_done();
        if is_fence_device_removed(released) || is_fence_device_removed(content) {
            return false;
        }
        has_free_slot(self.generation, released, content)
    }

    /// A slot to copy the next frame into, or None to skip this one.
    pub fn pick(&self) -> Option<usize> {
        let released = self.released();
        let content = self.content_done();
        if is_fence_device_removed(released) || is_fence_device_removed(content) {
            return None;
        }
        pick_ready(self.generation, released, content)
    }

    /// `pick`, never a slot `taken` names.
    pub fn pick_except(&self, taken: impl Fn(usize) -> bool) -> Option<usize> {
        let released = self.released();
        let content = self.content_done();
        if is_fence_device_removed(released) || is_fence_device_removed(content) {
            return None;
        }
        pick_ready_except(self.generation, released, content, taken)
    }

    /// The copy into `slot` was queued on this device's context: signal the content fence
    /// after it, send it to the GPU, and publish the slot.
    pub fn finish(&mut self, slot: usize) {
        let next = self.value.wrapping_add(1);
        if self.ctx4.signal(&self.content, next) < 0 {
            return;
        }
        self.value = next;
        self.ctx.flush();
        publish(self.generation, slot, self.value);
    }
}

impl Drop for D3d11Ring {
    fn drop(&mut self) {
        retire(std::mem::take(&mut self.handles));
    }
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

    fn capture(&mut self, backbuffer: &ComPtr<ID3D11Texture2D>) {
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
            let Ok(m) = self.ctx.map(&self.staging[i].0, 0, 1, 0x10_0000) else {
                break;
            };
            // SAFETY: `m.data` is valid for `height * m.row_pitch` bytes while the staging texture is mapped.
            unsafe { self.frames.deliver(self.kind, m.data, m.row_pitch as usize) };
            self.ctx.unmap(&self.staging[i].0, 0);
            self.staging[i].1 = 0;
        }
        let Some(i) = (0..2).find(|&i| self.staging[i].1 == 0) else {
            return;
        };
        if !self.frames.wants(self.kind) {
            return;
        }
        let dst = &self.staging[i].0;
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
        self.staging[i].1 = self.next;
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
    pub fn capture(&mut self, device: usize, backbuffer: usize, color_space: u32) {
        if device == 0 {
            return;
        }
        // SAFETY: `backbuffer` is a live `ID3D11Texture2D` pointer borrowed for this call.
        let Some(backbuffer) = (unsafe { ComRef::<ID3D11Texture2D>::from_raw(backbuffer) }) else {
            return;
        };
        let src = backbuffer.desc();
        if src.width == 0 || src.height == 0 {
            return;
        }
        if pixels() {
            self.ring = None;
            let shape = (src.width, src.height, src.format, src.sample_count);
            let same = |r: &D3d11Readback| {
                r.device.as_raw() == device && r.src == shape && r.kind.color_space == color_space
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
                r.capture(&backbuffer);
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
            let prev_gen = self.generation();
            self.ring = None;
            self.made_for = want;
            self.ring = D3d11Ring::new(device, src.width, src.height, fmt, 0x08 | 0x20);
            if let Some(r) = &mut self.ring {
                r.color_space = color_space;
                r.report_replacing(prev_gen, "d3d11");
            }
        }
        let Some(r) = self.ring.as_mut() else { return };
        let released = r.released();
        let content = if is_fence_device_removed(released) {
            u64::MAX
        } else {
            r.content_done()
        };
        if is_fence_device_removed(released) || is_fence_device_removed(content) {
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
        let dst = &r.textures[slot];
        if src.sample_count > 1 {
            let resolve = if src.format == fmt {
                typed(fmt)
            } else {
                src.format
            };
            r.ctx.resolve_subresource(dst, 0, &backbuffer, 0, resolve);
        } else {
            r.ctx.copy_resource(dst, &backbuffer);
        }
        r.finish(slot);
    }
}

// --- A device of PeerParty's own, for Vulkan and OpenGL games ---------------------------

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
    // SAFETY: `D3D11CreateDevice` exported by `d3d11.dll` matches `Create`.
    let create: Create =
        unsafe { std::mem::transmute(super::super::com::proc(m, c"D3D11CreateDevice")?) };
    let adapter = luid.and_then(adapter_by_luid);
    let adapter_raw = adapter.as_ref().map_or(0, ComPtr::as_raw);
    let (mut dev, mut fl, mut ctx) = (0usize, 0u32, 0usize);
    // D3D_DRIVER_TYPE_UNKNOWN with an adapter, HARDWARE without; BGRA_SUPPORT.
    // SAFETY: All out-pointers are valid stack locals and `adapter_raw` is either valid or null.
    let mut hr = unsafe {
        create(
            adapter_raw,
            if adapter_raw != 0 { 0 } else { 1 },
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
    if (hr < 0 || dev == 0) && adapter_raw == 0 {
        // Headless/VM fallback: try D3D_DRIVER_TYPE_WARP (5) when no hardware adapter exists.
        dev = 0;
        ctx = 0;
        // SAFETY: All out-pointers are valid stack locals; WARP driver type 5 requires no adapter.
        hr = unsafe {
            create(
                0,
                5,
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
    }
    drop(adapter);
    if hr < 0 || dev == 0 {
        log!("video: no Direct3D 11 device for sharing frames ({hr:#x})");
        return None;
    }
    Some((dev, ctx))
}

fn adapter_by_luid((low, high): (u32, i32)) -> Option<ComPtr<IDXGIAdapter>> {
    let m = super::super::com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` exported by `dxgi.dll` matches `CreateFactory`.
    let create: CreateFactory =
        unsafe { std::mem::transmute(super::super::com::proc(m, c"CreateDXGIFactory1")?) };
    let mut factory_raw = 0usize;
    // SAFETY: `factory_raw` is a valid out-pointer for `CreateDXGIFactory1`.
    if unsafe { create(&IDXGIFactory1::IID, &mut factory_raw) } < 0 {
        return None;
    }
    // SAFETY: `CreateDXGIFactory1` returned an owned `IDXGIFactory1` pointer.
    let factory = unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }?;
    for i in 0..16u32 {
        let Some(a) = factory.enum_adapters(i) else {
            break;
        };
        if let Ok(d) = a.desc()
            && d.luid_low == low
            && d.luid_high == high
        {
            return Some(a);
        }
    }
    None
}
