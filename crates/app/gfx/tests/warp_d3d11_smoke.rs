//! Headless D3D11 WARP (`D3D_DRIVER_TYPE_WARP`) runtime smoke tests for
//! `peerparty_gfx`.
//!
//! Runs automatically on `windows-latest` CI runners (no physical GPU required),
//! exercising real D3D11 COM/vtable calls, `d3dcompiler_47.dll` HLSL compilation,
//! pipeline/state creation, `D3d11Egui` rendering (cache miss, `layer_rev` cache hit,
//! multi-namespace layering, scissor clipping, and slot eviction), and staging texture
//! pixel readback.

#![cfg(windows)]
#![expect(clippy::expect_used, reason = "integration test harness")]

use std::ffi::{CStr, c_void};

use peerparty_gfx::gpu::system_proc_pub;
use peerparty_gfx::gpu_egui::{D3d11Egui, EguiLayer, EguiTextureCache};

const D3D_DRIVER_TYPE_WARP: u32 = 5;
const D3D11_SDK_VERSION: u32 = 7;
const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
const D3D11_USAGE_STAGING: u32 = 3;
const D3D11_CPU_ACCESS_READ: u32 = 0x20000;
const D3D11_MAP_READ: u32 = 1;
const D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP: u32 = 5;

macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)* $(,)?) => {{
        let obj = $obj as usize;
        // SAFETY: `$obj` is a live COM interface pointer whose first word points to its vtable.
        let vt = unsafe { *(obj as *const *const usize) };
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = {
            // SAFETY: `$slot` is the documented COM vtable index matching the given extern "system" signature.
            unsafe { std::mem::transmute(*vt.add($slot)) }
        };
        // SAFETY: Caller supplies valid arguments for the COM method on the live object.
        unsafe { f(obj $(, $arg)*) }
    }};
}

/// RAII wrapper that releases a raw COM interface pointer via `IUnknown::Release` (slot 2).
struct ComObj(usize);

impl ComObj {
    fn raw(&self) -> usize {
        self.0
    }
}

impl Drop for ComObj {
    fn drop(&mut self) {
        if self.0 != 0 {
            vcall!(self.0, 2, fn() -> u32);
            self.0 = 0;
        }
    }
}

#[repr(C)]
struct Texture2dDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access: u32,
    misc: u32,
}

#[repr(C)]
struct MappedSubresource {
    data: *mut u8,
    row_pitch: u32,
    depth_pitch: u32,
}

struct WarpDevice {
    ctx: ComObj,
    dev: ComObj,
}

