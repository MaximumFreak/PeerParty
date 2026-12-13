use std::ffi::c_void;

use super::*;
use crate::video::com::{
    self, IID_ID3D11DEVICE5, IID_ID3D11DEVICECONTEXT4, IID_ID3D11FENCE, IID_ID3D12RESOURCE,
    IID_IDXGISWAPCHAIN3, Texture2dDesc,
};

fn sample_desc() -> SwapChainDesc1 {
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
    assert_eq!(pick_next_slot(0, 3, false, |_| true), Some(1));
    assert_eq!(pick_next_slot(2, 3, false, |_| true), Some(0));
    assert_eq!(pick_next_slot(0, 2, false, |_| true), Some(1));
    assert_eq!(pick_next_slot(1, 2, false, |_| true), Some(0));

    // 3-buffer swapchain with compositor live: skips busy slot and picks free 3rd slot.
    assert_eq!(pick_next_slot(0, 3, true, |s| s == 1), Some(2));
    assert_eq!(pick_next_slot(1, 3, true, |s| s == 2), Some(0));
    assert_eq!(pick_next_slot(0, 3, true, |_| false), Some(1));
    assert_eq!(pick_next_slot(0, 3, true, |_| true), None);

    // 2-buffer swapchain with compositor live: returns None if the other slot is busy.
    assert_eq!(pick_next_slot(0, 2, true, |s| s == 1), None);
    assert_eq!(pick_next_slot(0, 2, true, |s| s == 0), Some(1));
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
        factory: 0,
        device: 0,
        backend: Backend::D3d12 {
            queue: 0,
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
        assert_eq!(
            vcall!(ptr, 0, fn(*const Guid, *mut usize) -> i32, &iid, &mut out),
            S_OK
        );
        assert_eq!(out, ptr);
        assert_eq!(vcall!(out, 2, fn() -> u32), 1);
    }
    // Unsupported IID returns E_NOINTERFACE and nulls out pointer.
    let mut bogus = 0x1234usize;
    assert_eq!(
        vcall!(
            ptr,
            0,
            fn(*const Guid, *mut usize) -> i32,
            &IID_ID3D12DEVICE,
            &mut bogus
        ),
        E_NOINTERFACE
    );
    assert_eq!(bogus, 0);

    // Private data set / query size / short buffer / full read / clear.
    let key = Guid(0x11223344, 0x5566, 0x7788, [1, 2, 3, 4, 5, 6, 7, 8]);
    let payload = b"peerparty-vsc";
    assert_eq!(
        vcall!(
            ptr,
            3,
            fn(*const Guid, u32, *const c_void) -> i32,
            &key,
            payload.len() as u32,
            payload.as_ptr().cast()
        ),
        S_OK
    );
    let mut sz = 0u32;
    assert_eq!(
        vcall!(
            ptr,
            5,
            fn(*const Guid, *mut u32, *mut c_void) -> i32,
            &key,
            &mut sz,
            std::ptr::null_mut()
        ),
        S_OK
    );
    assert_eq!(sz as usize, payload.len());
    let mut small = [0u8; 4];
    let mut small_sz = small.len() as u32;
    assert_eq!(
        vcall!(
            ptr,
            5,
            fn(*const Guid, *mut u32, *mut c_void) -> i32,
            &key,
            &mut small_sz,
            small.as_mut_ptr().cast()
        ),
        DXGI_ERROR_MORE_DATA
    );
    assert_eq!(small_sz as usize, payload.len());
    let mut buf = vec![0u8; payload.len()];
    let mut buf_sz = buf.len() as u32;
    assert_eq!(
        vcall!(
            ptr,
            5,
            fn(*const Guid, *mut u32, *mut c_void) -> i32,
            &key,
            &mut buf_sz,
            buf.as_mut_ptr().cast()
        ),
        S_OK
    );
    assert_eq!(buf.as_slice(), payload);
    assert_eq!(
        vcall!(
            ptr,
            3,
            fn(*const Guid, u32, *const c_void) -> i32,
            &key,
            0,
            std::ptr::null()
        ),
        S_OK
    );
    assert_eq!(
        vcall!(
            ptr,
            5,
            fn(*const Guid, *mut u32, *mut c_void) -> i32,
            &key,
            &mut buf_sz,
            std::ptr::null_mut()
        ),
        DXGI_ERROR_NOT_FOUND
    );

    // Metadata round-trips (bg color, rotation, source size, max latency, matrix, hwnd).
    let bg = [0.1f32, 0.2, 0.3, 1.0];
    let mut bg_out = [0.0f32; 4];
    assert_eq!(vcall!(ptr, 25, fn(*const [f32; 4]) -> i32, &bg), S_OK);
    assert_eq!(vcall!(ptr, 26, fn(*mut [f32; 4]) -> i32, &mut bg_out), S_OK);
    assert_eq!(bg_out, bg);

    let mut rot = 0u32;
    assert_eq!(vcall!(ptr, 27, fn(u32) -> i32, 2), S_OK);
    assert_eq!(vcall!(ptr, 28, fn(*mut u32) -> i32, &mut rot), S_OK);
    assert_eq!(rot, 2);

    let (mut sw, mut sh) = (0u32, 0u32);
    assert_eq!(vcall!(ptr, 29, fn(u32, u32) -> i32, 640, 360), S_OK);
    assert_eq!(
        vcall!(ptr, 30, fn(*mut u32, *mut u32) -> i32, &mut sw, &mut sh),
        S_OK
    );
    assert_eq!((sw, sh), (640, 360));

    let mut lat = 0u32;
    assert_eq!(vcall!(ptr, 31, fn(u32) -> i32, 2), S_OK);
    assert_eq!(vcall!(ptr, 32, fn(*mut u32) -> i32, &mut lat), S_OK);
    assert_eq!(lat, 2);

    let mat = [2.0f32, 0.0, 0.0, 2.0, 10.0, 20.0];
    let mut mat_out = [0.0f32; 6];
    assert_eq!(vcall!(ptr, 34, fn(*const [f32; 6]) -> i32, &mat), S_OK);
    assert_eq!(
        vcall!(ptr, 35, fn(*mut [f32; 6]) -> i32, &mut mat_out),
        S_OK
    );
    assert_eq!(mat_out, mat);

    let mut hwnd = 0usize;
    assert_eq!(vcall!(ptr, 20, fn(*mut usize) -> i32, &mut hwnd), S_OK);
    assert_eq!(hwnd, 0xDEAD_BEEF);

    // Final Release destroys the COM object and removes it from ACTIVE.
    assert_eq!(vcall!(ptr, 2, fn() -> u32), 0);
    assert!(!crate::sys::lock(&ACTIVE).contains(&ptr));
}

