use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11Texture2D, IDXGIFactory1,
};
use peerparty_base::com::{ComIid, ComPtr, IUnknown};

use super::com::test_com::{
    Barrier, D3d11Device1TestExt, D3d11Device5TestExt, D3d12CommandQueueTestExt,
    D3d12DescriptorHeapTestExt, D3d12DeviceTestExt2, D3d12GraphicsCommandListTestExt,
    ID3D11Device1, IDXGISwapChain4, IID_ID3D11TEXTURE2D, SwapChain4TestExt,
};
use super::com::{ComPtrExt, ID3D12Resource};
use super::*;
use crate::video::com::{
    self, D3d12DeviceExt, DxgiFactory4Ext, ID3D12Device, IDXGIFactory4, IID_ID3D12DEVICE,
    IID_IDXGIFACTORY1, IID_IDXGISWAPCHAIN3,
};

#[path = "tests_d3d11_extra.rs"]
mod d3d11_extra_tests;
#[path = "tests_d3d11.rs"]
mod d3d11_tests;

pub(super) fn sample_desc() -> SwapChainDesc1 {
    SwapChainDesc1 {
        width: 1280,
        height: 720,
        format: 87,
        stereo: 0,
        sample_count: 1,
        sample_quality: 0,
        buffer_usage: 0x20,
        buffer_count: 3,
        scaling: 0,
        swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        alpha_mode: 0,
        flags: 0,
    }
}

#[test]
fn env_var_opt_out_parsing() {
    assert!(is_virtual_swapchain_enabled_val(None));
    assert!(is_virtual_swapchain_enabled_val(Some("")));
    assert!(is_virtual_swapchain_enabled_val(Some("  ")));
    assert!(is_virtual_swapchain_enabled_val(Some("1")));
    assert!(is_virtual_swapchain_enabled_val(Some("true")));
    assert!(is_virtual_swapchain_enabled_val(Some("on")));
    assert!(!is_virtual_swapchain_enabled_val(Some("0")));
    assert!(!is_virtual_swapchain_enabled_val(Some("false")));
    assert!(!is_virtual_swapchain_enabled_val(Some("OFF")));
    assert!(!is_virtual_swapchain_enabled_val(Some(" no ")));
}

#[test]
fn eligibility_checks_flip_model_d3d12_descriptors() {
    let base = sample_desc();
    assert!(is_eligible_desc(&base, 0x1234, 1280, 720));

    for fmt in [10, 24, 28, 29, 87, 91] {
        let mut d = base;
        d.format = fmt;
        assert!(
            is_eligible_desc(&d, 0x1234, 1280, 720),
            "format {fmt} should be eligible"
        );
    }
    let mut bad_fmt = base;
    bad_fmt.format = 2; // R32G32B32A32_FLOAT
    assert!(!is_eligible_desc(&bad_fmt, 0x1234, 1280, 720));

    assert!(!is_eligible_desc(&base, 0, 1280, 720), "null hwnd rejected");
    assert!(
        !is_eligible_desc(&base, 0x1234, 0, 720),
        "zero width rejected"
    );
    assert!(
        !is_eligible_desc(&base, 0x1234, 1280, MAX_DIMENSION + 1),
        "oversized rejected"
    );
    for (w, h) in [
        (1, 1),
        (2, 2),
        (8, 8),
        (MIN_DIMENSION - 1, MIN_DIMENSION - 1),
        (1, 720),
        (1280, 1),
        (MIN_DIMENSION - 1, 720),
        (1280, MIN_DIMENSION - 1),
    ] {
        assert!(
            !is_eligible_desc(&base, 0x1234, w, h),
            "D3D12 rejects tiny {w}x{h} dummy/probe swapchain"
        );
        assert!(
            !is_eligible_d3d11_desc(&base, 0x1234, w, h),
            "D3D11 rejects tiny {w}x{h} dummy/probe swapchain"
        );
    }
    assert!(
        is_eligible_desc(&base, 0x1234, MIN_DIMENSION, MIN_DIMENSION),
        "D3D12 accepts MIN_DIMENSION boundary"
    );
    assert!(
        is_eligible_d3d11_desc(&base, 0x1234, MIN_DIMENSION, MIN_DIMENSION),
        "D3D11 accepts MIN_DIMENSION boundary"
    );

    let mut msaa = base;
    msaa.sample_count = 4;
    assert!(!is_eligible_desc(&msaa, 0x1234, 1280, 720));

    let mut stereo = base;
    stereo.stereo = 1;
    assert!(!is_eligible_desc(&stereo, 0x1234, 1280, 720));

    let mut legacy_effect = base;
    legacy_effect.swap_effect = 0; // DISCARD (bitblt)
    assert!(!is_eligible_desc(&legacy_effect, 0x1234, 1280, 720));

    let mut flip_seq = base;
    flip_seq.swap_effect = DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL;
    assert!(is_eligible_desc(&flip_seq, 0x1234, 1280, 720));

    for (count, ok) in [(1, false), (2, true), (3, true), (4, false)] {
        let mut d = base;
        d.buffer_count = count;
        assert_eq!(
            is_eligible_desc(&d, 0x1234, 1280, 720),
            ok,
            "buffer_count {count}"
        );
    }
}