impl WarpDevice {
    fn new() -> Self {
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
        // SAFETY: `D3D11CreateDevice` in `d3d11.dll` matches the declared `extern "system"` signature.
        let create: D3D11CreateDeviceFn = unsafe {
            std::mem::transmute(
                system_proc_pub("d3d11.dll", c"D3D11CreateDevice")
                    .expect("d3d11.dll!D3D11CreateDevice"),
            )
        };
        let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        // SAFETY: Output pointers refer to valid stack locals and optional input pointers are null.
        let hr = unsafe {
            create(
                0,
                D3D_DRIVER_TYPE_WARP,
                0,
                0,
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
            ctx: ComObj(ctx),
            dev: ComObj(dev),
        }
    }

    fn create_rgba8_rt(&self, w: u32, h: u32) -> (ComObj, ComObj) {
        let desc = Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            usage: 0,
            bind_flags: D3D11_BIND_RENDER_TARGET,
            cpu_access: 0,
            misc: 0,
        };
        let (mut tex, mut rtv) = (0usize, 0usize);
        let hr = vcall!(
            self.dev.raw(),
            5,
            fn(*const Texture2dDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut tex
        );
        assert!(hr >= 0 && tex != 0, "CreateTexture2D failed: {hr:#x}");
        let tex = ComObj(tex);
        let hr = vcall!(
            self.dev.raw(),
            9,
            fn(usize, usize, *mut usize) -> i32,
            tex.raw(),
            0,
            &mut rtv
        );
        assert!(
            hr >= 0 && rtv != 0,
            "CreateRenderTargetView failed: {hr:#x}"
        );
        (tex, ComObj(rtv))
    }

    fn read_rgba8(&self, tex: &ComObj, w: u32, h: u32) -> Vec<[u8; 4]> {
        let desc = Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            usage: D3D11_USAGE_STAGING,
            bind_flags: 0,
            cpu_access: D3D11_CPU_ACCESS_READ,
            misc: 0,
        };
        let mut staging = 0usize;
        let hr = vcall!(
            self.dev.raw(),
            5,
            fn(*const Texture2dDesc, usize, *mut usize) -> i32,
            &desc,
            0,
            &mut staging
        );
        assert!(
            hr >= 0 && staging != 0,
            "CreateTexture2D(staging) failed: {hr:#x}"
        );
        let staging = ComObj(staging);
        vcall!(
            self.ctx.raw(),
            47,
            fn(usize, usize) -> (),
            staging.raw(),
            tex.raw()
        );
        let mut mapped = MappedSubresource {
            data: std::ptr::null_mut(),
            row_pitch: 0,
            depth_pitch: 0,
        };
        let hr = vcall!(
            self.ctx.raw(),
            14,
            fn(usize, u32, u32, u32, *mut MappedSubresource) -> i32,
            staging.raw(),
            0,
            D3D11_MAP_READ,
            0,
            &mut mapped
        );
        assert!(
            hr >= 0 && !mapped.data.is_null(),
            "Map(staging) failed: {hr:#x}"
        );
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h as usize {
            // SAFETY: `Map` succeeded for a `w x h` RGBA8 staging texture with row stride `row_pitch`.
            let row = unsafe {
                std::slice::from_raw_parts(
                    mapped.data.add(y * mapped.row_pitch as usize),
                    (w * 4) as usize,
                )
            };
            out.extend_from_slice(row.as_chunks::<4>().0);
        }
        vcall!(self.ctx.raw(), 15, fn(usize, u32) -> (), staging.raw(), 0);
        out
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

struct EguiStates {
    blend: ComObj,
    depth: ComObj,
    raster_scissor: ComObj,
    sampler: ComObj,
    sampler_nearest: ComObj,
}

impl EguiStates {
    fn new(dev: &ComObj) -> Self {
        let mut blend_desc = [0u32; 2 + 8 * 8];
        blend_desc[2] = 1; // BlendEnable = TRUE
        blend_desc[3] = 2; // SrcBlend = ONE (premultiplied)
        blend_desc[4] = 6; // DestBlend = INV_SRC_ALPHA
        blend_desc[5] = 1; // BlendOp = ADD
        blend_desc[6] = 2; // SrcBlendAlpha = ONE
        blend_desc[7] = 6; // DestBlendAlpha = INV_SRC_ALPHA
        blend_desc[8] = 1; // BlendOpAlpha = ADD
        blend_desc[9] = 0xf;
        let raster_desc: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 1, 0, 0];
        let depth_desc: [u32; 13] = [0, 0, 8, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8];
        let mut smp_desc = [0u32; 13];
        smp_desc[0] = 0x15;
        smp_desc[1] = 3;
        smp_desc[2] = 3;
        smp_desc[3] = 3;
        smp_desc[5] = 1;
        smp_desc[6] = 1;
        smp_desc[12] = f32::MAX.to_bits();

        let (mut blend, mut depth, mut raster, mut sampler) = (0usize, 0usize, 0usize, 0usize);
        assert!(
            vcall!(
                dev.raw(),
                20,
                fn(*const u32, *mut usize) -> i32,
                blend_desc.as_ptr(),
                &mut blend
            ) >= 0
        );
        assert!(
            vcall!(
                dev.raw(),
                21,
                fn(*const u32, *mut usize) -> i32,
                depth_desc.as_ptr(),
                &mut depth
            ) >= 0
        );
        assert!(
            vcall!(
                dev.raw(),
                22,
                fn(*const u32, *mut usize) -> i32,
                raster_desc.as_ptr(),
                &mut raster
            ) >= 0
        );
        let mut sampler_nearest = 0usize;
        let mut smp_nearest_desc = smp_desc;
        smp_nearest_desc[0] = 0x00;
        assert!(
            vcall!(
                dev.raw(),
                23,
                fn(*const u32, *mut usize) -> i32,
                smp_desc.as_ptr(),
                &mut sampler
            ) >= 0
        );
        assert!(
            vcall!(
                dev.raw(),
                23,
                fn(*const u32, *mut usize) -> i32,
                smp_nearest_desc.as_ptr(),
                &mut sampler_nearest
            ) >= 0
        );
        Self {
            blend: ComObj(blend),
            depth: ComObj(depth),
            raster_scissor: ComObj(raster),
            sampler: ComObj(sampler),
            sampler_nearest: ComObj(sampler_nearest),
        }
    }
}

fn compile_hlsl(src: &str, entry: &CStr, target: &CStr) -> Vec<u8> {
    type D3DCompileFn = unsafe extern "system" fn(
        *const c_void,
        usize,
        *const i8,
        *const c_void,
        *const c_void,
        *const i8,
        *const i8,
        u32,
        u32,
        *mut usize,
        *mut usize,
    ) -> i32;
    // SAFETY: `D3DCompile` in `d3dcompiler_47.dll` matches the declared `extern "system"` signature.
    let f: D3DCompileFn = unsafe {
        std::mem::transmute(
            system_proc_pub("d3dcompiler_47.dll", c"D3DCompile")
                .expect("d3dcompiler_47.dll!D3DCompile"),
        )
    };
    let (mut code, mut errors) = (0usize, 0usize);
    // SAFETY: Source buffer, entry/target C strings, and output pointers are all valid for the call.
    let hr = unsafe {
        f(
            src.as_ptr().cast(),
            src.len(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            entry.as_ptr(),
            target.as_ptr(),
            0,
            0,
            &mut code,
            &mut errors,
        )
    };
    let _errors = ComObj(errors);
    assert!(
        hr >= 0 && code != 0,
        "D3DCompile({entry:?}) failed: {hr:#x}"
    );
    let blob = ComObj(code);
    let ptr = vcall!(blob.raw(), 3, fn() -> *const u8);
    let len = vcall!(blob.raw(), 4, fn() -> usize);
    assert!(!ptr.is_null() && len > 0);
    // SAFETY: `ID3DBlob::GetBufferPointer`/`GetBufferSize` return a valid immutable slice of `len` bytes.
    unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec()
}

fn build_rect_layer(
    size: (f32, f32),
    rect: egui::Rect,
    color: egui::Color32,
    clip: Option<egui::Rect>,
) -> (EguiLayer, EguiTextureCache) {
    let ectx = egui::Context::default();
    ectx.set_pixels_per_point(1.0);
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(size.0, size.1),
        )),
        ..Default::default()
    };
    let out = ectx.run_ui(raw, |ui| {
        let painter = match clip {
            Some(c) => ui.painter().with_clip_rect(c),
            None => ui.painter().clone(),
        };
        painter.rect_filled(rect, 0.0, color);
    });
    let mut cache = EguiTextureCache::default();
    cache.apply_delta(out.textures_delta);
    let shapes = ectx.tessellate(out.shapes, 1.0);
    (
        EguiLayer {
            shapes,
            pixels_per_point: 1.0,
        },
        cache,
    )
}