#[test]
fn d3d12_virtual_swapchain_zero_copy_present_resize_and_waitable() {
    const IID_IDXGIFACTORY4: Guid = Guid(
        0x1bc6ea02,
        0xef36,
        0x464f,
        [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
    );
    const IID_IDXGIADAPTER: Guid = Guid(
        0x2411e7e1,
        0x12ac,
        0x4ccf,
        [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
    );
    const IID_ID3D12DESCRIPTORHEAP: Guid = Guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    );
    const IID_ID3D12COMMANDALLOCATOR: Guid = Guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    );
    const IID_ID3D12GRAPHICSCOMMANDLIST: Guid = Guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    );

    let _turn = crate::sys::lock(&capture::tests::SERIAL);
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory = 0usize;
    assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);
    let f4 = com::query(factory, &IID_IDXGIFACTORY4);
    let mut adapter = 0usize;
    assert!(
        vcall!(
            f4,
            27,
            fn(*const Guid, *mut usize) -> i32,
            &IID_IDXGIADAPTER,
            &mut adapter
        ) >= 0
    );
    let d3d12 = com::load("d3d12.dll");
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    let c12: Create12 =
        unsafe { std::mem::transmute(com::proc(d3d12, c"D3D12CreateDevice").unwrap()) };
    let mut dev = 0usize;
    assert!(unsafe { c12(adapter, 0xb000, &IID_ID3D12DEVICE, &mut dev) } >= 0);
    let mut queue = 0usize;
    assert!(
        vcall!(
            dev,
            8,
            fn(*const u32, *const Guid, *mut usize) -> i32,
            [0u32; 4].as_ptr(),
            &IID_ID3D12COMMANDQUEUE,
            &mut queue
        ) >= 0
    );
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
    let (swap, rw, rh) =
        unsafe { try_create_for_hwnd(factory, queue, win.0 as usize, &desc1, None, true) }
            .expect("virtual DXGI swapchain created on WARP");
    assert_eq!((rw, rh), (w, h));
    assert_eq!(vcall!(swap, 36, fn() -> u32), 0, "starts at backbuffer 0");

    // Waitable object is immediately signaled for frame 0 and is a duplicated handle.
    let wait_h = vcall!(swap, 33, fn() -> HANDLE);
    assert!(!wait_h.is_null());
    // Increasing then decreasing max frame latency drains extra semaphore tokens.
    assert_eq!(vcall!(swap, 31, fn(u32) -> i32, 3), S_OK);
    assert_eq!(vcall!(swap, 31, fn(u32) -> i32, 1), S_OK);
    assert_eq!(unsafe { WaitForSingleObject(wait_h, 100) }, 0);
    // Only 1 token should have been available after draining back to latency 1.
    assert_ne!(unsafe { WaitForSingleObject(wait_h, 0) }, 0);
    unsafe { CloseHandle(wait_h) };

    // DXGI_PRESENT_TEST must not advance backbuffer index or present count.
    assert_eq!(
        vcall!(swap, 8, fn(u32, u32) -> i32, 0, DXGI_PRESENT_TEST),
        S_OK
    );
    assert_eq!(vcall!(swap, 36, fn() -> u32), 0);
    let mut test_cnt = 99u32;
    assert_eq!(vcall!(swap, 17, fn(*mut u32) -> i32, &mut test_cnt), S_OK);
    assert_eq!(test_cnt, 0);

    // Render red directly into GetBuffer(0) and Present(0, 0) with zero CopyResource.
    let mut buf0 = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &IID_ID3D12RESOURCE,
            &mut buf0
        ),
        S_OK
    );
    assert_ne!(buf0, 0);

    let mut rtv_heap = 0usize;
    assert!(
        vcall!(
            dev,
            14,
            fn(*const u32, *const Guid, *mut usize) -> i32,
            [2u32, 1, 0, 0].as_ptr(),
            &IID_ID3D12DESCRIPTORHEAP,
            &mut rtv_heap
        ) >= 0
    );
    let mut rtv_handle = 0usize;
    vcall!(rtv_heap, 9, fn(*mut usize) -> *mut usize, &mut rtv_handle);
    vcall!(dev, 20, fn(usize, usize, usize) -> (), buf0, 0, rtv_handle);

    let (mut alloc, mut list) = (0usize, 0usize);
    assert!(
        vcall!(
            dev,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &IID_ID3D12COMMANDALLOCATOR,
            &mut alloc
        ) >= 0
    );
    assert!(
        vcall!(
            dev,
            12,
            fn(u32, u32, usize, usize, *const Guid, *mut usize) -> i32,
            0,
            0,
            alloc,
            0,
            &IID_ID3D12GRAPHICSCOMMANDLIST,
            &mut list
        ) >= 0
    );
    #[repr(C)]
    struct Barrier {
        kind: u32,
        flags: u32,
        resource: usize,
        subresource: u32,
        before: u32,
        after: u32,
    }
    let to_rt = Barrier {
        kind: 0,
        flags: 0,
        resource: buf0,
        subresource: 0xffff_ffff,
        before: 0,
        after: 0x4,
    };
    let to_present = Barrier {
        kind: 0,
        flags: 0,
        resource: buf0,
        subresource: 0xffff_ffff,
        before: 0x4,
        after: 0,
    };
    vcall!(list, 26, fn(u32, *const Barrier) -> (), 1, &to_rt);
    vcall!(
        list,
        48,
        fn(usize, *const f32, u32, usize) -> (),
        rtv_handle,
        [1.0f32, 0.0, 0.0, 1.0].as_ptr(),
        0,
        0
    );
    vcall!(list, 26, fn(u32, *const Barrier) -> (), 1, &to_present);
    assert!(vcall!(list, 9, fn() -> i32) >= 0);
    vcall!(queue, 10, fn(u32, *const usize) -> (), 1, &list);

    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    assert_eq!(vcall!(swap, 36, fn() -> u32), 1, "rotated to backbuffer 1");
    let mut present_cnt = 0u32;
    assert_eq!(
        vcall!(swap, 17, fn(*mut u32) -> i32, &mut present_cnt),
        S_OK
    );
    assert_eq!(present_cnt, 1);

    let pub_frame = capture::published().expect("zero-copy frame published");
    assert_eq!((pub_frame.slot, pub_frame.ready), (0, 1));

    // Open the shared backbuffer + content fence on a separate D3D11 WARP device.
    let (tex_handle, fence_handle) = {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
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
    let c11: Create11 =
        unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
    let (mut d11, mut d11_ctx, mut fl) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
                0,
                5,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut d11,
                &mut fl,
                &mut d11_ctx,
            )
        } >= 0
    );
    let dev1 = com::query(d11, &com::IID_ID3D11DEVICE1);
    let mut opened_tex = 0usize;
    let hr = vcall!(
        dev1,
        48,
        fn(HANDLE, *const Guid, *mut usize) -> i32,
        tex_handle,
        &com::IID_ID3D11TEXTURE2D,
        &mut opened_tex
    );
    assert!(hr >= 0 && opened_tex != 0, "OpenSharedResource1 {hr:#x}");
    let dev5 = com::query(d11, &com::IID_ID3D11DEVICE5);
    let mut opened_fence = 0usize;
    assert!(
        vcall!(
            dev5,
            67,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            fence_handle,
            &com::IID_ID3D11FENCE,
            &mut opened_fence
        ) >= 0
    );
    let start = Instant::now();
    while vcall!(opened_fence, 8, fn() -> u64) < pub_frame.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(vcall!(opened_fence, 8, fn() -> u64) >= pub_frame.ready);
    let px = super::super::d3d11::read_pixels(d11, d11_ctx, opened_tex, w, h);
    assert_eq!(
        px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff0000,
        "zero-copy red pixel arrived"
    );

    // ResizeBuffers resets slot to 0 and updates dimensions/format.
    release(buf0);
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            3,
            64,
            32,
            24,
            0
        ),
        S_OK
    );
    assert_eq!(vcall!(swap, 36, fn() -> u32), 0);
    let mut got_desc = SwapChainDesc1::default();
    assert_eq!(
        vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc),
        S_OK
    );
    assert_eq!(
        (got_desc.width, got_desc.height, got_desc.format),
        (64, 32, 24)
    );

    // HDR10 color space check & set on R10G10B10A2_UNORM (24).
    let mut cs_support = 0u32;
    assert_eq!(
        vcall!(
            swap,
            37,
            fn(u32, *mut u32) -> i32,
            COLOR_SPACE_HDR10,
            &mut cs_support
        ),
        S_OK
    );
    assert_eq!(cs_support, DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT);
    assert_eq!(vcall!(swap, 38, fn(u32) -> i32, COLOR_SPACE_HDR10), S_OK);

    // Resizing from HDR10 (24) to SDR (87) resets color_space to sRGB, and to fp16 (10)
    // resets to scRGB; zero buffer_count/format preserves current values.
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            0,
            64,
            32,
            87,
            0
        ),
        S_OK
    );
    {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        assert_eq!(inner.color_space, COLOR_SPACE_SRGB);
        assert_eq!(inner.desc.buffer_count, 3);
    }
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            0,
            64,
            32,
            10,
            0
        ),
        S_OK
    );
    {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        assert_eq!(inner.color_space, COLOR_SPACE_SCRGB);
    }
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            0,
            64,
            32,
            0,
            0
        ),
        S_OK
    );
    {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        assert_eq!(inner.desc.format, 10);
        assert_eq!(inner.color_space, COLOR_SPACE_SCRGB);
    }

    // Fullscreen state round-trip.
    assert_eq!(vcall!(swap, 10, fn(i32, usize) -> i32, 1, 0), S_OK);
    let mut is_fs = 0i32;
    assert_eq!(
        vcall!(
            swap,
            11,
            fn(*mut i32, *mut usize) -> i32,
            &mut is_fs,
            std::ptr::null_mut()
        ),
        S_OK
    );
    assert_eq!(is_fs, 1);

    capture::configure(false, None, None);
    for o in [
        opened_fence,
        dev5,
        opened_tex,
        dev1,
        d11_ctx,
        d11,
        list,
        alloc,
        rtv_heap,
        swap,
        queue,
        dev,
        adapter,
        f4,
        factory,
    ] {
        release(o);
    }
}