#[test]
fn slot_rotation_respects_compositor_busy_state() {
    // Compositor not live -> unconditional round-robin.
    assert_eq!(
        pick_next_slot_excluding(0, 3, None, false, |_| true),
        Some(1)
    );
    assert_eq!(
        pick_next_slot_excluding(2, 3, None, false, |_| true),
        Some(0)
    );
    assert_eq!(
        pick_next_slot_excluding(0, 2, None, false, |_| true),
        Some(1)
    );
    assert_eq!(
        pick_next_slot_excluding(1, 2, None, false, |_| true),
        Some(0)
    );

    // 3-buffer swapchain with compositor live: skips busy slot and picks free 3rd slot.
    assert_eq!(
        pick_next_slot_excluding(0, 3, None, true, |s| s == 1),
        Some(2)
    );
    assert_eq!(
        pick_next_slot_excluding(1, 3, None, true, |s| s == 2),
        Some(0)
    );
    assert_eq!(
        pick_next_slot_excluding(0, 3, None, true, |_| false),
        Some(1)
    );
    assert_eq!(pick_next_slot_excluding(0, 3, None, true, |_| true), None);

    // 2-buffer swapchain with compositor live: returns None if the other slot is busy.
    assert_eq!(pick_next_slot_excluding(0, 2, None, true, |s| s == 1), None);
    assert_eq!(
        pick_next_slot_excluding(0, 2, None, true, |s| s == 0),
        Some(1)
    );
}

#[test]
fn com_vtable_layout_and_slot_offsets() {
    let ptr_sz = std::mem::size_of::<usize>();
    assert_eq!(std::mem::size_of::<SwapChain4Vtbl>(), 41 * ptr_sz);
    assert_eq!(std::mem::offset_of!(VirtualSwapChainCom, vtable), 0);
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, query_interface), 0);
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, add_ref), ptr_sz);
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, release), 2 * ptr_sz);
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, set_private_data),
        3 * ptr_sz
    );
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_parent), 6 * ptr_sz);
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_device), 7 * ptr_sz);
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, present), 8 * ptr_sz);
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_buffer), 9 * ptr_sz);
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, set_fullscreen_state),
        10 * ptr_sz
    );
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, get_fullscreen_state),
        11 * ptr_sz
    );
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_desc), 12 * ptr_sz);
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, resize_buffers),
        13 * ptr_sz
    );
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, get_containing_output),
        15 * ptr_sz
    );
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_desc1), 18 * ptr_sz);
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_hwnd), 20 * ptr_sz);
    assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, present1), 22 * ptr_sz);
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, get_frame_latency_waitable_object),
        33 * ptr_sz
    );
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, get_current_back_buffer_index),
        36 * ptr_sz
    );
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, check_color_space_support),
        37 * ptr_sz
    );
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, set_color_space1),
        38 * ptr_sz
    );
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, resize_buffers1),
        39 * ptr_sz
    );
    assert_eq!(
        std::mem::offset_of!(SwapChain4Vtbl, set_hdr_meta_data),
        40 * ptr_sz
    );
}