#[test]
fn warp_d3d11_shader_compile_offscreen_render_and_staging_readback() {
    const HLSL: &str = r#"
        float4 vs(uint id : SV_VertexID) : SV_Position {
            float2 p = float2((id & 1) ? 1.0 : -1.0, (id & 2) ? -1.0 : 1.0);
            return float4(p, 0.0, 1.0);
        }
        float4 ps() : SV_Target {
            return float4(0.2, 0.8, 0.4, 1.0);
        }
    "#;

    let warp = WarpDevice::new();
    let vs_bc = compile_hlsl(HLSL, c"vs", c"vs_4_0");
    let ps_bc = compile_hlsl(HLSL, c"ps", c"ps_4_0");

    let (mut vs, mut ps) = (0usize, 0usize);
    assert!(
        vcall!(
            warp.dev.raw(),
            12,
            fn(*const u8, usize, usize, *mut usize) -> i32,
            vs_bc.as_ptr(),
            vs_bc.len(),
            0,
            &mut vs
        ) >= 0
            && vs != 0
    );
    let vs = ComObj(vs);
    assert!(
        vcall!(
            warp.dev.raw(),
            15,
            fn(*const u8, usize, usize, *mut usize) -> i32,
            ps_bc.as_ptr(),
            ps_bc.len(),
            0,
            &mut ps
        ) >= 0
            && ps != 0
    );
    let ps = ComObj(ps);

    let (w, h) = (64u32, 64u32);
    let (rt_tex, rtv) = warp.create_rgba8_rt(w, h);
    let rtv_raw = rtv.raw();

    // Clear to dark blue, then draw fullscreen quad with compiled shaders.
    vcall!(
        warp.ctx.raw(),
        50,
        fn(usize, *const f32) -> (),
        rtv_raw,
        [0.0f32, 0.0, 0.5, 1.0].as_ptr()
    );
    vcall!(
        warp.ctx.raw(),
        33,
        fn(u32, *const usize, usize) -> (),
        1,
        &rtv_raw,
        0
    );
    let vp: [f32; 6] = [0.0, 0.0, w as f32, h as f32, 0.0, 1.0];
    vcall!(warp.ctx.raw(), 44, fn(u32, *const [f32; 6]) -> (), 1, &vp);
    vcall!(warp.ctx.raw(), 17, fn(usize) -> (), 0);
    vcall!(
        warp.ctx.raw(),
        24,
        fn(u32) -> (),
        D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP
    );
    vcall!(
        warp.ctx.raw(),
        11,
        fn(usize, usize, u32) -> (),
        vs.raw(),
        0,
        0
    );
    vcall!(
        warp.ctx.raw(),
        9,
        fn(usize, usize, u32) -> (),
        ps.raw(),
        0,
        0
    );
    vcall!(warp.ctx.raw(), 13, fn(u32, u32) -> (), 4, 0);

    let pixels = warp.read_rgba8(&rt_tex, w, h);
    let center = pixels[((h / 2) * w + (w / 2)) as usize];
    assert!(
        center[0].abs_diff(51) <= 2
            && center[1].abs_diff(204) <= 2
            && center[2].abs_diff(102) <= 2
            && center[3] == 255,
        "unexpected rendered pixel: {center:?}"
    );
}