#[test]
fn eligibility_checks_d3d11_formats_bitblt_and_cached_slot_rotation() {
    for fmt in [10, 24, 28, 29, 87, 91] {
        assert!(
            is_supported_d3d11_format(fmt),
            "D3D11 format {fmt} should be eligible"
        );
    }
    for fmt in [0, 2] {
        assert!(
            !is_supported_d3d11_format(fmt),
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
    assert!(!d3d11_needs_copy_out(DXGI_SWAP_EFFECT_DISCARD, true));
    assert!(d3d11_needs_copy_out(DXGI_SWAP_EFFECT_DISCARD, false));
    assert!(
        d3d11_needs_copy_out(DXGI_SWAP_EFFECT_SEQUENTIAL, true),
        "SEQUENTIAL always copies out to preserve buffer 0"
    );
    assert!(d3d11_needs_copy_out(DXGI_SWAP_EFFECT_SEQUENTIAL, false));
    assert!(!d3d11_needs_copy_out(DXGI_SWAP_EFFECT_FLIP_DISCARD, true));
    assert!(d3d11_needs_copy_out(DXGI_SWAP_EFFECT_FLIP_DISCARD, false));
    assert!(!d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        true
    ));
    assert!(d3d11_needs_copy_out(
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        false
    ));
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

    let _turn = crate::sys::lock(&capture::tests::SERIAL);
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory = 0usize;
    assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);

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
    let c11: Create11 =
        unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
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
        } >= 0
    );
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
    assert!(unsafe { try_create_swap_chain(factory, dev, &flip_msaa_desc, true) }.is_none());
    let bad_msaa_quality = SwapChainDesc {
        effect: DXGI_SWAP_EFFECT_DISCARD,
        sample_quality: 999,
        ..flip_msaa_desc
    };
    assert!(unsafe { try_create_swap_chain(factory, dev, &bad_msaa_quality, true) }.is_none());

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
    let (swap, rw, rh) = unsafe { try_create_for_hwnd(factory, dev, hwnd, &desc1, None, true) }
        .expect("D3D11 virtual DXGI swapchain created on WARP");
    assert_eq!((rw, rh), (w, h));
    assert_eq!(vcall!(swap, 36, fn() -> u32), 0, "starts at backbuffer 0");

    // GetDevice returns the underlying ID3D11Device.
    let mut got_dev = 0usize;
    assert_eq!(
        vcall!(
            swap,
            7,
            fn(*const Guid, *mut usize) -> i32,
            &IID_ID3D11DEVICE,
            &mut got_dev
        ),
        S_OK
    );
    assert_eq!(got_dev, dev);
    release(got_dev);

    // D3D11 flip-model rejects GetBuffer(i) for i > 0.
    let mut bad_buf = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            1,
            &com::IID_ID3D11TEXTURE2D,
            &mut bad_buf
        ),
        DXGI_ERROR_INVALID_CALL
    );
    assert_eq!(bad_buf, 0);

    // GetBuffer(0) supports ID3D11Texture2D, ID3D11Resource, IDXGISurface, IDXGISurface1, IUnknown.
    for iid in [
        IID_ID3D11RESOURCE,
        IID_IDXGISURFACE,
        IID_IDXGISURFACE1,
        IID_IUNKNOWN,
    ] {
        let mut iface = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &iid,
                &mut iface
            ),
            S_OK
        );
        assert_ne!(iface, 0);
        release(iface);
    }

    // Frame 0 (zero-copy): clear GetBuffer(0) to red and Present(0, 0); verify UAV binding.
    let mut buf0 = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &com::IID_ID3D11TEXTURE2D,
            &mut buf0
        ),
        S_OK
    );
    assert_ne!(buf0, 0);
    let mut uav0 = 0usize;
    assert!(
        vcall!(
            dev,
            8,
            fn(usize, usize, *mut usize) -> i32,
            buf0,
            0,
            &mut uav0
        ) >= 0,
        "DXGI_USAGE_UNORDERED_ACCESS (0x400) enables UAV creation"
    );
    assert_ne!(uav0, 0);
    release(uav0);
    let mut rtv0 = 0usize;
    assert!(
        vcall!(
            dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            buf0,
            0,
            &mut rtv0
        ) >= 0
    );
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv0,
        [1.0f32, 0.0, 0.0, 1.0].as_ptr()
    );

    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    assert_eq!(vcall!(swap, 36, fn() -> u32), 1, "rotated to backbuffer 1");
    let mut present_cnt = 0u32;
    assert_eq!(
        vcall!(swap, 17, fn(*mut u32) -> i32, &mut present_cnt),
        S_OK
    );
    assert_eq!(present_cnt, 1);

    let pub0 = capture::published().expect("zero-copy D3D11 frame published");
    assert_eq!((pub0.slot, pub0.ready), (0, 1));

    // Open shared textures 0 & 1 and shared content fence on a second WARP D3D11 device.
    let (h_tex0, h_tex1, h_fence) = {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[0], ring.handles[1], ring.handles[SLOTS])
    };
    let (mut d2, mut d2_ctx, mut fl2) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
                0,
                5,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut d2,
                &mut fl2,
                &mut d2_ctx,
            )
        } >= 0
    );
    let dev1 = com::query(d2, &com::IID_ID3D11DEVICE1);
    let dev5 = com::query(d2, &IID_ID3D11DEVICE5);
    let (mut opened_tex0, mut opened_tex1, mut opened_fence) = (0usize, 0usize, 0usize);
    assert!(
        vcall!(
            dev1,
            48,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_tex0,
            &com::IID_ID3D11TEXTURE2D,
            &mut opened_tex0
        ) >= 0
    );
    assert!(
        vcall!(
            dev1,
            48,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_tex1,
            &com::IID_ID3D11TEXTURE2D,
            &mut opened_tex1
        ) >= 0
    );
    assert!(
        vcall!(
            dev5,
            67,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_fence,
            &IID_ID3D11FENCE,
            &mut opened_fence
        ) >= 0
    );

    let start = Instant::now();
    while vcall!(opened_fence, 8, fn() -> u64) < pub0.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(vcall!(opened_fence, 8, fn() -> u64) >= pub0.ready);
    let px0 = d3d11::read_pixels(d2, d2_ctx, opened_tex0, w, h);
    assert_eq!(
        px0[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff0000,
        "zero-copy red pixel arrived"
    );

    // Frame 1 (cached RTV without calling GetBuffer(0) again): clear cached rtv0 to green and Present.
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv0,
        [0.0f32, 1.0, 0.0, 1.0].as_ptr()
    );
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    let pub1 = capture::published().expect("cached-RTV D3D11 frame published");
    assert_eq!((pub1.slot, pub1.ready), (1, 2));

    let start = Instant::now();
    while vcall!(opened_fence, 8, fn() -> u64) < pub1.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(vcall!(opened_fence, 8, fn() -> u64) >= pub1.ready);
    let px1 = d3d11::read_pixels(d2, d2_ctx, opened_tex1, w, h);
    assert_eq!(
        px1[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0x00ff00,
        "cached-RTV green pixel arrived"
    );

    // ResizeBuffers rejects unsupported D3D11 format without disturbing existing state.
    release(rtv0);
    release(buf0);
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            3,
            64,
            32,
            2,
            0
        ),
        DXGI_ERROR_INVALID_CALL
    );
    // Valid ResizeBuffers to 2 buffers updates dimensions/format and resets slot to 0.
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            2,
            64,
            32,
            24,
            0
        ),
        S_OK
    );
    assert_eq!(vcall!(swap, 36, fn() -> u32), 0);
    let mut got_desc = SwapChainDesc1::default();
    assert_eq!(
        vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc),
        S_OK
    );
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
    let mut buf_r = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &com::IID_ID3D11TEXTURE2D,
            &mut buf_r
        ),
        S_OK
    );
    release(buf_r);
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    assert_eq!(vcall!(swap, 36, fn() -> u32), 1);
    assert_eq!(capture::published().unwrap().slot, 0);
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    assert_eq!(
        vcall!(swap, 36, fn() -> u32),
        0,
        "2-buffer index wraps to 0"
    );
    assert_eq!(capture::published().unwrap().slot, 1);
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    assert_eq!(
        vcall!(swap, 36, fn() -> u32),
        1,
        "2-buffer index stays in 0..2"
    );
    assert_eq!(capture::published().unwrap().slot, 2);

    // window_destroyed cleanly releases D3D11 GPU resources.
    assert!(window_destroyed(hwnd));
    {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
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
    for o in [
        opened_fence,
        opened_tex1,
        opened_tex0,
        dev5,
        dev1,
        d2_ctx,
        d2,
        swap,
        ctx,
        dev,
        factory,
    ] {
        release(o);
    }
}

