//! Headless D3D11 WARP (`D3D_DRIVER_TYPE_WARP`) runtime smoke tests for
//! `peerparty_hook_video`.
//!
//! Runs automatically on `windows-latest` CI runners (no physical GPU required),
//! verifying real D3D11 WARP device creation, `com::compile` HLSL shader compilation,
//! `D3d11Ring` shared NT texture/fence creation and cross-device handoff, and
//! `d3d11::Renderer` overlay compositing + staging readback with clean COM teardown.

use std::time::{Duration, Instant};

use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::HANDLE;

use super::capture::D3d11Ring;
use super::com::{
    self, Guid, IID_ID3D11DEVICE1, IID_ID3D11DEVICE5, IID_ID3D11FENCE, IID_ID3D11TEXTURE2D,
    Texture2dDesc, query, release, vcall,
};
use super::d3d11::{Renderer, read_pixels};
use super::overlay::Frame;

const D3D_DRIVER_TYPE_WARP: u32 = 5;
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const D3D11_SDK_VERSION: u32 = 7;
const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
const D3D11_BIND_RENDER_TARGET: u32 = 0x20;

/// RAII guard that releases a raw COM interface pointer via `com::release`.
struct ComGuard(usize);

impl ComGuard {
    fn raw(&self) -> usize {
        self.0
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        release(self.0);
        self.0 = 0;
    }
}

struct WarpDevice {
    ctx: ComGuard,
    dev: ComGuard,
}

impl WarpDevice {
    fn new() -> Self {
        let m = com::load("d3d11.dll");
        type D3D11CreateDeviceFn = unsafe extern "system" fn(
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
        let create: D3D11CreateDeviceFn = unsafe {
            std::mem::transmute(com::proc(m, c"D3D11CreateDevice").expect("D3D11CreateDevice"))
        };
        let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        let hr = unsafe {
            create(
                0,
                D3D_DRIVER_TYPE_WARP,
                0,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                std::ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &mut dev,
                &mut fl,
                &mut ctx,
            )
        };
        assert!(
            hr >= 0 && dev != 0 && ctx != 0,
            "WARP D3D11CreateDevice failed: {hr:#x}"
        );
        Self {
            ctx: ComGuard(ctx),
            dev: ComGuard(dev),
        }
    }

    fn create_bgra8_rt(&self, w: u32, h: u32) -> ComGuard {
        let desc = Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            usage: 0,
            bind_flags: D3D11_BIND_RENDER_TARGET,
            cpu_access: 0,
            misc: 0,
        };
        let mut tex = 0usize;
        let hr = vcall!(
            self.dev.raw(),
            5,
            fn(*const Texture2dDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut tex
        );
        assert!(hr >= 0 && tex != 0, "CreateTexture2D failed: {hr:#x}");
        ComGuard(tex)
    }

    fn create_rtv(&self, tex: usize) -> ComGuard {
        let mut rtv = 0usize;
        let hr = vcall!(
            self.dev.raw(),
            9,
            fn(usize, usize, *mut usize) -> i32,
            tex,
            0,
            &mut rtv
        );
        assert!(
            hr >= 0 && rtv != 0,
            "CreateRenderTargetView failed: {hr:#x}"
        );
        ComGuard(rtv)
    }
}

impl Drop for WarpDevice {
    fn drop(&mut self) {
        if self.ctx.raw() != 0 {
            vcall!(self.ctx.raw(), 110, fn() -> ()); // ClearState
            vcall!(self.ctx.raw(), 111, fn() -> ()); // Flush
        }
    }
}

#[test]
fn warp_d3d11_ring_shared_nt_handles_and_fence_signalling() {
    let warp = WarpDevice::new();
    let (w, h) = (64u32, 64u32);
    let mut ring = D3d11Ring::new(
        warp.dev.raw(),
        w,
        h,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
    )
    .expect("D3d11Ring::new on WARP");

    assert_ne!(ring.generation, 0, "ring generation must be non-zero");
    for i in 0..SLOTS {
        assert!(
            !ring.handle(i).is_null(),
            "slot {i} NT handle must be non-null"
        );
        assert_ne!(
            ring.textures[i].as_raw(),
            0,
            "slot {i} texture must be non-zero"
        );
    }
    assert!(
        !ring.content_handle().is_null(),
        "content fence handle must be non-null"
    );
    assert!(
        !ring.release_handle().is_null(),
        "release fence handle must be non-null"
    );
    let slot = 0;
    let rtv = warp.create_rtv(ring.textures[slot].as_raw());
    // Clear slot texture to opaque magenta (R=1, G=0, B=1, A=1).
    vcall!(
        warp.ctx.raw(),
        50,
        fn(usize, *const f32) -> (),
        rtv.raw(),
        [1.0f32, 0.0, 1.0, 1.0].as_ptr()
    );
    ring.finish(slot);

    let deadline = Instant::now() + Duration::from_secs(5);
    while ring.content_done() < 1 && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        ring.content_done() >= 1,
        "content fence did not advance on WARP"
    );

    let px = read_pixels(
        warp.dev.raw(),
        warp.ctx.raw(),
        ring.textures[slot].as_raw(),
        w,
        h,
    );
    let center = px[((h / 2) * w + (w / 2)) as usize];
    assert_eq!(
        center, 0xffff_00ff,
        "expected opaque magenta BGRA8, got {center:#010x}"
    );
}