#[test]
fn warp_d3d11_egui_draw_rev_cache_hit_and_slot_eviction() {
    let warp = WarpDevice::new();
    let states = EguiStates::new(&warp.dev);
    let mut egui_gpu = D3d11Egui::new(warp.dev.raw()).expect("D3d11Egui::new on WARP");

    let (w, h) = (128u32, 128u32);
    let (rt_tex, rtv) = warp.create_rgba8_rt(w, h);
    let rtv_raw = rtv.raw();

    let (layer, cache) = build_rect_layer(
        (w as f32, h as f32),
        egui::Rect::from_min_size(egui::pos2(16.0, 16.0), egui::vec2(64.0, 64.0)),
        egui::Color32::from_rgb(0x20, 0xc0, 0x60),
        None,
    );

    // First draw: cache miss populates VB/IB and textures for revision 1.
    vcall!(
        warp.ctx.raw(),
        50,
        fn(usize, *const f32) -> (),
        rtv_raw,
        [0.0f32, 0.0, 0.0, 1.0].as_ptr()
    );
    vcall!(
        warp.ctx.raw(),
        33,
        fn(u32, *const usize, usize) -> (),
        1,
        &rtv_raw,
        0
    );
    egui_gpu.draw_rev(
        peerparty_gfx::gpu_egui::D3d11DrawContext {
            dev: warp.dev.raw(),
            ctx: warp.ctx.raw(),
            ns: 0,
        },
        &cache,
        &layer,
        1,
        peerparty_gfx::gpu_egui::D3d11DrawTarget {
            target_size: (w, h),
            hdr: false,
            sdr_white: 1.0,
        },
        peerparty_gfx::gpu_egui::D3d11PipelineState {
            blend: states.blend.raw(),
            raster_scissor: states.raster_scissor.raw(),
            depth: states.depth.raw(),
            sampler: states.sampler.raw(),
            sampler_nearest: states.sampler_nearest.raw(),
        },
    );
    let pass1 = warp.read_rgba8(&rt_tex, w, h);
    let inside1 = pass1[(48 * w + 48) as usize];
    let outside1 = pass1[(4 * w + 4) as usize];
    assert!(
        inside1[0].abs_diff(0x20) <= 3
            && inside1[1].abs_diff(0xc0) <= 3
            && inside1[2].abs_diff(0x60) <= 3
            && inside1[3] == 0xff,
        "pass 1 inside pixel mismatch: {inside1:?}"
    );
    assert_eq!(
        outside1,
        [0, 0, 0, 255],
        "pass 1 outside pixel should stay black"
    );

    // Second draw with same `layer_rev = 1`: exercises cached VB/IB fast path.
    vcall!(
        warp.ctx.raw(),
        50,
        fn(usize, *const f32) -> (),
        rtv_raw,
        [0.0f32, 0.0, 0.0, 1.0].as_ptr()
    );
    vcall!(
        warp.ctx.raw(),
        33,
        fn(u32, *const usize, usize) -> (),
        1,
        &rtv_raw,
        0
    );
    egui_gpu.draw_rev(
        peerparty_gfx::gpu_egui::D3d11DrawContext {
            dev: warp.dev.raw(),
            ctx: warp.ctx.raw(),
            ns: 0,
        },
        &cache,
        &layer,
        1,
        peerparty_gfx::gpu_egui::D3d11DrawTarget {
            target_size: (w, h),
            hdr: false,
            sdr_white: 1.0,
        },
        peerparty_gfx::gpu_egui::D3d11PipelineState {
            blend: states.blend.raw(),
            raster_scissor: states.raster_scissor.raw(),
            depth: states.depth.raw(),
            sampler: states.sampler.raw(),
            sampler_nearest: states.sampler_nearest.raw(),
        },
    );
    let pass2 = warp.read_rgba8(&rt_tex, w, h);
    assert_eq!(
        pass2[(48 * w + 48) as usize],
        inside1,
        "cached layer_rev draw must match initial draw"
    );

    // Evict slot 0 and re-render with revision 2 to verify clean resource re-creation.
    egui_gpu.evict_slot(0);
    vcall!(
        warp.ctx.raw(),
        50,
        fn(usize, *const f32) -> (),
        rtv_raw,
        [0.0f32, 0.0, 0.0, 1.0].as_ptr()
    );
    vcall!(
        warp.ctx.raw(),
        33,
        fn(u32, *const usize, usize) -> (),
        1,
        &rtv_raw,
        0
    );
    egui_gpu.draw_rev(
        peerparty_gfx::gpu_egui::D3d11DrawContext {
            dev: warp.dev.raw(),
            ctx: warp.ctx.raw(),
            ns: 0,
        },
        &cache,
        &layer,
        2,
        peerparty_gfx::gpu_egui::D3d11DrawTarget {
            target_size: (w, h),
            hdr: false,
            sdr_white: 1.0,
        },
        peerparty_gfx::gpu_egui::D3d11PipelineState {
            blend: states.blend.raw(),
            raster_scissor: states.raster_scissor.raw(),
            depth: states.depth.raw(),
            sampler: states.sampler.raw(),
            sampler_nearest: states.sampler_nearest.raw(),
        },
    );
    let pass3 = warp.read_rgba8(&rt_tex, w, h);
    assert_eq!(
        pass3[(48 * w + 48) as usize],
        inside1,
        "post-eviction draw must match initial draw"
    );
}