#[test]
fn d3d11_bitblt_discard_single_buffer_and_srgb_virtual_swapchain() {
    let _turn = crate::sys::lock(&capture::tests::SERIAL);
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory = 0usize;
    assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);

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
    let c11: Create11 =
        unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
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
        } >= 0
    );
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
    let (swap, rw, rh) = unsafe { try_create_swap_chain(factory, dev, &desc, true) }
        .expect("D3D11 BitBlt DISCARD + buffer_count=1 + _SRGB virtual swapchain created on WARP");
    assert_eq!((rw, rh), (w, h));
    assert_eq!(vcall!(swap, 36, fn() -> u32), 0);

    // GetDesc and GetDesc1 both reflect buffer_count=1, format=91, effect=DISCARD.
    let mut got_desc: SwapChainDesc = unsafe { std::mem::zeroed() };
    assert_eq!(
        vcall!(swap, 12, fn(*mut SwapChainDesc) -> i32, &mut got_desc),
        S_OK
    );
    assert_eq!(
        (got_desc.buffer_count, got_desc.format, got_desc.effect),
        (1, 91, DXGI_SWAP_EFFECT_DISCARD)
    );
    let mut got_desc1 = SwapChainDesc1::default();
    assert_eq!(
        vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc1),
        S_OK
    );
    assert_eq!(
        (
            got_desc1.buffer_count,
            got_desc1.format,
            got_desc1.swap_effect
        ),
        (1, 91, DXGI_SWAP_EFFECT_DISCARD)
    );

    // GetBuffer(1) is rejected; GetBuffer(0) returns a typed _SRGB texture supporting CreateRenderTargetView(tex, NULL).
    let mut bad_buf = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            1,
            &com::IID_ID3D11TEXTURE2D,
            &mut bad_buf
        ),
        DXGI_ERROR_INVALID_CALL
    );
    let mut buf0 = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &com::IID_ID3D11TEXTURE2D,
            &mut buf0
        ),
        S_OK
    );
    let mut rtv0 = 0usize;
    assert!(
        vcall!(
            dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            buf0,
            0,
            &mut rtv0
        ) >= 0,
        "default RTV on typed _SRGB texture"
    );
    // Linear 0.21586 hardware-encodes to sRGB 0x80.
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv0,
        [0.215_86f32, 0.0, 0.0, 1.0].as_ptr()
    );
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    assert_eq!(
        vcall!(swap, 36, fn() -> u32),
        0,
        "BitBlt GetCurrentBackBufferIndex stays 0"
    );
    let pub0 = capture::published().expect("frame 0 published");
    assert_eq!((pub0.slot, pub0.ready), (0, 1));

    // Second frame calling GetBuffer(0) rotates zero-copy to ring slot 1 while index stays 0.
    release(rtv0);
    release(buf0);
    let mut buf1 = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &com::IID_ID3D11TEXTURE2D,
            &mut buf1
        ),
        S_OK
    );
    assert_ne!(buf1, 0);
    let mut rtv1 = 0usize;
    assert!(
        vcall!(
            dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            buf1,
            0,
            &mut rtv1
        ) >= 0
    );
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv1,
        [0.0f32, 0.215_86, 0.0, 1.0].as_ptr()
    );
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    assert_eq!(
        vcall!(swap, 36, fn() -> u32),
        0,
        "BitBlt GetCurrentBackBufferIndex stays 0"
    );
    let pub1 = capture::published().expect("frame 1 published");
    assert_eq!((pub1.slot, pub1.ready), (1, 2));

    // Cross-device open verifies typed _SRGB SRV succeeds and hardware sRGB encoding wrote ~0x80.
    let (h_tex0, h_fence) = {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[0], ring.handles[SLOTS])
    };
    let (mut d2, mut d2_ctx, mut fl2) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
                0,
                5,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut d2,
                &mut fl2,
                &mut d2_ctx,
            )
        } >= 0
    );
    let dev1 = com::query(d2, &com::IID_ID3D11DEVICE1);
    let dev5 = com::query(d2, &IID_ID3D11DEVICE5);
    let (mut opened_tex0, mut opened_fence) = (0usize, 0usize);
    assert!(
        vcall!(
            dev1,
            48,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_tex0,
            &com::IID_ID3D11TEXTURE2D,
            &mut opened_tex0
        ) >= 0
    );
    assert!(
        vcall!(
            dev5,
            67,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_fence,
            &IID_ID3D11FENCE,
            &mut opened_fence
        ) >= 0
    );
    let srv_desc: [u32; 6] = [91, 4, 0, 1, 0, 0];
    let mut srv = 0usize;
    assert!(
        vcall!(
            d2,
            7,
            fn(usize, *const u32, *mut usize) -> i32,
            opened_tex0,
            srv_desc.as_ptr(),
            &mut srv
        ) >= 0,
        "_SRGB SRV on typed _SRGB shared texture"
    );
    release(srv);
    let start = Instant::now();
    while vcall!(opened_fence, 8, fn() -> u64) < pub0.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    let px0 = d3d11::read_pixels(d2, d2_ctx, opened_tex0, w, h);
    let red = (px0[(h / 2 * w + w / 2) as usize] >> 16) & 0xff;
    assert!(
        (126..=130).contains(&red),
        "sRGB-encoded red channel expected ~0x80, got {red:#x}"
    );

    // ResizeBuffers(0, ...) preserves buffer_count=1 and format=91; ResizeBuffers(1, ..., 29, 0) switches to R8G8B8A8_UNORM_SRGB.
    release(rtv1);
    release(buf1);
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            0,
            64,
            32,
            0,
            0
        ),
        S_OK
    );
    assert_eq!(
        vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc1),
        S_OK
    );
    assert_eq!(
        (
            got_desc1.width,
            got_desc1.height,
            got_desc1.buffer_count,
            got_desc1.format
        ),
        (64, 32, 1, 91)
    );
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            1,
            64,
            32,
            29,
            0
        ),
        S_OK
    );
    assert_eq!(
        vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc1),
        S_OK
    );
    assert_eq!((got_desc1.buffer_count, got_desc1.format), (1, 29));

    capture::configure(false, None, None);
    for o in [
        opened_fence,
        opened_tex0,
        dev5,
        dev1,
        d2_ctx,
        d2,
        swap,
        ctx,
        dev,
        factory,
    ] {
        release(o);
    }
}

