use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11Texture2D, IDXGIFactory1,
};
use peerparty_base::com::{ComPtr, IUnknown};

use super::*;
use crate::video::com::{self, IID_ID3D11DEVICE, IID_IDXGIFACTORY1};
use crate::video::virtual_swapchain::com::test_com::{
    D3d11Device1TestExt, D3d11Device5TestExt, D3d11DeviceTestExt, ID3D11Device1, IDXGISwapChain4,
    IID_ID3D11TEXTURE2D, SwapChain4TestExt,
};

#[test]
fn d3d11_virtual_swapchain_zero_copy_present_resize_and_cross_device_open() {
    const IID_ID3D11RESOURCE: Guid = Guid(
        0xdc8e63f3,
        0xd12b,
        0x4952,
        [0xb4, 0x7b, 0x5e, 0x45, 0x02, 0x6a, 0x86, 0x2d],
    );
    const IID_IDXGISURFACE: Guid = Guid(
        0xcafcb56c,
        0x6ac3,
        0x4889,
        [0xbf, 0x47, 0x9e, 0x23, 0xbb, 0xd2, 0x60, 0xec],
    );
    const IID_IDXGISURFACE1: Guid = Guid(
        0x4ae63092,
        0x6327,
        0x4c1b,
        [0x80, 0xae, 0xbf, 0xe1, 0x2e, 0xa3, 0x2b, 0x86],
    );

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

    // Flip-model MSAA and unsupported MSAA sample quality must fall back cleanly (return None).
    let flip_msaa_desc = SwapChainDesc {
        width: 32,
        height: 16,
        refresh_num: 60,
        refresh_den: 1,
        format: 87,
        scanline: 0,
        scaling: 0,
        sample_count: 4,
        sample_quality: 0,
        usage: 0x20,
        buffer_count: 2,
        window: hwnd,
        windowed: 1,
        effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        flags: 0,
    };
    assert!(
        // SAFETY: `factory`, `dev`, and `flip_msaa_desc` are valid live test objects.
        unsafe { try_create_swap_chain(factory.as_raw(), dev.as_raw(), &flip_msaa_desc, true) }
            .is_none()
    );
    let bad_msaa_quality = SwapChainDesc {
        effect: DXGI_SWAP_EFFECT_DISCARD,
        sample_quality: 999,
        ..flip_msaa_desc
    };
    assert!(
        // SAFETY: `factory`, `dev`, and `bad_msaa_quality` are valid live test objects.
        unsafe { try_create_swap_chain(factory.as_raw(), dev.as_raw(), &bad_msaa_quality, true) }
            .is_none()
    );

    let (w, h) = (32u32, 16u32);
    let desc1 = SwapChainDesc1 {
        width: w,
        height: h,
        format: 87,
        stereo: 0,
        sample_count: 1,
        sample_quality: 0,
        buffer_usage: 0x20 | DXGI_USAGE_UNORDERED_ACCESS,
        buffer_count: 3,
        scaling: 0,
        swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        alpha_mode: 0,
        flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    };
    // SAFETY: `factory`, `dev`, `hwnd`, and `desc1` are valid live test objects.
    let (swap_raw, rw, rh) =
        unsafe { try_create_for_hwnd(factory.as_raw(), dev.as_raw(), hwnd, &desc1, None, true) }
            .expect("D3D11 virtual DXGI swapchain created on WARP");
    // SAFETY: `try_create_for_hwnd` returned an owned `IDXGISwapChain4` pointer.
    let swap = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_raw) }.unwrap();
    assert_eq!((rw, rh), (w, h));
    assert_eq!(
        swap.get_current_back_buffer_index(),
        0,
        "starts at backbuffer 0"
    );

    // GetDevice returns the underlying ID3D11Device.
    let mut got_dev_raw = 0usize;
    assert_eq!(
        swap.get_device_raw(&IID_ID3D11DEVICE, &mut got_dev_raw),
        S_OK
    );
    assert_eq!(got_dev_raw, dev.as_raw());
    // SAFETY: `get_device_raw` returned an owned `ID3D11Device` reference.
    drop(unsafe { ComPtr::<ID3D11Device>::from_raw(got_dev_raw) }.unwrap());

    // D3D11 flip-model rejects GetBuffer(i) for i > 0.
    assert_eq!(
        swap.get_buffer::<ID3D11Texture2D>(1, &IID_ID3D11TEXTURE2D)
            .err(),
        Some(DXGI_ERROR_INVALID_CALL)
    );

    // GetBuffer(0) supports ID3D11Texture2D, ID3D11Resource, IDXGISurface, IDXGISurface1, IUnknown.
    for iid in [
        crate::video::virtual_swapchain::com::base_guid(IID_ID3D11RESOURCE),
        crate::video::virtual_swapchain::com::base_guid(IID_IDXGISURFACE),
        crate::video::virtual_swapchain::com::base_guid(IID_IDXGISURFACE1),
        crate::video::virtual_swapchain::com::base_guid(IID_IUNKNOWN),
    ] {
        let _iface = swap.get_buffer::<IUnknown>(0, &iid).unwrap();
    }

    // Frame 0 (zero-copy): clear GetBuffer(0) to red and Present(0, 0); verify UAV binding.
    let buf0 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let _uav0 = dev
        .create_unordered_access_view_null(&buf0)
        .expect("DXGI_USAGE_UNORDERED_ACCESS (0x400) enables UAV creation");
    drop(_uav0);
    let rtv0 = dev.create_render_target_view(&buf0).unwrap();
    ctx.clear_render_target_view(&rtv0, &[1.0f32, 0.0, 0.0, 1.0]);

    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(
        swap.get_current_back_buffer_index(),
        1,
        "rotated to backbuffer 1"
    );
    assert_eq!(swap.get_last_present_count(), Ok(1));

    let pub0 = capture::published().expect("zero-copy D3D11 frame published");
    assert_eq!((pub0.slot, pub0.ready), (0, 1));

    // Open shared textures 0 & 1 and shared content fence on a second WARP D3D11 device.
    let (h_tex0, h_tex1, h_fence) = {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[0], ring.handles[1], ring.handles[SLOTS])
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
    let opened_tex0 = dev1
        .open_shared_resource1::<ID3D11Texture2D>(h_tex0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let opened_tex1 = dev1
        .open_shared_resource1::<ID3D11Texture2D>(h_tex1, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let opened_fence = dev5.open_shared_fence(h_fence).unwrap();

    let start = Instant::now();
    while opened_fence.completed_value() < pub0.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(opened_fence.completed_value() >= pub0.ready);
    let px0 = d3d11::read_pixels(d2.as_raw(), d2_ctx.as_raw(), opened_tex0.as_raw(), w, h);
    assert_eq!(
        px0[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff0000,
        "zero-copy red pixel arrived"
    );

    // Frame 1 (cached RTV without calling GetBuffer(0) again): clear cached rtv0 to green and Present.
    ctx.clear_render_target_view(&rtv0, &[0.0f32, 1.0, 0.0, 1.0]);
    assert_eq!(swap.present(0, 0), S_OK);
    let pub1 = capture::published().expect("cached-RTV D3D11 frame published");
    assert_eq!((pub1.slot, pub1.ready), (1, 2));

    let start = Instant::now();
    while opened_fence.completed_value() < pub1.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(opened_fence.completed_value() >= pub1.ready);
    let px1 = d3d11::read_pixels(d2.as_raw(), d2_ctx.as_raw(), opened_tex1.as_raw(), w, h);
    assert_eq!(
        px1[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0x00ff00,
        "cached-RTV green pixel arrived"
    );

    // ResizeBuffers rejects unsupported D3D11 format without disturbing existing state.
    drop(rtv0);
    drop(buf0);
    assert_eq!(
        swap.resize_buffers(3, 64, 32, 2, 0),
        DXGI_ERROR_INVALID_CALL
    );
    // Valid ResizeBuffers to 2 buffers updates dimensions/format and resets slot to 0.
    assert_eq!(swap.resize_buffers(2, 64, 32, 24, 0), S_OK);
    assert_eq!(swap.get_current_back_buffer_index(), 0);
    let got_desc = swap.get_desc1().unwrap();
    assert_eq!(
        (
            got_desc.width,
            got_desc.height,
            got_desc.format,
            got_desc.buffer_count
        ),
        (64, 32, 24, 2)
    );

    // Cached-RTV presents on a 2-buffer swapchain ping-pong ring slots 1 & 2 while
    // keeping GetCurrentBackBufferIndex() strictly in 0..2.
    let _buf_r = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    drop(_buf_r);
    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(swap.get_current_back_buffer_index(), 1);
    assert_eq!(capture::published().unwrap().slot, 0);
    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(
        swap.get_current_back_buffer_index(),
        0,
        "2-buffer index wraps to 0"
    );
    assert_eq!(capture::published().unwrap().slot, 1);
    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(
        swap.get_current_back_buffer_index(),
        1,
        "2-buffer index stays in 0..2"
    );
    assert_eq!(capture::published().unwrap().slot, 2);

    // window_destroyed cleanly releases D3D11 GPU resources.
    assert!(window_destroyed(hwnd));
    {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        assert!(matches!(
            inner.backend,
            Backend::D3d11 {
                ring: None,
                overlay: None,
                ..
            }
        ));
    }

    capture::configure(false, None, None);
}

#[test]
fn d3d11_bitblt_discard_single_buffer_and_srgb_virtual_swapchain() {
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
    let desc = SwapChainDesc {
        width: w,
        height: h,
        refresh_num: 60,
        refresh_den: 1,
        format: 91, // DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        scanline: 0,
        scaling: 0,
        sample_count: 1,
        sample_quality: 0,
        usage: 0x20,
        buffer_count: 1,
        window: hwnd,
        windowed: 1,
        effect: DXGI_SWAP_EFFECT_DISCARD,
        flags: 0,
    };
    // SAFETY: `factory`, `dev`, and `desc` are valid live test objects.
    let (swap_raw, rw, rh) =
        unsafe { try_create_swap_chain(factory.as_raw(), dev.as_raw(), &desc, true) }.expect(
            "D3D11 BitBlt DISCARD + buffer_count=1 + _SRGB virtual swapchain created on WARP",
        );
    // SAFETY: `try_create_swap_chain` returned an owned `IDXGISwapChain4` pointer.
    let swap = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_raw) }.unwrap();
    assert_eq!((rw, rh), (w, h));
    assert_eq!(swap.get_current_back_buffer_index(), 0);

    // GetDesc and GetDesc1 both reflect buffer_count=1, format=91, effect=DISCARD.
    let got_desc = swap.get_desc().unwrap();
    assert_eq!(
        (got_desc.buffer_count, got_desc.format, got_desc.effect),
        (1, 91, DXGI_SWAP_EFFECT_DISCARD)
    );
    let got_desc1 = swap.get_desc1().unwrap();
    assert_eq!(
        (
            got_desc1.buffer_count,
            got_desc1.format,
            got_desc1.swap_effect
        ),
        (1, 91, DXGI_SWAP_EFFECT_DISCARD)
    );

    // GetBuffer(1) is rejected; GetBuffer(0) returns a typed _SRGB texture supporting CreateRenderTargetView(tex, NULL).
    assert_eq!(
        swap.get_buffer::<ID3D11Texture2D>(1, &IID_ID3D11TEXTURE2D)
            .err(),
        Some(DXGI_ERROR_INVALID_CALL)
    );
    let buf0 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let rtv0 = dev
        .create_render_target_view(&buf0)
        .expect("default RTV on typed _SRGB texture");
    // Linear 0.21586 hardware-encodes to sRGB 0x80.
    ctx.clear_render_target_view(&rtv0, &[0.215_86f32, 0.0, 0.0, 1.0]);
    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(
        swap.get_current_back_buffer_index(),
        0,
        "BitBlt GetCurrentBackBufferIndex stays 0"
    );
    let pub0 = capture::published().expect("frame 0 published");
    assert_eq!((pub0.slot, pub0.ready), (0, 1));

    // Second frame calling GetBuffer(0) rotates zero-copy to ring slot 1 while index stays 0.
    drop(rtv0);
    drop(buf0);
    let buf1 = swap
        .get_buffer::<ID3D11Texture2D>(0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let rtv1 = dev.create_render_target_view(&buf1).unwrap();
    ctx.clear_render_target_view(&rtv1, &[0.0f32, 0.215_86, 0.0, 1.0]);
    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(
        swap.get_current_back_buffer_index(),
        0,
        "BitBlt GetCurrentBackBufferIndex stays 0"
    );
    let pub1 = capture::published().expect("frame 1 published");
    assert_eq!((pub1.slot, pub1.ready), (1, 2));

    // Cross-device open verifies typed _SRGB SRV succeeds and hardware sRGB encoding wrote ~0x80.
    let (h_tex0, h_fence) = {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[0], ring.handles[SLOTS])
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
    let opened_tex0 = dev1
        .open_shared_resource1::<ID3D11Texture2D>(h_tex0, &IID_ID3D11TEXTURE2D)
        .unwrap();
    let opened_fence = dev5.open_shared_fence(h_fence).unwrap();
    let srv_desc: [u32; 6] = [91, 4, 0, 1, 0, 0];
    let _srv = d2
        .create_shader_resource_view_with_desc(&opened_tex0, &srv_desc)
        .expect("_SRGB SRV on typed _SRGB shared texture");
    drop(_srv);
    let start = Instant::now();
    while opened_fence.completed_value() < pub0.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    let px0 = d3d11::read_pixels(d2.as_raw(), d2_ctx.as_raw(), opened_tex0.as_raw(), w, h);
    let red = (px0[(h / 2 * w + w / 2) as usize] >> 16) & 0xff;
    assert!(
        (126..=130).contains(&red),
        "sRGB-encoded red channel expected ~0x80, got {red:#x}"
    );

    // ResizeBuffers(0, ...) preserves buffer_count=1 and format=91; ResizeBuffers(1, ..., 29, 0) switches to R8G8B8A8_UNORM_SRGB.
    drop(rtv1);
    drop(buf1);
    assert_eq!(swap.resize_buffers(0, 64, 32, 0, 0), S_OK);
    let got_desc1 = swap.get_desc1().unwrap();
    assert_eq!(
        (
            got_desc1.width,
            got_desc1.height,
            got_desc1.buffer_count,
            got_desc1.format
        ),
        (64, 32, 1, 91)
    );
    assert_eq!(swap.resize_buffers(1, 64, 32, 29, 0), S_OK);
    let got_desc1 = swap.get_desc1().unwrap();
    assert_eq!((got_desc1.buffer_count, got_desc1.format), (1, 29));

    capture::configure(false, None, None);
}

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
