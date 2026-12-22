//! Headless D3D11 WARP (`D3D_DRIVER_TYPE_WARP`) runtime smoke tests for
//! `peerparty_hook_video`.
//!
//! Runs automatically on `windows-latest` CI runners (no physical GPU required),
//! verifying real D3D11 WARP device creation, `com::compile` HLSL shader compilation,
//! `D3d11Ring` shared NT texture/fence creation and cross-device handoff, and
//! `d3d11::Renderer` overlay compositing + staging readback with clean COM teardown.

use std::time::{Duration, Instant};

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
    Texture2dDesc,
};
use peerparty_protocol::frame_ring::SLOTS;

use super::capture::D3d11Ring;
use super::com::{self, D3d11ContextExt, D3d11Device1Ext, D3d11Device5Ext, ID3D11Device1};
use super::d3d11::{Renderer, read_pixels};
use super::overlay::Frame;

const D3D_DRIVER_TYPE_WARP: u32 = 5;
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const D3D11_SDK_VERSION: u32 = 7;
const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
const D3D11_BIND_RENDER_TARGET: u32 = 0x20;

struct WarpDevice {
    ctx: ComPtr<ID3D11DeviceContext>,
    dev: ComPtr<ID3D11Device>,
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
        // SAFETY: `D3D11CreateDevice` exported by `d3d11.dll` matches `D3D11CreateDeviceFn`.
        let create: D3D11CreateDeviceFn = unsafe {
            std::mem::transmute(com::proc(m, c"D3D11CreateDevice").expect("D3D11CreateDevice"))
        };
        let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        // SAFETY: All out-pointers are valid stack locals; WARP requires no adapter.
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
            // SAFETY: `D3D11CreateDevice` succeeded and returned owned COM pointers.
            ctx: unsafe { ComPtr::from_raw(ctx) }.expect("non-null ID3D11DeviceContext"),
            // SAFETY: `D3D11CreateDevice` succeeded and returned owned COM pointers.
            dev: unsafe { ComPtr::from_raw(dev) }.expect("non-null ID3D11Device"),
        }
    }

    fn create_bgra8_rt(&self, w: u32, h: u32) -> ComPtr<ID3D11Texture2D> {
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
        self.dev
            .create_texture_2d(&desc, None)
            .expect("CreateTexture2D failed")
    }

    fn create_rtv(&self, tex: &ComPtr<ID3D11Texture2D>) -> ComPtr<ID3D11RenderTargetView> {
        self.dev
            .create_render_target_view(tex)
            .expect("CreateRenderTargetView failed")
    }
}

impl Drop for WarpDevice {
    fn drop(&mut self) {
        self.ctx.clear_state();
        self.ctx.flush();
    }
}

#[test]
fn warp_d3d11_ring_shared_nt_handles_and_fence_signalling() {
    let warp = WarpDevice::new();
    let (w, h) = (64u32, 64u32);
    let mut ring = D3d11Ring::new(
        warp.dev.as_raw(),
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
    let rtv = warp.create_rtv(&ring.textures[slot]);
    // Clear slot texture to opaque magenta (R=1, G=0, B=1, A=1).
    warp.ctx
        .clear_render_target_view(&rtv, &[1.0f32, 0.0, 1.0, 1.0]);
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
        warp.dev.as_raw(),
        warp.ctx.as_raw(),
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

    let mut renderer = Renderer::new(warp.dev.as_raw()).expect("d3d11::Renderer::new on WARP");
    let rtv =
        // SAFETY: `renderer.rtv_for` returns an owned `ID3D11RenderTargetView` pointer or null.
        unsafe { ComPtr::<ID3D11RenderTargetView>::from_raw(renderer.rtv_for(target.as_raw())) }
            .expect("Renderer::rtv_for returned null");

    // Clear target to solid green (BGRA8 = 0xff00_ff00).
    warp.ctx
        .clear_render_target_view(&rtv, &[0.0f32, 1.0, 0.0, 1.0]);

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

    renderer.draw(rtv.as_raw(), w, h, &frame);
    renderer.flush();

    let out = read_pixels(warp.dev.as_raw(), warp.ctx.as_raw(), target.as_raw(), w, h);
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
    let _vs = producer
        .dev
        .create_vertex_shader(&vs_bc)
        .expect("CreateVertexShader");
    let _ps = producer
        .dev
        .create_pixel_shader(&ps_bc)
        .expect("CreatePixelShader");

    // Produce a frame into a D3d11Ring slot and hand it off via NT handle + fence to a
    // second independent WARP device.
    let (w, h) = (32u32, 32u32);
    let mut ring = D3d11Ring::new(
        producer.dev.as_raw(),
        w,
        h,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
    )
    .expect("D3d11Ring::new");
    let slot = 0;
    let rtv = producer.create_rtv(&ring.textures[slot]);
    // Clear to opaque yellow (R=1, G=1, B=0, A=1 -> BGRA8 0xffff_ff00).
    producer
        .ctx
        .clear_render_target_view(&rtv, &[1.0f32, 1.0, 0.0, 1.0]);
    ring.finish(slot);

    let dev1 = consumer
        .dev
        .query::<ID3D11Device1>()
        .expect("consumer ID3D11Device1");
    let shared_tex = dev1
        .open_shared_texture_2d(ring.handle(slot))
        .expect("OpenSharedResource1");

    let dev5 = consumer
        .dev
        .query::<ID3D11Device5>()
        .expect("consumer ID3D11Device5");
    let shared_fence = dev5
        .open_shared_fence(ring.content_handle())
        .expect("OpenSharedFence");

    let deadline = Instant::now() + Duration::from_secs(5);
    while shared_fence.completed_value() < 1 && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        shared_fence.completed_value() >= 1,
        "shared content fence did not reach 1 on consumer device"
    );

    let px = read_pixels(
        consumer.dev.as_raw(),
        consumer.ctx.as_raw(),
        shared_tex.as_raw(),
        w,
        h,
    );
    let sample = px[((h / 2) * w + (w / 2)) as usize];
    assert_eq!(
        sample, 0xffff_ff00,
        "expected opaque yellow BGRA8 on consumer, got {sample:#010x}"
    );
}