#[test]
fn d3d11_bitblt_sequential_preserves_buffer_zero_across_present() {
    let _turn = crate::sys::lock(&capture::tests::SERIAL);
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory = 0usize;
    assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);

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
    let c11: Create11 =
        unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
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
        } >= 0
    );
    let win = com::HiddenWindow::new().unwrap();
    let hwnd = win.0 as usize;

    let (w, h) = (32u32, 16u32);
    let desc = SwapChainDesc {
        width: w,
        height: h,
        refresh_num: 60,
        refresh_den: 1,
        format: 87,
        scanline: 0,
        scaling: 0,
        sample_count: 1,
        sample_quality: 0,
        usage: 0x20,
        buffer_count: 2,
        window: hwnd,
        windowed: 1,
        effect: DXGI_SWAP_EFFECT_SEQUENTIAL,
        flags: 0,
    };
    let (swap, _, _) = unsafe { try_create_swap_chain(factory, dev, &desc, true) }
        .expect("D3D11 BitBlt SEQUENTIAL virtual swapchain created on WARP");

    // Frame 0: call GetBuffer(0), clear to blue, Present -> must copy out to slot 1 (preserving slot 0).
    let mut buf0 = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &com::IID_ID3D11TEXTURE2D,
            &mut buf0
        ),
        S_OK
    );
    let mut rtv0 = 0usize;
    assert!(
        vcall!(
            dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            buf0,
            0,
            &mut rtv0
        ) >= 0
    );
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv0,
        [0.0f32, 0.0, 1.0, 1.0].as_ptr()
    );
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    let pub0 = capture::published().expect("sequential frame 0 published");
    assert_eq!(
        pub0.slot, 1,
        "SEQUENTIAL copies out to alternate ring slot instead of publishing slot 0"
    );

    // Frame 1: GetBuffer(0) again MUST return the same texture with blue intact, and Present copies to slot 2.
    let mut buf1 = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &com::IID_ID3D11TEXTURE2D,
            &mut buf1
        ),
        S_OK
    );
    assert_eq!(
        buf1, buf0,
        "SEQUENTIAL keeps buffer 0 pinned to the same retained texture"
    );
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    let pub1 = capture::published().expect("sequential frame 1 published");
    assert_eq!(
        pub1.slot, 2,
        "SEQUENTIAL ping-pongs copy-out across alternate slots"
    );

    // Verify slot 2 received the preserved blue pixels from buffer 0.
    let (h_tex2, h_fence) = {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[2], ring.handles[SLOTS])
    };
    let (mut d2, mut d2_ctx, mut fl2) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
                0,
                5,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut d2,
                &mut fl2,
                &mut d2_ctx,
            )
        } >= 0
    );
    let dev1 = com::query(d2, &com::IID_ID3D11DEVICE1);
    let dev5 = com::query(d2, &IID_ID3D11DEVICE5);
    let (mut opened_tex2, mut opened_fence) = (0usize, 0usize);
    assert!(
        vcall!(
            dev1,
            48,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_tex2,
            &com::IID_ID3D11TEXTURE2D,
            &mut opened_tex2
        ) >= 0
    );
    assert!(
        vcall!(
            dev5,
            67,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_fence,
            &IID_ID3D11FENCE,
            &mut opened_fence
        ) >= 0
    );
    let start = Instant::now();
    while vcall!(opened_fence, 8, fn() -> u64) < pub1.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    let px2 = d3d11::read_pixels(d2, d2_ctx, opened_tex2, w, h);
    assert_eq!(
        px2[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0x0000ff,
        "retained blue pixel copied out on frame 1"
    );

    capture::configure(false, None, None);
    for o in [
        opened_fence,
        opened_tex2,
        dev5,
        dev1,
        d2_ctx,
        d2,
        buf1,
        rtv0,
        buf0,
        swap,
        ctx,
        dev,
        factory,
    ] {
        release(o);
    }
}