#[test]
fn com_refcount_qi_and_private_data_lifecycle() {
    let inner = VirtualSwapChainInner {
        factory: None,
        device: None,
        backend: Backend::D3d12 {
            queue: None,
            ring: None,
            overlay: None,
        },
        hwnd: 0xDEAD_BEEF,
        desc: sample_desc(),
        fs_desc: FullscreenDesc {
            refresh_num: 60,
            refresh_den: 1,
            scanline: 0,
            scaling: 0,
            windowed: 1,
        },
        want_fullscreen: false,
        color_space: COLOR_SPACE_SRGB,
        background_color: [0.0, 0.0, 0.0, 1.0],
        rotation: DXGI_MODE_ROTATION_IDENTITY,
        source_size: (1280, 720),
        max_frame_latency: 1,
        matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        waitable_sem: std::ptr::null_mut(),
        slot_event: std::ptr::null_mut(),
        reported_epoch: 0,
        current_slot: 0,
        present_count: 0,
        last_vsync_at: None,
        private_data: Vec::new(),
    };
    let ptr = Box::into_raw(Box::new(VirtualSwapChainCom {
        vtable: &VTABLE,
        refcount: AtomicU32::new(1),
        inner: Mutex::new("video.virtual_swapchain.test", inner),
    })) as usize;
    register_active(ptr);
    // SAFETY: `ptr` was just allocated with refcount 1 via `Box::into_raw`.
    let swap = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(ptr) }.unwrap();

    // QueryInterface across all supported swapchain interfaces.
    for iid in [
        IID_IUNKNOWN,
        IID_IDXGIOBJECT,
        IID_IDXGIDEVICESUBOBJECT,
        IID_IDXGISWAPCHAIN,
        IID_IDXGISWAPCHAIN1,
        IID_IDXGISWAPCHAIN2,
        IID_IDXGISWAPCHAIN3,
        IID_IDXGISWAPCHAIN4,
    ] {
        let mut out = 0usize;
        assert_eq!(swap.query_raw(&iid, &mut out), S_OK);
        assert_eq!(out, ptr);
        // SAFETY: `query_raw` incremented refcount and returned `out`.
        drop(unsafe { ComPtr::<IUnknown>::from_raw(out) }.unwrap());
    }
    // Unsupported IID returns E_NOINTERFACE and nulls out pointer.
    let mut bogus = 0x1234usize;
    assert_eq!(swap.query_raw(&IID_ID3D12DEVICE, &mut bogus), E_NOINTERFACE);
    assert_eq!(bogus, 0);

    // Private data set / query size / short buffer / full read / clear.
    let key = Guid(0x11223344, 0x5566, 0x7788, [1, 2, 3, 4, 5, 6, 7, 8]);
    let payload = b"peerparty-vsc";
    assert_eq!(swap.set_private_data(&key, payload), S_OK);
    let mut sz = 0u32;
    assert_eq!(
        swap.get_private_data(&key, &mut sz, std::ptr::null_mut()),
        S_OK
    );
    assert_eq!(sz as usize, payload.len());
    let mut small = [0u8; 4];
    let mut small_sz = small.len() as u32;
    assert_eq!(
        swap.get_private_data(&key, &mut small_sz, small.as_mut_ptr().cast()),
        DXGI_ERROR_MORE_DATA
    );
    assert_eq!(small_sz as usize, payload.len());
    let mut buf = vec![0u8; payload.len()];
    let mut buf_sz = buf.len() as u32;
    assert_eq!(
        swap.get_private_data(&key, &mut buf_sz, buf.as_mut_ptr().cast()),
        S_OK
    );
    assert_eq!(buf.as_slice(), payload);
    assert_eq!(swap.set_private_data(&key, &[]), S_OK);
    assert_eq!(
        swap.get_private_data(&key, &mut buf_sz, std::ptr::null_mut()),
        DXGI_ERROR_NOT_FOUND
    );

    // Metadata round-trips (bg color, rotation, source size, max latency, matrix, hwnd).
    let bg = [0.1f32, 0.2, 0.3, 1.0];
    assert_eq!(swap.set_background_color(&bg), S_OK);
    assert_eq!(swap.get_background_color(), Ok(bg));

    assert_eq!(swap.set_rotation(2), S_OK);
    assert_eq!(swap.get_rotation(), Ok(2));

    assert_eq!(swap.set_source_size(640, 360), S_OK);
    assert_eq!(swap.get_source_size(), Ok((640, 360)));

    assert_eq!(swap.set_maximum_frame_latency(2), S_OK);
    assert_eq!(swap.get_maximum_frame_latency(), Ok(2));

    let mat = [2.0f32, 0.0, 0.0, 2.0, 10.0, 20.0];
    assert_eq!(swap.set_matrix_transform(&mat), S_OK);
    assert_eq!(swap.get_matrix_transform(), Ok(mat));

    assert_eq!(swap.get_hwnd(), Ok(0xDEAD_BEEF));

    // Final Release destroys the COM object and removes it from ACTIVE.
    drop(swap);
    assert!(!crate::sys::lock(&ACTIVE).contains(&ptr));
}