#[test]
fn warp_d3d11_egui_scissor_clip_and_multi_namespace_overlay() {
    let warp = WarpDevice::new();
    let states = EguiStates::new(&warp.dev);
    let mut egui_gpu = D3d11Egui::new(warp.dev.raw()).expect("D3d11Egui::new on WARP");

    let (w, h) = (128u32, 128u32);
    let (rt_tex, rtv) = warp.create_rgba8_rt(w, h);
    let rtv_raw = rtv.raw();

    // Layer 0 (namespace 0): full red background rect.
    let (underlay, underlay_cache) = build_rect_layer(
        (w as f32, h as f32),
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32, h as f32)),
        egui::Color32::from_rgb(0xe0, 0x10, 0x10),
        None,
    );
    // Layer 2 (namespace 1): full blue rect clipped strictly to left half [0..64].
    let (overlay, overlay_cache) = build_rect_layer(
        (w as f32, h as f32),
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32, h as f32)),
        egui::Color32::from_rgb(0x10, 0x30, 0xf0),
        Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(64.0, h as f32),
        )),
    );

    vcall!(
        warp.ctx.raw(),
        50,
        fn(usize, *const f32) -> (),
        rtv_raw,
        [0.0f32, 0.0, 0.0, 1.0].as_ptr()
    );
    vcall!(
        warp.ctx.raw(),
        33,
        fn(u32, *const usize, usize) -> (),
        1,
        &rtv_raw,
        0
    );
    egui_gpu.draw_rev(
        peerparty_gfx::gpu_egui::D3d11DrawContext {
            dev: warp.dev.raw(),
            ctx: warp.ctx.raw(),
            ns: 0,
        },
        &underlay_cache,
        &underlay,
        1,
        peerparty_gfx::gpu_egui::D3d11DrawTarget {
            target_size: (w, h),
            hdr: false,
            sdr_white: 1.0,
        },
        peerparty_gfx::gpu_egui::D3d11PipelineState {
            blend: states.blend.raw(),
            raster_scissor: states.raster_scissor.raw(),
            depth: states.depth.raw(),
            sampler: states.sampler.raw(),
            sampler_nearest: states.sampler_nearest.raw(),
        },
    );
    egui_gpu.draw_rev(
        peerparty_gfx::gpu_egui::D3d11DrawContext {
            dev: warp.dev.raw(),
            ctx: warp.ctx.raw(),
            ns: 1,
        },
        &overlay_cache,
        &overlay,
        1,
        peerparty_gfx::gpu_egui::D3d11DrawTarget {
            target_size: (w, h),
            hdr: false,
            sdr_white: 1.0,
        },
        peerparty_gfx::gpu_egui::D3d11PipelineState {
            blend: states.blend.raw(),
            raster_scissor: states.raster_scissor.raw(),
            depth: states.depth.raw(),
            sampler: states.sampler.raw(),
            sampler_nearest: states.sampler_nearest.raw(),
        },
    );

    let pixels = warp.read_rgba8(&rt_tex, w, h);
    let left = pixels[(64 * w + 32) as usize];
    let right = pixels[(64 * w + 96) as usize];
    assert!(
        left[2] > 200 && left[0] < 40,
        "left half should show blue overlay, got {left:?}"
    );
    assert!(
        right[0] > 200 && right[2] < 40,
        "right half should stay red underlay outside scissor clip, got {right:?}"
    );
}
