use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11Texture2D, IDXGIFactory1,
};
use peerparty_base::com::{ComPtr, IUnknown};

use super::super::*;
use crate::video::com::{self, IID_IDXGIFACTORY1};
use crate::video::virtual_swapchain::com::test_com::{
    D3d11Device1TestExt, D3d11Device5TestExt, IDXGISwapChain4, IID_ID3D11TEXTURE2D,
    SwapChain4TestExt,
};

#[test]
fn d3d11_cached_rtv_secondary_get_buffer_preserves_rendered_slot() {
    let _turn = capture::tests::scoped_capture_test();
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` exported by `dxgi.dll` matches `CreateFactory`.
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory_raw = 0usize;
    // SAFETY: `factory_raw` is a valid out-pointer for `CreateDXGIFactory1`.
    assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory_raw) } >= 0);
    // SAFETY: `CreateDXGIFactory1` returned an owned `IDXGIFactory1` pointer.
    let factory = unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }.unwrap();

    let d3d11_mod = com::load("d3d11.dll");
    type Create11 = unsafe extern "system" fn(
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
    // SAFETY: `D3D11CreateDevice` exported by `d3d11.dll` matches `Create11`.
    let c11: Create11 =
        unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
    let (mut dev_raw, mut ctx_raw, mut fl) = (0usize, 0usize, 0u32);
    assert!(
        // SAFETY: All out-pointers are valid stack locals; WARP driver type 5 requires no adapter.
        unsafe {
            c11(
                0,
                5,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut dev_raw,
                &mut fl,
                &mut ctx_raw,
            )
        } >= 0
    );
    // SAFETY: `D3D11CreateDevice` returned owned device and context pointers.
    let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) }.unwrap();
    // SAFETY: `D3D11CreateDevice` returned an owned `ID3D11DeviceContext` pointer.
    let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) }.unwrap();
    let win = com::HiddenWindow::new().unwrap();
    let hwnd = win.0 as usize;

    let (w, h) = (32u32, 16u32);
    let desc1 = SwapChainDesc1 {
        width: w,
        height: h,
        format: 87, // DXGI_FORMAT_B8G8R8A8_UNORM
        stereo: 0,
        sample_count: 1,
        sample_quality: 0,
        buffer_usage: 0x20,
        buffer_count: 2,
        scaling: 0,
        swap_effect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        alpha_mode: 0,
        flags: 0,
    };
    // SAFETY: `factory`, `dev`, `hwnd`, and `desc1` are valid live test objects.
    let (swap_raw, _, _) =
        unsafe { try_create_for_hwnd(factory.as_raw(), dev.as_raw(), hwnd, &desc1, None, true) }
            .expect("D3D11 2-buffer FLIP_SEQUENTIAL virtual swapchain created on WARP");
    // SAFETY: `try_create_for_hwnd` returned an owned `IDXGISwapChain4` pointer.
    let swap = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_raw) }.unwrap();

    // App queries GetBuffer(0) once and caches its RTV across frames.
    let buf0 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let rtv0 = dev.create_render_target_view(&buf0).unwrap();

    // Present 0 (zero-copy slot 0 -> index 1), Present 1 (cached -> index 0), Present 2 (cached -> index 1).
    ctx.clear_render_target_view(&rtv0, &[1.0f32, 0.0, 0.0, 1.0]);
    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(
        swap.get_current_back_buffer_index(),
        1,
        "current_slot is 1 before secondary GetBuffer(0)"
    );

    // Late secondary caller (e.g. overlay hook) calls GetBuffer(0) while current_slot == 1.
    // Must return the pinned cached-RTV texture rather than rotating to slot 1.
    let overlay_buf = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    assert_eq!(
        overlay_buf.as_raw(),
        buf0.as_raw(),
        "secondary GetBuffer(0) must return the pinned cached-RTV backbuffer"
    );
    drop(overlay_buf);

    // Next two presents render cyan into the cached RTV and must publish cyan (never blank slot 1).
    ctx.clear_render_target_view(&rtv0, &[0.0f32, 1.0, 1.0, 1.0]);
    assert_eq!(swap.present(0, 0), S_OK);
    let pub_overlay = capture::published().expect("overlay frame published");
    assert_ne!(
        pub_overlay.slot, 0,
        "must still copy out from cached slot 0"
    );
    assert_eq!(swap.present(0, 0), S_OK);
    let pub_next = capture::published().expect("post-overlay frame published");
    assert_ne!(pub_next.slot, 0, "must keep copying out from cached slot 0");

    let (h_tex, h_fence) = {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[pub_next.slot], ring.handles[SLOTS])
    };
    let (mut d2_raw, mut d2_ctx_raw, mut fl2) = (0usize, 0usize, 0u32);
    assert!(
        // SAFETY: All out-pointers are valid stack locals; WARP driver type 5 requires no adapter.
        unsafe {
            c11(
                0,
                5,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut d2_raw,
                &mut fl2,
                &mut d2_ctx_raw,
            )
        } >= 0
    );
    // SAFETY: `D3D11CreateDevice` returned owned device and context pointers.
    let d2 = unsafe { ComPtr::<ID3D11Device>::from_raw(d2_raw) }.unwrap();
    // SAFETY: `D3D11CreateDevice` returned an owned `ID3D11DeviceContext` pointer.
    let d2_ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(d2_ctx_raw) }.unwrap();
    let dev1 = d2.query::<ID3D11Device1>().unwrap();
    let dev5 = d2.query::<ID3D11Device5>().unwrap();
    let opened_tex = dev1
        .open_shared_resource1::<ID3D11Texture2D>(h_tex, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let opened_fence = dev5.open_shared_fence(h_fence).unwrap();
    let start = Instant::now();
    while opened_fence.completed_value() < pub_next.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(opened_fence.completed_value() >= pub_next.ready);
    let px = d3d11::read_pixels(d2.as_raw(), d2_ctx.as_raw(), opened_tex.as_raw(), w, h);
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0x00ffff,
        "cached-RTV cyan pixel preserved after secondary GetBuffer(0)"
    );

    // ResizeBuffers resets cached_rtv and has_returned_buffer: an initial Present() before
    // the first GetBuffer(0) must NOT latch cached_rtv, so per-frame GetBuffer(0) callers
    // still rotate zero-copy across distinct ring textures.
    drop(rtv0);
    drop(buf0);
    assert_eq!(swap.resize_buffers(2, 64, 32, 87, 0), S_OK);
    assert_eq!(swap.present(0, 0), S_OK);
    let r_buf0 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    assert_eq!(swap.present(0, 0), S_OK);
    let r_slot0 = capture::published().unwrap().slot;
    let r_buf1 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    assert_ne!(
        r_buf1.as_raw(),
        r_buf0.as_raw(),
        "Present() before first GetBuffer(0) must not latch cached_rtv"
    );
    assert_eq!(swap.present(0, 0), S_OK);
    assert_ne!(
        capture::published().unwrap().slot,
        r_slot0,
        "per-frame GetBuffer(0) rotates zero-copy after early Present()"
    );

    capture::configure(false, None, None);
}

#[test]
fn d3d11_typeless_backbuffers_allow_srgb_and_null_views() {
    use crate::video::com::{D3d11RtvExt, RtvDesc};
    use peerparty_base::com::d3d11::ID3D11RenderTargetView;

    let _turn = capture::tests::scoped_capture_test();
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` exported by `dxgi.dll` matches `CreateFactory`.
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory_raw = 0usize;
    // SAFETY: `factory_raw` is a valid out-pointer for `CreateDXGIFactory1`.
    assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory_raw) } >= 0);
    // SAFETY: `CreateDXGIFactory1` returned an owned `IDXGIFactory1` pointer.
    let factory = unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }.unwrap();

    let d3d11_mod = com::load("d3d11.dll");
    type Create11 = unsafe extern "system" fn(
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
    // SAFETY: `D3D11CreateDevice` exported by `d3d11.dll` matches `Create11`.
    let c11: Create11 =
        unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
    let (mut dev_raw, mut ctx_raw, mut fl) = (0usize, 0usize, 0u32);
    assert!(
        // SAFETY: All out-pointers are valid stack locals; WARP driver type 5 requires no adapter.
        unsafe {
            c11(
                0,
                5,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut dev_raw,
                &mut fl,
                &mut ctx_raw,
            )
        } >= 0
    );
    // SAFETY: `D3D11CreateDevice` returned owned device and context pointers.
    let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) }.unwrap();
    // SAFETY: `D3D11CreateDevice` returned an owned `ID3D11DeviceContext` pointer.
    let _ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) }.unwrap();
    let win = com::HiddenWindow::new().unwrap();
    let hwnd = win.0 as usize;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RawSrvDesc {
        format: u32,
        dimension: u32,
        most_detailed_mip: u32,
        mip_levels: u32,
        pad: [u32; 2],
    }

    type CreateRtvFn = unsafe extern "system" fn(usize, usize, *const RtvDesc, *mut usize) -> i32;
    type CreateSrvFn =
        unsafe extern "system" fn(usize, usize, *const RawSrvDesc, *mut usize) -> i32;
    type CreateUavFn = unsafe extern "system" fn(usize, usize, *const [u32; 5], *mut usize) -> i32;

    let make_desc = |format: u32, usage: u32, sample_count: u32, effect: u32| SwapChainDesc {
        width: 64,
        height: 32,
        refresh_num: 60,
        refresh_den: 1,
        format,
        scanline: 0,
        scaling: 0,
        sample_count,
        sample_quality: 0,
        usage,
        buffer_count: 2,
        window: hwnd,
        windowed: 1,
        effect,
        flags: 0,
    };

    let check_views = |swap: &ComPtr<IDXGISwapChain4>,
                       expected_typed_fmt: u32,
                       typeless_fmt: u32,
                       srgb_fmt: u32,
                       is_msaa: bool,
                       check_uav: bool| {
        let buf = swap
            .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
            .expect("get_buffer(0)");
        assert_eq!(buf.desc().format, typeless_fmt);

        let dim = if is_msaa { 6 } else { 4 };
        let rtv_desc = RtvDesc {
            format: srgb_fmt,
            dimension: dim,
            mip_slice: 0,
            pad: [0; 2],
        };
        let mut rtv_srgb = 0usize;
        // SAFETY: `dev` vtable slot 9 is `CreateRenderTargetView`; pointers are valid.
        let hr_rtv_srgb = unsafe {
            let f: CreateRtvFn = std::mem::transmute(com::hook_slot(dev.as_raw(), 9));
            f(dev.as_raw(), buf.as_raw(), &rtv_desc, &mut rtv_srgb)
        };
        assert_eq!(
            hr_rtv_srgb, S_OK,
            "explicit SRGB RTV ({srgb_fmt}) failed on typed format {expected_typed_fmt} (msaa={is_msaa})"
        );
        // SAFETY: `CreateRenderTargetView` returned an owned `ID3D11RenderTargetView`.
        let rtv_srgb_ptr = unsafe { ComPtr::<ID3D11RenderTargetView>::from_raw(rtv_srgb) }.unwrap();
        assert_eq!(rtv_srgb_ptr.desc().format, srgb_fmt);

        // NULL pDesc, DXGI_FORMAT_UNKNOWN (0), and explicit _TYPELESS must resolve to typed_fmt.
        for req_fmt in [None, Some(0u32), Some(typeless_fmt)] {
            let rtv_d = req_fmt.map(|format| RtvDesc {
                format,
                dimension: dim,
                mip_slice: 0,
                pad: [0; 2],
            });
            let mut rtv_out = 0usize;
            // SAFETY: `dev` vtable slot 9 is `CreateRenderTargetView`; pointers/NULL are valid.
            let hr = unsafe {
                let f: CreateRtvFn = std::mem::transmute(com::hook_slot(dev.as_raw(), 9));
                let p = rtv_d.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
                f(dev.as_raw(), buf.as_raw(), p, &mut rtv_out)
            };
            assert_eq!(
                hr, S_OK,
                "RTV req_fmt={req_fmt:?} on {expected_typed_fmt} (msaa={is_msaa})"
            );
            // SAFETY: `CreateRenderTargetView` returned an owned `ID3D11RenderTargetView`.
            let rtv_ptr = unsafe { ComPtr::<ID3D11RenderTargetView>::from_raw(rtv_out) }.unwrap();
            assert_eq!(rtv_ptr.desc().format, expected_typed_fmt);

            let srv_d = req_fmt.map(|format| RawSrvDesc {
                format,
                dimension: dim,
                most_detailed_mip: 0,
                mip_levels: if is_msaa { 0 } else { 1 },
                pad: [0; 2],
            });
            let mut srv_out = 0usize;
            // SAFETY: `dev` vtable slot 7 is `CreateShaderResourceView`; pointers/NULL are valid.
            let hr_srv = unsafe {
                let f: CreateSrvFn = std::mem::transmute(com::hook_slot(dev.as_raw(), 7));
                let p = srv_d.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
                f(dev.as_raw(), buf.as_raw(), p, &mut srv_out)
            };
            assert_eq!(
                hr_srv, S_OK,
                "SRV req_fmt={req_fmt:?} on {expected_typed_fmt} (msaa={is_msaa})"
            );
            // SAFETY: `CreateShaderResourceView` returned an owned pointer on `S_OK`.
            drop(unsafe { ComPtr::<IUnknown>::from_raw(srv_out) });

            if check_uav {
                let uav_d = req_fmt.map(|format| [format, 4, 0, 0, 0]);
                let mut uav_out = 0usize;
                // SAFETY: `dev` vtable slot 8 is `CreateUnorderedAccessView`; pointers/NULL are valid.
                let hr_uav = unsafe {
                    let f: CreateUavFn = std::mem::transmute(com::hook_slot(dev.as_raw(), 8));
                    let p = uav_d.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
                    f(dev.as_raw(), buf.as_raw(), p, &mut uav_out)
                };
                assert_eq!(
                    hr_uav, S_OK,
                    "UAV req_fmt={req_fmt:?} on {expected_typed_fmt}"
                );
                // SAFETY: `CreateUnorderedAccessView` returned an owned pointer on `S_OK`.
                drop(unsafe { ComPtr::<IUnknown>::from_raw(uav_out) });
            }
        }
    };

    const USAGE_RT_UAV: u32 = 0x20 | DXGI_USAGE_UNORDERED_ACCESS;

    // 1. R8G8B8A8_UNORM (28) -> backing R8G8B8A8_TYPELESS (27), allows SRGB (29) + UNKNOWN/TYPELESS/NULL views.
    let desc_rgba = make_desc(28, USAGE_RT_UAV, 1, DXGI_SWAP_EFFECT_FLIP_DISCARD);
    // SAFETY: `factory`, `dev`, and `desc_rgba` are valid live test objects.
    let (swap_rgba_raw, _, _) =
        unsafe { try_create_swap_chain(factory.as_raw(), dev.as_raw(), &desc_rgba, true) }
            .expect("RGBA8 virtual swapchain created");
    // SAFETY: `try_create_swap_chain` returned an owned `IDXGISwapChain4` pointer.
    let swap_rgba = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_rgba_raw) }.unwrap();
    check_views(&swap_rgba, 28, 27, 29, false, true);
    drop(swap_rgba);

    // 2. B8G8R8A8_UNORM (87) -> backing B8G8R8A8_TYPELESS (90), allows SRGB (91) + UNKNOWN/TYPELESS/NULL views.
    let desc_bgra = make_desc(87, USAGE_RT_UAV, 1, DXGI_SWAP_EFFECT_FLIP_DISCARD);
    // SAFETY: `factory`, `dev`, and `desc_bgra` are valid live test objects.
    let (swap_bgra_raw, _, _) =
        unsafe { try_create_swap_chain(factory.as_raw(), dev.as_raw(), &desc_bgra, true) }
            .expect("BGRA8 virtual swapchain created");
    // SAFETY: `try_create_swap_chain` returned an owned `IDXGISwapChain4` pointer.
    let swap_bgra = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_bgra_raw) }.unwrap();
    check_views(&swap_bgra, 87, 90, 91, false, true);
    drop(swap_bgra);

    // 3. 4x MSAA B8G8R8A8_UNORM (87) -> backing B8G8R8A8_TYPELESS (90), allows SRGB (91) + UNKNOWN/TYPELESS/NULL views,
    //    and overlay helper `rtv_for_tex_format` uses the explicit typed format.
    let desc_msaa = make_desc(87, 0x20, 4, DXGI_SWAP_EFFECT_DISCARD);
    // SAFETY: `factory`, `dev`, and `desc_msaa` are valid live test objects.
    let (swap_msaa_raw, _, _) =
        unsafe { try_create_swap_chain(factory.as_raw(), dev.as_raw(), &desc_msaa, true) }
            .expect("BGRA8 4x MSAA virtual swapchain created");
    // SAFETY: `try_create_swap_chain` returned an owned `IDXGISwapChain4` pointer.
    let swap_msaa = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_msaa_raw) }.unwrap();
    check_views(&swap_msaa, 87, 90, 91, true, false);
    let msaa_buf = swap_msaa
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let renderer = crate::video::d3d11::Renderer::new(dev.as_raw()).expect("d3d11 Renderer::new");
    let overlay_rtv = renderer
        .rtv_for_tex_format(&msaa_buf, 91)
        .expect("rtv_for_tex_format(91)");
    assert_eq!(overlay_rtv.desc().format, 91);

    capture::configure(false, None, None);
}