#[test]
fn d3d12_virtual_swapchain_zero_copy_present_resize_and_waitable() {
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
    let f4 = factory.query::<IDXGIFactory4>().unwrap();
    let adapter = f4.enum_warp_adapter().unwrap();
    let d3d12 = com::load("d3d12.dll");
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    // SAFETY: `D3D12CreateDevice` exported by `d3d12.dll` matches `Create12`.
    let c12: Create12 =
        unsafe { std::mem::transmute(com::proc(d3d12, c"D3D12CreateDevice").unwrap()) };
    let mut dev_raw = 0usize;
    // SAFETY: `adapter` is valid and `dev_raw` is a valid out-pointer.
    assert!(unsafe { c12(adapter.as_raw(), 0xb000, &IID_ID3D12DEVICE, &mut dev_raw) } >= 0);
    // SAFETY: `D3D12CreateDevice` returned an owned `ID3D12Device` pointer.
    let dev = unsafe { ComPtr::<ID3D12Device>::from_raw(dev_raw) }.unwrap();
    let queue = dev.create_command_queue(&[0u32; 4]).unwrap();
    let win = com::HiddenWindow::new().unwrap();

    let (w, h) = (32u32, 16u32);
    let desc1 = SwapChainDesc1 {
        width: w,
        height: h,
        format: 87,
        stereo: 0,
        sample_count: 1,
        sample_quality: 0,
        buffer_usage: 0x20,
        buffer_count: 3,
        scaling: 0,
        swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        alpha_mode: 0,
        flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    };
    // SAFETY: `factory`, `queue`, `win`, and `desc1` are valid live test objects.
    let (swap_raw, rw, rh) = unsafe {
        try_create_for_hwnd(
            factory.as_raw(),
            queue.as_raw(),
            win.0 as usize,
            &desc1,
            None,
            true,
        )
    }
    .expect("virtual DXGI swapchain created on WARP");
    // SAFETY: `try_create_for_hwnd` returned an owned `IDXGISwapChain4` pointer.
    let swap = unsafe { ComPtr::<IDXGISwapChain4>::from_raw(swap_raw) }.unwrap();
    assert_eq!((rw, rh), (w, h));
    assert_eq!(
        swap.get_current_back_buffer_index(),
        0,
        "starts at backbuffer 0"
    );

    // Waitable object is immediately signaled for frame 0 and is a duplicated handle.
    let wait_h = swap.get_frame_latency_waitable_object();
    assert!(!wait_h.is_null());
    // Raising max frame latency releases the delta; lowering it must not drain existing
    // semaphore tokens (matches Windows DXGI and prevents deadlocking callers that waited
    // before lowering latency).
    assert_eq!(swap.set_maximum_frame_latency(2), S_OK);
    // SAFETY: `wait_h` is a valid duplicated semaphore handle returned by the swapchain.
    assert_eq!(unsafe { WaitForSingleObject(wait_h, 100) }, 0);
    assert_eq!(swap.set_maximum_frame_latency(1), S_OK);
    // The remaining credit must still be signaled after lowering max latency from 2 to 1.
    // SAFETY: `wait_h` is a valid semaphore handle.
    assert_eq!(unsafe { WaitForSingleObject(wait_h, 0) }, 0);
    // Both credits (initial 1 + delta 1) are now consumed.
    // SAFETY: `wait_h` is a valid semaphore handle.
    assert_ne!(unsafe { WaitForSingleObject(wait_h, 0) }, 0);
    // Raising latency again from 1 -> 2 releases 1 fresh credit.
    assert_eq!(swap.set_maximum_frame_latency(2), S_OK);
    // SAFETY: `wait_h` is a valid semaphore handle.
    assert_eq!(unsafe { WaitForSingleObject(wait_h, 0) }, 0);
    // SAFETY: `wait_h` is a valid semaphore handle.
    assert_ne!(unsafe { WaitForSingleObject(wait_h, 0) }, 0);
    assert_eq!(swap.set_maximum_frame_latency(1), S_OK);
    // SAFETY: Closing our duplicated semaphore handle.
    unsafe { CloseHandle(wait_h) };

    // DXGI_PRESENT_TEST must not advance backbuffer index or present count.
    assert_eq!(swap.present(0, DXGI_PRESENT_TEST), S_OK);
    assert_eq!(swap.get_current_back_buffer_index(), 0);
    assert_eq!(swap.get_last_present_count(), Ok(0));

    // Render red directly into GetBuffer(0) and Present(0, 0) with zero CopyResource.
    let buf0 = swap
        .get_buffer::<ID3D12Resource>(0, &ID3D12Resource::IID)
        .unwrap();

    let rtv_heap = dev.create_descriptor_heap(&[2u32, 1, 0, 0]).unwrap();
    let rtv_handle = rtv_heap.cpu_handle_start();
    dev.create_render_target_view(&buf0, rtv_handle);

    let alloc = dev.create_command_allocator(0).unwrap();
    let list = dev.create_graphics_command_list(0, 0, &alloc).unwrap();
    let to_rt = Barrier {
        kind: 0,
        flags: 0,
        resource: buf0.as_raw(),
        subresource: 0xffff_ffff,
        before: 0,
        after: 0x4,
    };
    let to_present = Barrier {
        kind: 0,
        flags: 0,
        resource: buf0.as_raw(),
        subresource: 0xffff_ffff,
        before: 0x4,
        after: 0,
    };
    list.resource_barrier(1, &to_rt);
    list.clear_render_target_view(rtv_handle, &[1.0f32, 0.0, 0.0, 1.0]);
    list.resource_barrier(1, &to_present);
    assert!(list.close() >= 0);
    queue.execute_command_list(&list);

    assert_eq!(swap.present(0, 0), S_OK);
    assert_eq!(
        swap.get_current_back_buffer_index(),
        1,
        "rotated to backbuffer 1"
    );
    assert_eq!(swap.get_last_present_count(), Ok(1));

    let pub_frame = capture::published().expect("zero-copy frame published");
    assert_eq!((pub_frame.slot, pub_frame.ready), (0, 1));

    // Open the shared backbuffer + content fence on a separate D3D11 WARP device.
    let (tex_handle, fence_handle) = {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d12 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D12 backend");
        };
        (ring.handles[0], ring.handles[SLOTS])
    };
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
    let (mut d11_raw, mut d11_ctx_raw, mut fl) = (0usize, 0usize, 0u32);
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
                &mut d11_raw,
                &mut fl,
                &mut d11_ctx_raw,
            )
        } >= 0
    );
    // SAFETY: `D3D11CreateDevice` returned owned device and context pointers.
    let d11 = unsafe { ComPtr::<ID3D11Device>::from_raw(d11_raw) }.unwrap();
    // SAFETY: `D3D11CreateDevice` returned an owned `ID3D11DeviceContext` pointer.
    let d11_ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(d11_ctx_raw) }.unwrap();
    let dev1 = d11.query::<ID3D11Device1>().unwrap();
    let opened_tex = dev1
        .open_shared_resource1::<ID3D11Texture2D>(tex_handle, &IID_ID3D11TEXTURE2D)
        .expect("OpenSharedResource1");
    let dev5 = d11.query::<ID3D11Device5>().unwrap();
    let opened_fence = dev5.open_shared_fence(fence_handle).unwrap();
    let start = Instant::now();
    while opened_fence.completed_value() < pub_frame.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(opened_fence.completed_value() >= pub_frame.ready);
    let px =
        super::super::d3d11::read_pixels(d11.as_raw(), d11_ctx.as_raw(), opened_tex.as_raw(), w, h);
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff0000,
        "zero-copy red pixel arrived"
    );

    // ResizeBuffers resets slot to 0 and updates dimensions/format.
    drop(buf0);
    assert_eq!(swap.resize_buffers(3, 64, 32, 24, 0), S_OK);
    assert_eq!(swap.get_current_back_buffer_index(), 0);
    let got_desc = swap.get_desc1().unwrap();
    assert_eq!(
        (got_desc.width, got_desc.height, got_desc.format),
        (64, 32, 24)
    );

    // HDR10 color space check & set on R10G10B10A2_UNORM (24).
    assert_eq!(
        swap.check_color_space_support(COLOR_SPACE_HDR10),
        Ok(DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT)
    );
    assert_eq!(swap.set_color_space1(COLOR_SPACE_HDR10), S_OK);

    // Resizing from HDR10 (24) to SDR (87) resets color_space to sRGB, and to fp16 (10)
    // resets to scRGB; zero buffer_count/format preserves current values.
    assert_eq!(swap.resize_buffers(0, 64, 32, 87, 0), S_OK);
    {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        assert_eq!(inner.color_space, COLOR_SPACE_SRGB);
        assert_eq!(inner.desc.buffer_count, 3);
    }
    assert_eq!(swap.resize_buffers(0, 64, 32, 10, 0), S_OK);
    {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        assert_eq!(inner.color_space, COLOR_SPACE_SCRGB);
    }
    assert_eq!(swap.resize_buffers(0, 64, 32, 0, 0), S_OK);
    {
        // SAFETY: `swap` is a live `VirtualSwapChainCom` owned by this test.
        let com_ref = unsafe { &*(swap.as_raw() as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        assert_eq!(inner.desc.format, 10);
        assert_eq!(inner.color_space, COLOR_SPACE_SCRGB);
    }

    // Fullscreen state round-trip.
    assert_eq!(swap.set_fullscreen_state(1, 0), S_OK);
    let mut is_fs = 0i32;
    assert_eq!(
        swap.get_fullscreen_state(&mut is_fs, std::ptr::null_mut()),
        S_OK
    );
    assert_eq!(is_fs, 1);

    capture::configure(false, None, None);
}

#[test]
fn eligibility_checks_d3d11_formats_bitblt_and_cached_slot_rotation() {
    for fmt in [10, 24, 28, 29, 87, 91] {
        assert!(
            is_supported_format(fmt),
            "D3D11 format {fmt} should be eligible"
        );
    }
    for fmt in [0, 2] {
        assert!(
            !is_supported_format(fmt),
            "D3D11 format {fmt} should fall back"
        );
    }

    // D3D11 allows BitBlt DISCARD/SEQUENTIAL with buffer_count 1..=SLOTS and _SRGB formats,
    // while D3D12 still strictly requires flip-model with buffer_count 2..=SLOTS.
    let base = sample_desc();
    for effect in [DXGI_SWAP_EFFECT_DISCARD, DXGI_SWAP_EFFECT_SEQUENTIAL] {
        for (count, d11_ok) in [(0, false), (1, true), (2, true), (3, true), (4, false)] {
            for fmt in [28, 29, 87, 91] {
                let mut d = base;
                d.swap_effect = effect;
                d.buffer_count = count;
                d.format = fmt;
                assert!(
                    !is_eligible_desc(&d, 0x1234, 1280, 720),
                    "D3D12 rejects BitBlt effect={effect}"
                );
                assert_eq!(
                    is_eligible_d3d11_desc(&d, 0x1234, 1280, 720),
                    d11_ok,
                    "D3D11 BitBlt effect={effect} count={count} fmt={fmt}"
                );
            }
        }
    }
    // Flip-model on D3D11 still requires >= 2 buffers (matches DXGI spec).
    for effect in [
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        DXGI_SWAP_EFFECT_FLIP_DISCARD,
    ] {
        let mut d = base;
        d.swap_effect = effect;
        d.buffer_count = 1;
        assert!(!is_eligible_d3d11_desc(&d, 0x1234, 1280, 720));
        d.buffer_count = 2;
        assert!(is_eligible_d3d11_desc(&d, 0x1234, 1280, 720));
    }
    let mut unknown_effect = base;
    unknown_effect.swap_effect = 2;
    assert!(!is_eligible_d3d11_desc(&unknown_effect, 0x1234, 1280, 720));

    // Copy-out and zero-copy rotation pool rules for D3D11 swap effects.
    assert!(!d3d11_needs_copy_out(DXGI_SWAP_EFFECT_DISCARD, true, false));
    assert!(d3d11_needs_copy_out(DXGI_SWAP_EFFECT_DISCARD, false, false));
    assert!(d3d11_needs_copy_out(DXGI_SWAP_EFFECT_DISCARD, true, true));
    assert!(
        d3d11_needs_copy_out(DXGI_SWAP_EFFECT_SEQUENTIAL, true, false),
        "SEQUENTIAL always copies out to preserve buffer 0"
    );
    assert!(d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_SEQUENTIAL,
        false,
        false
    ));
    assert!(!d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_FLIP_DISCARD,
        true,
        false
    ));
    assert!(d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_FLIP_DISCARD,
        false,
        false
    ));
    assert!(d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_FLIP_DISCARD,
        true,
        true
    ));
    assert!(!d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        true,
        false
    ));
    assert!(d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        false,
        false
    ));
    assert!(d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        true,
        true
    ));
    // Once cached-RTV mode latches, GetBuffer(0) stays pinned to last_returned_slot.
    assert_eq!(d3d11_get_buffer_slot(1, 0, false), 1);
    assert_eq!(d3d11_get_buffer_slot(1, 0, true), 0);
    assert_eq!(d3d11_get_buffer_slot(0, 2, true), 2);
    assert_eq!(d3d11_zero_copy_pool(DXGI_SWAP_EFFECT_DISCARD, 1), SLOTS);
    assert_eq!(d3d11_zero_copy_pool(DXGI_SWAP_EFFECT_DISCARD, 2), SLOTS);
    assert_eq!(d3d11_zero_copy_pool(DXGI_SWAP_EFFECT_FLIP_DISCARD, 2), 2);
    assert_eq!(d3d11_zero_copy_pool(DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, 3), 3);

    // Excluding cached slot 0 in a 3-slot ring ping-pongs strictly between slots 1 and 2.
    assert_eq!(
        pick_next_slot_excluding(0, SLOTS, Some(0), false, |_| false),
        Some(1)
    );
    assert_eq!(
        pick_next_slot_excluding(1, SLOTS, Some(0), false, |_| false),
        Some(2)
    );
    assert_eq!(
        pick_next_slot_excluding(2, SLOTS, Some(0), false, |_| false),
        Some(1)
    );
    assert_eq!(
        pick_next_slot_excluding(1, SLOTS, Some(0), true, |s| s == 2),
        None
    );
    assert_eq!(
        pick_next_slot_excluding(1, SLOTS, Some(0), true, |s| s == 0),
        Some(2)
    );

    // DXGI_USAGE_UNORDERED_ACCESS is 1 << (6 + 4) = 0x400 (0x80 is DXGI_USAGE_SHARED).
    assert_eq!(DXGI_USAGE_UNORDERED_ACCESS, 0x400);

    // Cached-RTV copy target avoids excluded slot and busy compositor slots.
    assert_eq!(pick_cached_copy_slot(1, 0, true, |_| false), 1);
    assert_eq!(pick_cached_copy_slot(1, 0, true, |s| s == 1), 2);
    assert_eq!(pick_cached_copy_slot(0, 0, true, |s| s == 1), 2);
    assert_eq!(pick_cached_copy_slot(2, 2, false, |_| false), 0);
    assert_eq!(pick_cached_copy_slot(1, 0, true, |_| true), 1);
}