#[test]
fn event_driven_slot_wait_wakes_on_fence_signal_and_handles_reading_only() {
    use peerparty_protocol::frame_ring::{BLOCK_SIZE, FLAG_COMPOSITOR_LIVE, NONE, RingHeader};
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
    };

    let _turn = crate::sys::lock(&capture::tests::SERIAL);
    let (map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    let view =
        unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, BLOCK_SIZE) }.Value as *mut u8;
    assert!(!view.is_null());
    let hdr = unsafe { RingHeader::from_raw(view, BLOCK_SIZE) }.unwrap();
    hdr.set_flag(FLAG_COMPOSITOR_LIVE, true);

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
    let c11: Create11 =
        unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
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
        } >= 0
    );
    let dev5 = com::query(dev, &IID_ID3D11DEVICE5);
    let ctx4 = com::query(ctx, &IID_ID3D11DEVICECONTEXT4);
    assert!(dev5 != 0 && ctx4 != 0);

    let mut fence = 0usize;
    assert!(
        vcall!(
            dev5,
            68,
            fn(u64, u32, *const Guid, *mut usize) -> i32,
            0,
            D3D11_FENCE_FLAG_SHARED,
            &IID_ID3D11FENCE,
            &mut fence
        ) >= 0
    );
    assert_ne!(fence, 0);
    let slot_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!slot_event.is_null());

    let ring_gen = 42u32;

    // Case 1: slot 1 blocked by unreleased GPU fence 5; background signal wakes immediately.
    hdr.released_gen[1].store(ring_gen, Ordering::SeqCst);
    hdr.released[1].store(5, Ordering::SeqCst);
    let signaler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        assert!(vcall!(ctx4, 147, fn(usize, u64) -> i32, fence, 5) >= 0);
        vcall!(ctx, 111, fn() -> ());
    });
    let t0 = Instant::now();
    let picked = wait_for_free_slot(
        0,
        2,
        None,
        ring_gen,
        fence,
        slot_event,
        Duration::from_millis(500),
    );
    signaler.join().unwrap();
    assert_eq!(
        picked,
        Some(1),
        "woke on GPU fence signal and picked slot 1"
    );
    assert!(
        t0.elapsed() < Duration::from_millis(200),
        "woke promptly on fence signal ({:?})",
        t0.elapsed()
    );

    // Case 2: slot 1 blocked only by `reading` (no pending release fence value yet);
    // clearing `reading` unblocks cleanly without hanging.
    hdr.reading
        .store((u64::from(ring_gen) << 32) | 1, Ordering::SeqCst);
    let view_addr = view as usize;
    let clearer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(4));
        let h = unsafe { RingHeader::from_raw(view_addr as *const u8, BLOCK_SIZE) }.unwrap();
        h.reading.store(NONE, Ordering::SeqCst);
    });
    let t1 = Instant::now();
    let picked2 = wait_for_free_slot(
        0,
        2,
        None,
        ring_gen,
        fence,
        slot_event,
        Duration::from_millis(200),
    );
    clearer.join().unwrap();
    assert_eq!(
        picked2,
        Some(1),
        "reading-only fallback picked slot 1 once cleared"
    );
    assert!(t1.elapsed() < Duration::from_millis(150));

    // Case 3: never-signaled fence respects the bounded timeout cap.
    hdr.released[1].store(99, Ordering::SeqCst);
    let t2 = Instant::now();
    let timed_out = wait_for_free_slot(
        0,
        2,
        None,
        ring_gen,
        fence,
        slot_event,
        Duration::from_millis(SLOT_WAIT_CAP_MS),
    );
    assert_eq!(timed_out, None);
    assert!(
        t2.elapsed() < Duration::from_millis(200),
        "bounded wait cap respected ({:?})",
        t2.elapsed()
    );

    capture::configure(false, None, None);
    unsafe {
        CloseHandle(slot_event);
        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
        CloseHandle(map);
    }
    for o in [fence, ctx4, dev5, ctx, dev] {
        release(o);
    }
}