#[test]
fn warp_d3d11_overlay_renderer_end_to_end_and_readback() {
    let warp = WarpDevice::new();
    let (w, h) = (32u32, 32u32);
    let target = warp.create_bgra8_rt(w, h);

    let mut renderer = Renderer::new(warp.dev.raw()).expect("d3d11::Renderer::new on WARP");
    let rtv = ComGuard(renderer.rtv_for(target.raw()));
    assert_ne!(rtv.raw(), 0, "Renderer::rtv_for returned null");

    // Clear target to solid green (BGRA8 = 0xff00_ff00).
    vcall!(
        warp.ctx.raw(),
        50,
        fn(usize, *const f32) -> (),
        rtv.raw(),
        [0.0f32, 1.0, 0.0, 1.0].as_ptr()
    );

    // Build an overlay frame: top half opaque cyan (0xff00_ffff), bottom half transparent.
    let mut overlay_px = vec![0u32; (w * h) as usize];
    for y in 0..(h / 2) as usize {
        for x in 0..w as usize {
            overlay_px[y * w as usize + x] = 0xff00_ffff;
        }
    }
    let frame = Frame {
        seq: 2,
        w,
        h,
        px: overlay_px.as_ptr(),
        header: None,
    };

    renderer.draw(rtv.raw(), w, h, &frame);
    renderer.flush();

    let out = read_pixels(warp.dev.raw(), warp.ctx.raw(), target.raw(), w, h);
    let top = out[(4 * w + 16) as usize];
    let bottom = out[((h - 4) * w + 16) as usize];
    assert_eq!(
        top, 0xff00_ffff,
        "top half should be overlaid cyan, got {top:#010x}"
    );
    assert_eq!(
        bottom, 0xff00_ff00,
        "bottom half should remain green, got {bottom:#010x}"
    );
}

#[test]
fn warp_d3d11_hlsl_compile_and_cross_device_ring_interop() {
    const HLSL: &str = r#"
        float4 vs(uint id : SV_VertexID) : SV_Position {
            return float4(0.0, 0.0, 0.0, 1.0);
        }
        float4 ps() : SV_Target {
            return float4(1.0, 0.5, 0.0, 1.0);
        }
    "#;

    let producer = WarpDevice::new();
    let consumer = WarpDevice::new();

    // Verify com::compile + shader creation on producer WARP device.
    let vs_bc = com::compile(HLSL, c"vs", c"vs_4_0").expect("com::compile vs");
    let ps_bc = com::compile(HLSL, c"ps", c"ps_4_0").expect("com::compile ps");
    let (mut vs, mut ps) = (0usize, 0usize);
    assert!(
        vcall!(
            producer.dev.raw(),
            12,
            fn(*const u8, usize, usize, *mut usize) -> i32,
            vs_bc.as_ptr(),
            vs_bc.len(),
            0,
            &mut vs
        ) >= 0
            && vs != 0
    );
    let _vs = ComGuard(vs);
    assert!(
        vcall!(
            producer.dev.raw(),
            15,
            fn(*const u8, usize, usize, *mut usize) -> i32,
            ps_bc.as_ptr(),
            ps_bc.len(),
            0,
            &mut ps
        ) >= 0
            && ps != 0
    );
    let _ps = ComGuard(ps);

    // Produce a frame into a D3d11Ring slot and hand it off via NT handle + fence to a
    // second independent WARP device.
    let (w, h) = (32u32, 32u32);
    let mut ring = D3d11Ring::new(
        producer.dev.raw(),
        w,
        h,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
    )
    .expect("D3d11Ring::new");
    let slot = 0;
    let rtv = producer.create_rtv(ring.textures[slot].as_raw());
    // Clear to opaque yellow (R=1, G=1, B=0, A=1 -> BGRA8 0xffff_ff00).
    vcall!(
        producer.ctx.raw(),
        50,
        fn(usize, *const f32) -> (),
        rtv.raw(),
        [1.0f32, 1.0, 0.0, 1.0].as_ptr()
    );
    ring.finish(slot);

    let dev1 = ComGuard(query(consumer.dev.raw(), &IID_ID3D11DEVICE1));
    assert_ne!(dev1.raw(), 0, "consumer ID3D11Device1");
    let mut shared_tex = 0usize;
    let hr = vcall!(
        dev1.raw(),
        48,
        fn(HANDLE, *const Guid, *mut usize) -> i32,
        ring.handle(slot),
        &IID_ID3D11TEXTURE2D,
        &mut shared_tex
    );
    assert!(
        hr >= 0 && shared_tex != 0,
        "OpenSharedResource1 failed: {hr:#x}"
    );
    let shared_tex = ComGuard(shared_tex);

    let dev5 = ComGuard(query(consumer.dev.raw(), &IID_ID3D11DEVICE5));
    assert_ne!(dev5.raw(), 0, "consumer ID3D11Device5");
    let mut shared_fence = 0usize;
    let hr = vcall!(
        dev5.raw(),
        67,
        fn(HANDLE, *const Guid, *mut usize) -> i32,
        ring.content_handle(),
        &IID_ID3D11FENCE,
        &mut shared_fence
    );
    assert!(
        hr >= 0 && shared_fence != 0,
        "OpenSharedFence failed: {hr:#x}"
    );
    let shared_fence = ComGuard(shared_fence);

    let deadline = Instant::now() + Duration::from_secs(5);
    while vcall!(shared_fence.raw(), 8, fn() -> u64) < 1 && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        vcall!(shared_fence.raw(), 8, fn() -> u64) >= 1,
        "shared content fence did not reach 1 on consumer device"
    );

    let px = read_pixels(
        consumer.dev.raw(),
        consumer.ctx.raw(),
        shared_tex.raw(),
        w,
        h,
    );
    let sample = px[((h / 2) * w + (w / 2)) as usize];
    assert_eq!(
        sample, 0xffff_ff00,
        "expected opaque yellow BGRA8 on consumer, got {sample:#010x}"
    );
}