#[test]
fn d3d11_msaa_virtual_swapchain_resolve_resize_and_d3d12_fallback() {
    const IID_IDXGIFACTORY4: Guid = Guid(
        0x1bc6ea02,
        0xef36,
        0x464f,
        [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
    );
    const IID_IDXGIADAPTER: Guid = Guid(
        0x2411e7e1,
        0x12ac,
        0x4ccf,
        [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
    );

    // Eligibility checks: BitBlt D3D11 MSAA allowed; flip-model D3D11 MSAA and D3D12 MSAA rejected.
    let mut msaa_bitblt = sample_desc();
    msaa_bitblt.swap_effect = DXGI_SWAP_EFFECT_DISCARD;
    msaa_bitblt.sample_count = 4;
    assert!(is_eligible_d3d11_desc(&msaa_bitblt, 0x1234, 1280, 720));
    assert!(!is_eligible_desc(&msaa_bitblt, 0x1234, 1280, 720));
    let mut msaa_seq = msaa_bitblt;
    msaa_seq.swap_effect = DXGI_SWAP_EFFECT_SEQUENTIAL;
    assert!(is_eligible_d3d11_desc(&msaa_seq, 0x1234, 1280, 720));
    let mut msaa_flip = sample_desc();
    msaa_flip.sample_count = 4;
    assert!(!is_eligible_d3d11_desc(&msaa_flip, 0x1234, 1280, 720));
    assert!(!is_eligible_desc(&msaa_flip, 0x1234, 1280, 720));
    let mut zero_samples = msaa_bitblt;
    zero_samples.sample_count = 0;
    assert!(!is_eligible_d3d11_desc(&zero_samples, 0x1234, 1280, 720));

    let _turn = crate::sys::lock(&capture::tests::SERIAL);
    let (_map, name) = capture::tests::session_ring();
    capture::configure(true, Some(&name), None);

    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory = 0usize;
    assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);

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
    let c11: Create11 =
        unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
    let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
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
        } >= 0
    );
    let win = com::HiddenWindow::new().unwrap();
    let hwnd = win.0 as usize;

    let (w, h) = (32u32, 16u32);
    let desc = SwapChainDesc {
        width: w,
        height: h,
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
        effect: DXGI_SWAP_EFFECT_DISCARD,
        flags: 0,
    };
    let (swap, rw, rh) = unsafe { try_create_swap_chain(factory, dev, &desc, true) }
        .expect("D3D11 4x MSAA virtual swapchain created on WARP");
    assert_eq!((rw, rh), (w, h));

    // GetBuffer(0) returns an MSAA ID3D11Texture2D with sample_count == 4.
    let mut msaa_buf = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &com::IID_ID3D11TEXTURE2D,
            &mut msaa_buf
        ),
        S_OK
    );
    assert_ne!(msaa_buf, 0);
    let mut tex_desc: Texture2dDesc = unsafe { std::mem::zeroed() };
    // ID3D11Texture2D::GetDesc is slot 10.
    vcall!(msaa_buf, 10, fn(*mut Texture2dDesc) -> (), &mut tex_desc);
    assert_eq!(
        (
            tex_desc.width,
            tex_desc.height,
            tex_desc.format,
            tex_desc.sample_count
        ),
        (w, h, 87, 4)
    );

    // Clear MSAA backbuffer to magenta and Present -> ResolveSubresource populates shared slot 0.
    let mut rtv = 0usize;
    assert!(
        vcall!(
            dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            msaa_buf,
            0,
            &mut rtv
        ) >= 0
    );
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv,
        [1.0f32, 0.0, 1.0, 1.0].as_ptr()
    );
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    let pub0 = capture::published().expect("MSAA frame 0 published");
    assert_eq!((pub0.slot, pub0.ready), (0, 1));

    // Verify resolved non-MSAA shared ring texture on a second WARP D3D11 device.
    let (h_tex0, h_fence) = {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[0], ring.handles[SLOTS])
    };
    let (mut d2, mut d2_ctx, mut fl2) = (0usize, 0usize, 0u32);
    assert!(
        unsafe {
            c11(
                0,
                5,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut d2,
                &mut fl2,
                &mut d2_ctx,
            )
        } >= 0
    );
    let dev1 = com::query(d2, &com::IID_ID3D11DEVICE1);
    let dev5 = com::query(d2, &IID_ID3D11DEVICE5);
    let (mut opened_tex0, mut opened_fence) = (0usize, 0usize);
    assert!(
        vcall!(
            dev1,
            48,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_tex0,
            &com::IID_ID3D11TEXTURE2D,
            &mut opened_tex0
        ) >= 0
    );
    assert!(
        vcall!(
            dev5,
            67,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_fence,
            &IID_ID3D11FENCE,
            &mut opened_fence
        ) >= 0
    );
    let start = Instant::now();
    while vcall!(opened_fence, 8, fn() -> u64) < pub0.ready && start.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    assert!(vcall!(opened_fence, 8, fn() -> u64) >= pub0.ready);
    let px0 = d3d11::read_pixels(d2, d2_ctx, opened_tex0, w, h);
    assert_eq!(
        px0[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
        0xff00ff,
        "resolved MSAA magenta pixel arrived"
    );

    // ResizeBuffers recreates the MSAA backbuffer with the new dimensions and format.
    release(rtv);
    release(msaa_buf);
    assert_eq!(
        vcall!(
            swap,
            13,
            fn(u32, u32, u32, u32, u32) -> i32,
            2,
            64,
            32,
            87,
            0
        ),
        S_OK
    );
    let mut msaa_buf2 = 0usize;
    assert_eq!(
        vcall!(
            swap,
            9,
            fn(u32, *const Guid, *mut usize) -> i32,
            0,
            &com::IID_ID3D11TEXTURE2D,
            &mut msaa_buf2
        ),
        S_OK
    );
    let mut tex_desc2: Texture2dDesc = unsafe { std::mem::zeroed() };
    vcall!(msaa_buf2, 10, fn(*mut Texture2dDesc) -> (), &mut tex_desc2);
    assert_eq!(
        (
            tex_desc2.width,
            tex_desc2.height,
            tex_desc2.format,
            tex_desc2.sample_count
        ),
        (64, 32, 87, 4)
    );
    let mut rtv2 = 0usize;
    assert!(
        vcall!(
            dev,
            9,
            fn(usize, usize, *mut usize) -> i32,
            msaa_buf2,
            0,
            &mut rtv2
        ) >= 0
    );
    vcall!(
        ctx,
        50,
        fn(usize, *const f32) -> (),
        rtv2,
        [0.0f32, 1.0, 1.0, 1.0].as_ptr()
    );
    assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
    let pub1 = capture::published().expect("resized MSAA frame published");
    assert_eq!(pub1.slot, 0);

    let (h_tex_r0, h_fence_r) = {
        let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
        let inner = crate::sys::lock(&com_ref.inner);
        let Backend::D3d11 {
            ring: Some(ring), ..
        } = &inner.backend
        else {
            panic!("expected D3D11 backend");
        };
        (ring.handles[0], ring.handles[SLOTS])
    };
    let (mut opened_tex_r0, mut opened_fence_r) = (0usize, 0usize);
    assert!(
        vcall!(
            dev1,
            48,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_tex_r0,
            &com::IID_ID3D11TEXTURE2D,
            &mut opened_tex_r0
        ) >= 0
    );
    assert!(
        vcall!(
            dev5,
            67,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            h_fence_r,
            &IID_ID3D11FENCE,
            &mut opened_fence_r
        ) >= 0
    );
    let start2 = Instant::now();
    while vcall!(opened_fence_r, 8, fn() -> u64) < pub1.ready && start2.elapsed().as_secs() < 5 {
        std::thread::yield_now();
    }
    let px1 = d3d11::read_pixels(d2, d2_ctx, opened_tex_r0, 64, 32);
    assert_eq!(
        px1[(16 * 64 + 32) as usize] & 0x00ff_ffff,
        0x00ffff,
        "resized MSAA cyan pixel arrived"
    );

    // D3D12 MSAA must still return None cleanly.
    let f4 = com::query(factory, &IID_IDXGIFACTORY4);
    let mut adapter = 0usize;
    assert!(
        vcall!(
            f4,
            27,
            fn(*const Guid, *mut usize) -> i32,
            &IID_IDXGIADAPTER,
            &mut adapter
        ) >= 0
    );
    let d3d12_mod = com::load("d3d12.dll");
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    let c12: Create12 =
        unsafe { std::mem::transmute(com::proc(d3d12_mod, c"D3D12CreateDevice").unwrap()) };
    let mut dev12 = 0usize;
    assert!(unsafe { c12(adapter, 0xb000, &IID_ID3D12DEVICE, &mut dev12) } >= 0);
    let mut queue12 = 0usize;
    assert!(
        vcall!(
            dev12,
            8,
            fn(*const u32, *const Guid, *mut usize) -> i32,
            [0u32; 4].as_ptr(),
            &IID_ID3D12COMMANDQUEUE,
            &mut queue12
        ) >= 0
    );
    assert!(
        unsafe { try_create_swap_chain(factory, queue12, &desc, true) }.is_none(),
        "D3D12 MSAA falls back to None"
    );

    capture::configure(false, None, None);
    for o in [
        queue12,
        dev12,
        adapter,
        f4,
        opened_fence_r,
        opened_tex_r0,
        rtv2,
        msaa_buf2,
        opened_fence,
        opened_tex0,
        dev5,
        dev1,
        d2_ctx,
        d2,
        swap,
        ctx,
        dev,
        factory,
    ] {
        release(o);
    }
}

#[test]
fn drop_closes_slot_event_handle() {
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    const WAIT_FAILED: u32 = 0xFFFF_FFFF;

    let slot_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!slot_event.is_null());
    assert_eq!(unsafe { WaitForSingleObject(slot_event, 0) }, WAIT_TIMEOUT);

    let inner = VirtualSwapChainInner {
        factory: 0,
        device: 0,
        backend: Backend::D3d12 {
            queue: 0,
            ring: None,
            overlay: None,
        },
        hwnd: 0,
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
        slot_event,
        reported_epoch: 0,
        current_slot: 0,
        present_count: 0,
        last_vsync_at: None,
        private_data: Vec::new(),
    };
    drop(inner);

    assert_eq!(
        unsafe { WaitForSingleObject(slot_event, 0) },
        WAIT_FAILED,
        "VirtualSwapChainInner::drop must close slot_event"
    );
}
